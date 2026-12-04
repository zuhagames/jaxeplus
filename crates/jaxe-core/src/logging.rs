//! One tracing setup for every binary.
//!
//! Filter with `JAXE_LOG` (falls back to `RUST_LOG`), e.g.
//! `JAXE_LOG=jaxe_loader=trace,info`. Debug and trace output exist
//! only in builds with the `diagnostics` feature; a plain release build
//! logs info and above whatever the filter asks for.
//!
//! Set `JAXE_LOG_FILE=/path/to/run.log` to mirror all log lines to a file
//! in addition to stderr (ANSI escapes disabled so the saved log is plain text).

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

#[derive(Clone)]
struct TeeMakeWriter {
    file: Arc<Mutex<File>>,
}

struct TeeWriter {
    stderr: io::Stderr,
    file: Arc<Mutex<File>>,
}

impl<'a> MakeWriter<'a> for TeeMakeWriter {
    type Writer = TeeWriter;

    fn make_writer(&'a self) -> Self::Writer {
        TeeWriter {
            stderr: io::stderr(),
            file: Arc::clone(&self.file),
        }
    }
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.stderr.write_all(buf);
        if let Ok(mut f) = self.file.lock() {
            let _ = f.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = self.stderr.flush();
        if let Ok(mut f) = self.file.lock() {
            let _ = f.flush();
        }
        Ok(())
    }
}

/// Lines queued for the writer thread ([`queued_writer`]); more than this many waiting and new
/// ones are dropped (counted, said once the queue drains) instead of stalling the thread that logs.
const QUEUE_LINES: usize = 16_384;
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Log lines handed to one writer thread (`JAXE_LOG_SYNC=1`: written on the logging thread, as
/// before). The writes to stderr and the log file took a lock every logging thread queued on: the
/// list-recording threads spent 3-9 % of their time there in a profile (2026-12-02).
#[derive(Clone)]
struct QueuedMakeWriter {
    send: SyncSender<Vec<u8>>,
}

struct QueuedWriter {
    send: SyncSender<Vec<u8>>,
    line: Vec<u8>,
}

impl<'a> MakeWriter<'a> for QueuedMakeWriter {
    type Writer = QueuedWriter;

    fn make_writer(&'a self) -> Self::Writer {
        QueuedWriter { send: self.send.clone(), line: Vec::new() }
    }
}

impl Write for QueuedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.line.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for QueuedWriter {
    // One event is one writer: its line goes as one message.
    fn drop(&mut self) {
        if self.line.is_empty() {
            return;
        }
        match self.send.try_send(std::mem::take(&mut self.line)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                DROPPED.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(line)) => {
                let _ = io::stderr().write_all(&line);
            }
        }
    }
}

/// The sending side of a writer thread that writes what `inner` would have, in order.
fn queued_writer(mut inner: impl Write + Send + 'static) -> Option<SyncSender<Vec<u8>>> {
    let (send, recv) = sync_channel::<Vec<u8>>(QUEUE_LINES);
    std::thread::Builder::new()
        .name("jaxe-log".into())
        .spawn(move || {
            while let Ok(line) = recv.recv() {
                let _ = inner.write_all(&line);
                let dropped = DROPPED.swap(0, Ordering::Relaxed);
                if dropped > 0 {
                    let _ = writeln!(inner, "(log: {dropped} lines dropped, the writer fell behind)");
                }
            }
            let _ = inner.flush();
        })
        .ok()?;
    Some(send)
}

fn log_sync() -> bool {
    static SYNC: OnceLock<bool> = OnceLock::new();
    *SYNC.get_or_init(|| std::env::var("JAXE_LOG_SYNC").is_ok_and(|v| v.trim() == "1"))
}

fn open_log_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
}

pub fn init(default_level: &str) {
    let filter = std::env::var("JAXE_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(default_level));

    let log_file = std::env::var_os("JAXE_LOG_FILE")
        .filter(|v| !v.is_empty())
        .and_then(|p| open_log_file(Path::new(&p)).ok());

    // Queued (default): the same bytes, written by one thread.
    let queued = if log_sync() {
        None
    } else {
        match &log_file {
            Some(file) => file.try_clone().ok().and_then(|f| {
                queued_writer(TeeWriter {
                    stderr: io::stderr(),
                    file: Arc::new(Mutex::new(f)),
                })
            }),
            None => queued_writer(io::stderr()),
        }
    };
    if let Some(send) = queued {
        let _ = tracing_subscriber::registry()
            .with(CAP)
            .with(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .with_target(true)
                    .with_ansi(false)
                    .with_writer(QueuedMakeWriter { send }),
            )
            .try_init();
        return;
    }
    if let Some(file) = log_file {
        let tee = TeeMakeWriter {
            file: Arc::new(Mutex::new(file)),
        };
        let _ = tracing_subscriber::registry()
            .with(CAP)
            .with(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .with_target(true)
                    .with_ansi(false)
                    .with_writer(tee),
            )
            .try_init();
    } else {
        let _ = tracing_subscriber::registry()
            .with(CAP)
            .with(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .with_target(true)
                    .with_writer(io::stderr),
            )
            .try_init();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_writer_keeps_lines_whole_and_in_order() {
        struct Shared(Arc<Mutex<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let out = Arc::new(Mutex::new(Vec::new()));
        let send = queued_writer(Shared(out.clone())).unwrap();
        let make = QueuedMakeWriter { send };
        for i in 0..100 {
            let mut w = make.make_writer();
            write!(w, "line ").unwrap();
            writeln!(w, "{i}").unwrap();
        }
        drop(make);
        for _ in 0..200 {
            if out.lock().unwrap().iter().filter(|&&b| b == b'\n').count() == 100 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
        let want: String = (0..100).map(|i| format!("line {i}\n")).collect();
        assert_eq!(text, want);
    }

    #[test]
    fn open_log_file_creates_parent_dirs_and_truncates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("logs").join("run.log");

        {
            let mut f = open_log_file(&path).unwrap();
            f.write_all(b"first run\n").unwrap();
        }
        {
            let mut f = open_log_file(&path).unwrap();
            f.write_all(b"second run\n").unwrap();
        }

        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content, "second run\n");
    }

    #[test]
    fn tee_writer_mirrors_output_to_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tee.log");
        let file = open_log_file(&path).unwrap();
        let make = TeeMakeWriter {
            file: Arc::new(Mutex::new(file)),
        };

        let mut writer = make.make_writer();
        writer.write_all(b"hello log\n").unwrap();
        writer.flush().unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content, "hello log\n");
    }
}
