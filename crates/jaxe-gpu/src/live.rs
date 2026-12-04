//! Settings that change while the title runs: `JAXE_LIVE=1` (off unless
//! set) lets the memory thresholds in [`NAMES`] be tuned without a restart.
//! Off, every one of them is the environment's value read once, as before.
//!
//! On, a value comes from (first found): the console, then `live.txt` beside
//! jaxe.exe, then the environment. `live.txt` holds `NAME=value` lines
//! (`#` starts a comment) and is read at most once a second. The console is a
//! line protocol on 127.0.0.1:47615 only (`set NAME VALUE`, `unset NAME`,
//! `show`, `state`): it changes only the names in [`NAMES`], runs nothing and
//! opens no files. Each change bumps a generation; a [`Cached`] value is
//! worked out again on its next read after a bump. Each change is logged.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The settings that may change live: pure thresholds, budgets, percents and
/// timeouts, read again each time a decision is made. Everything else
/// (sizes of things already made, thread counts, device setup) needs a
/// restart and is refused.
pub(crate) const NAMES: &[&str] = &[
    "JAXE_PRESSURE_FREE_MB",
    "JAXE_PRESSURE_PHYSICAL",
    "JAXE_PRESSURE_ALWAYS",
    "JAXE_PRESSURE_LEVELS",
    "JAXE_TEXTURE_MAX",
    "JAXE_TEXTURE_BUDGET_MB",
    "JAXE_TEXTURE_ROOM_PERCENT",
    "JAXE_TEXTURE_KEEP_PERCENT",
    "JAXE_TEXTURE_FEEDBACK_PERCENT",
    "JAXE_TEXTURE_FEEDBACK_IDLE_S",
    "JAXE_CARD_ROOM_FOR_TARGETS_MB",
    "JAXE_STAGING_MAX_MB",
    "JAXE_SCRATCH_SPARE_MB",
    "JAXE_CARD_WINDOWS_MB",
    "JAXE_CARD_WINDOWS_PERCENT",
    "JAXE_WINDOWS_BAR_PERCENT",
    "JAXE_WINDOW_SPARE_MB",
    "JAXE_WINDOW_BUDGET_MB",
    "JAXE_WINDOW_IDLE_MS",
    "JAXE_CARD_WINDOW_IDLE_MS",
    "JAXE_KEEP_SNAPSHOTS_MB",
    "JAXE_SNAPSHOT_POOL",
];

const ADDRESS: &str = "127.0.0.1:47615";
/// Longest value or console line taken; more is refused.
const LONGEST_VALUE: usize = 32;
const LONGEST_LINE: u64 = 256;

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Values set from the console and from `live.txt`.
#[derive(Default)]
struct Layers {
    console: BTreeMap<String, String>,
    file: BTreeMap<String, String>,
}

static LAYERS: Mutex<Layers> = Mutex::new(Layers { console: BTreeMap::new(), file: BTreeMap::new() });

fn layers() -> std::sync::MutexGuard<'static, Layers> {
    LAYERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether `JAXE_LIVE` is on; the first call starts the file watch and the
/// console.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("JAXE_LIVE");
        if on && !cfg!(test) {
            start();
        }
        on
    })
}

/// Bumped on every change; always 0 while `JAXE_LIVE` is off.
pub(crate) fn generation() -> u64 {
    if on() { GENERATION.load(Ordering::Acquire) } else { 0 }
}

/// A setting's value: console, `live.txt`, then the environment.
pub(crate) fn var(name: &str) -> Option<String> {
    if on() {
        let layers = layers();
        if let Some(v) = layers.console.get(name).or_else(|| layers.file.get(name)) {
            return Some(v.clone());
        }
    }
    std::env::var(name).ok()
}

/// A value worked out from settings once per generation (once in the whole
/// run while `JAXE_LIVE` is off): the live stand-in for a `OnceLock<u64>`.
pub(crate) struct Cached {
    generation: AtomicU64,
    value: AtomicU64,
}

impl Cached {
    pub(crate) const fn new() -> Self {
        Self { generation: AtomicU64::new(u64::MAX), value: AtomicU64::new(0) }
    }

    // ponytail: two racing recomputes across a bump may hand one reader the
    // older value once; harmless for thresholds, a lock if that ever matters.
    pub(crate) fn get(&self, make: impl FnOnce() -> u64) -> u64 {
        self.at(generation(), make)
    }

    fn at(&self, now: u64, make: impl FnOnce() -> u64) -> u64 {
        if self.generation.load(Ordering::Acquire) == now {
            return self.value.load(Ordering::Relaxed);
        }
        let value = make();
        self.value.store(value, Ordering::Relaxed);
        self.generation.store(now, Ordering::Release);
        value
    }

    /// For an `Option<u64>`: `u64::MAX` stands for none.
    pub(crate) fn get_option(&self, make: impl FnOnce() -> Option<u64>) -> Option<u64> {
        Some(self.get(|| make().unwrap_or(u64::MAX))).filter(|&v| v != u64::MAX)
    }

    pub(crate) fn get_bool(&self, make: impl FnOnce() -> bool) -> bool {
        self.get(|| u64::from(make())) != 0
    }
}

/// Whether `value` may be stored for `name`: a live name, a short value of
/// letters, digits, `.` and `-` (numbers, `auto`, `0`/`1`).
fn allowed(name: &str, value: &str) -> Result<(), &'static str> {
    if !NAMES.contains(&name) {
        return Err("not a live setting (restart-only or unknown)");
    }
    if value.is_empty() || value.len() > LONGEST_VALUE || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
        return Err("bad value");
    }
    Ok(())
}

/// The settings in `live.txt`'s text; lines with other names or bad values
/// are left out, each named in the second list.
fn parse_file(text: &str) -> (BTreeMap<String, String>, Vec<String>) {
    let mut values = BTreeMap::new();
    let mut refused = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        match line.split_once('=').map(|(n, v)| (n.trim(), v.trim())) {
            Some((name, value)) if allowed(name, value).is_ok() => {
                values.insert(name.to_string(), value.to_string());
            }
            _ => refused.push(line.chars().take(64).collect()),
        }
    }
    (values, refused)
}

/// Bumps the generation and logs what changed, if anything did.
fn changed(source: &str, name: &str, before: Option<&str>, after: Option<&str>) {
    if before != after {
        GENERATION.fetch_add(1, Ordering::AcqRel);
        tracing::info!("live setting from {source}: {name} {} -> {}", before.unwrap_or("(unset)"), after.unwrap_or("(unset)"));
    }
}

/// Puts `live.txt`'s values in place of the last ones read.
fn apply_file(values: BTreeMap<String, String>) {
    let mut layers = layers();
    let names: std::collections::BTreeSet<String> = layers.file.keys().chain(values.keys()).cloned().collect();
    for name in names {
        changed("live.txt", &name, layers.file.get(&name).map(String::as_str), values.get(&name).map(String::as_str));
    }
    layers.file = values;
}

/// One console command's reply.
fn command(line: &str) -> String {
    let mut words = line.split_whitespace();
    match (words.next(), words.next(), words.next(), words.next()) {
        (Some("set"), Some(name), Some(value), None) => match allowed(name, value) {
            Ok(()) => {
                let mut layers = layers();
                let before = layers.console.insert(name.to_string(), value.to_string());
                changed("console", name, before.as_deref(), Some(value));
                format!("ok {name}={value}\n")
            }
            Err(why) => format!("error: {why}\n"),
        },
        (Some("unset"), Some(name), None, None) => {
            let mut layers = layers();
            let before = layers.console.remove(name);
            changed("console", name, before.as_deref(), None);
            format!("ok {name} unset from console\n")
        }
        (Some("show"), None, None, None) => {
            let layers = layers();
            let mut out = String::new();
            for name in NAMES {
                let (value, from) = match (layers.console.get(*name), layers.file.get(*name)) {
                    (Some(v), _) => (v.clone(), "console"),
                    (None, Some(v)) => (v.clone(), "live.txt"),
                    _ => match std::env::var(name) {
                        Ok(v) => (v, "environment"),
                        Err(_) => ("(default)".to_string(), "-"),
                    },
                };
                out.push_str(&format!("{name}={value} [{from}]\n"));
            }
            out
        }
        (Some("state"), None, None, None) => {
            let layers = layers();
            format!(
                "generation {} console {} live.txt {} (live names: {})\n",
                GENERATION.load(Ordering::Acquire),
                layers.console.len(),
                layers.file.len(),
                NAMES.len()
            )
        }
        _ => "commands: set NAME VALUE | unset NAME | show | state\n".to_string(),
    }
}

fn start() {
    let watch = std::thread::Builder::new().name("jaxe-live-file".into()).spawn(|| {
        let Some(path) = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("live.txt"))) else {
            return;
        };
        let mut last: Option<String> = None;
        loop {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if last.as_deref() != Some(text.as_str()) {
                let (values, refused) = parse_file(&text);
                for line in refused {
                    tracing::warn!("live.txt: left out (not a live setting or bad value): {line}");
                }
                apply_file(values);
                last = Some(text);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    if let Err(e) = watch {
        tracing::warn!("live settings: no file watch: {e}");
    }
    let console = std::thread::Builder::new().name("jaxe-live-console".into()).spawn(|| {
        let listener = match std::net::TcpListener::bind(ADDRESS) {
            Ok(l) => l,
            Err(e) => return tracing::warn!("live settings: no console on {ADDRESS}: {e}"),
        };
        tracing::info!("live settings: console on {ADDRESS}, live.txt beside jaxe.exe");
        for stream in listener.incoming().flatten() {
            // One client at a time, by design: this is a tuning knob.
            let _ = stream.set_read_timeout(Some(Duration::from_secs(600)));
            let Ok(mut out) = stream.try_clone() else { continue };
            let mut lines = BufReader::new(stream).take(LONGEST_LINE * 1024);
            let mut line = String::new();
            loop {
                line.clear();
                match (&mut lines).take(LONGEST_LINE).read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if out.write_all(command(line.trim()).as_bytes()).is_err() {
                    break;
                }
            }
        }
    });
    if let Err(e) = console {
        tracing::warn!("live settings: no console: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_takes_only_live_names_and_plain_values() {
        let (values, refused) = parse_file(
            "# tuning\nJAXE_PRESSURE_FREE_MB = 2048\nJAXE_TEXTURE_MAX=512 # cap\nJAXE_WIDE_THREADS=8\nJAXE_TEXTURE_ROOM_PERCENT=..\\x\nnonsense\n",
        );
        assert_eq!(values.get("JAXE_PRESSURE_FREE_MB").map(String::as_str), Some("2048"));
        assert_eq!(values.get("JAXE_TEXTURE_MAX").map(String::as_str), Some("512"));
        assert_eq!(values.len(), 2);
        assert_eq!(refused.len(), 3);
    }

    #[test]
    fn console_sets_only_live_names_and_bumps_the_generation() {
        let before = GENERATION.load(Ordering::Acquire);
        assert!(command("set JAXE_D3D12_DEBUG 1").starts_with("error"));
        assert!(command("set JAXE_KEEP_SNAPSHOTS_MB $(calc)").starts_with("error"));
        assert_eq!(GENERATION.load(Ordering::Acquire), before);
        assert!(command("set JAXE_KEEP_SNAPSHOTS_MB 128").starts_with("ok"));
        assert_eq!(GENERATION.load(Ordering::Acquire), before + 1);
        assert!(command("set JAXE_KEEP_SNAPSHOTS_MB 128").starts_with("ok"));
        assert_eq!(GENERATION.load(Ordering::Acquire), before + 1, "same value: no bump");
        assert!(command("show").contains("JAXE_KEEP_SNAPSHOTS_MB=128 [console]"));
        command("unset JAXE_KEEP_SNAPSHOTS_MB");
        assert_eq!(GENERATION.load(Ordering::Acquire), before + 2);
        assert!(command("eval 1").starts_with("commands"));
    }

    #[test]
    fn cached_works_out_again_only_after_a_bump() {
        let cached = Cached::new();
        let mut calls = 0;
        let mut at = |now, v| cached.at(now, || { calls += 1; v });
        assert_eq!(at(0, 5), 5);
        assert_eq!(at(0, 6), 5, "same generation: kept, as a OnceLock");
        assert_eq!(at(1, 7), 7, "after a bump: worked out again");
        assert_eq!(at(1, 8), 7);
        drop(at);
        assert_eq!(calls, 2);
        // Off (JAXE_LIVE unset in tests): the generation stays 0 whatever changes.
        assert_eq!(generation(), 0);
        assert_eq!(var("JAXE_LIVE_TEST_UNSET"), None);
    }
}
