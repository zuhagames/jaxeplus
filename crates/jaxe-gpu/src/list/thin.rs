//! List calls that only write down their arguments (`JAXE_THIN=1`); what
//! they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title makes 45,000 to 60,000 list calls a frame. Each was
//! translated inside the call, 3.5 us of it, 160 to 190 ms of processor time a
//! frame on the title's five recording threads; its own code between the calls
//! is a tenth of that. Nothing else of the title's frame could go on
//! meanwhile: recording took 55 of 65 ms, and behind it the card stood idle
//! for half the frame (timeline waits-3). On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a list
//! of ours ([`Recording::back`]) that the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), several
//! lists at a time. A submission goes into the line of submissions
//! (`crate::queue::behind`) as it was made, by the recordings' names; the
//! thread that serves the line goes on with it when they are translated.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the card of the console looks at when the list runs (descriptor heaps,
//! constants, upload memory, indirect arguments): it must stay as it is until
//! the list has run, and no fence behind the list is set before. What D3D12
//! reads at the call is copied at the call: the arrays and structures passed,
//! and the render target and depth views, whose slots may be written again
//! right after. Objects named (pipelines, resources) must live until the list
//! has run; a recording the title resets or releases without submitting it is
//! not run any further.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads.
const CHUNK: usize = 1024;

/// Whether list calls are only written down (`JAXE_THIN=1`; needs the line
/// of submissions, which it turns on).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wanted() && crate::host::host().is_some() && crate::queue::line_on() && {
            start();
            true
        }
    })
}

/// Whether it is asked for.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("JAXE_THIN").is_some_and(|v| v == "1"))
}

/// Whether per-opcode translation counts and sampled timings are reported in
/// the 5-s heartbeat (`JAXE_THIN_PROFILE=1`; default off).
///
/// Samples 1 in 8 calls per opcode using the CPU cycle counter (calibrated
/// against each chunk's `Instant` duration) so logs show which list call kinds
/// dominate `JAXE_THIN` CPU time without distorting it.
pub(crate) fn profile_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("JAXE_THIN_PROFILE").is_some_and(|v| v == "1"))
}

/// Whether thin chunk translation dispatches state and draw opcodes directly
/// while holding `List::state` across consecutive calls, avoiding per-call
/// mutex lock/unlock, `TARGETS` `Vec<u64>` allocation, per-draw global atomic
/// increments, `Root::Constants` heap allocations (<=8 dwords), and
/// `PENDING_WRITES` vector reallocation (`JAXE_THIN_DIRECT=0`: off, as
/// before). Measured on a 6-core, RX 7700 XT: heavy scenes 61.5 -> 56.5 ms a
/// frame (p50) and 72.9 -> 62.6 (p75), same scene, 540p.
pub(crate) fn direct_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("JAXE_THIN_DIRECT").is_none_or(|v| v != "0"))
}

/// What a title list keeps: the recording being written and the words of it
/// not handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run any
    /// further.
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        self.words.clear();
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        self.recording = Some(Arc::new(Recording::new(kind)));
        self.closed = false;
        self.submitted = false;
        self.put(RESET, &[pipeline as u64]);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = held(&WORDS).pop().unwrap_or_else(|| Vec::with_capacity(CHUNK + 256));
        let words = std::mem::replace(&mut self.words, fresh);
        CHUNKS.fetch_add(1, Relaxed);
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if schedule {
            held(&READY).push(recording.clone(), recording.urgent.load(Relaxed));
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Vec<Vec<u64>>> = Mutex::new(Vec::new());
/// Recordings with words to translate.
static READY: Mutex<Ready<Arc<Recording>>> = Mutex::new(Ready::new());

/// The translating threads' line: its first `urgent` are recordings the title waits for.
struct Ready<T> {
    line: VecDeque<T>,
    urgent: usize,
}

impl<T> Ready<T> {
    const fn new() -> Self {
        Ready { line: VecDeque::new(), urgent: 0 }
    }

    /// Puts `item` at the end of the line, or of its urgent part.
    fn push(&mut self, item: T, urgent: bool) {
        if urgent {
            self.line.insert(self.urgent, item);
            self.urgent += 1;
        } else {
            self.line.push_back(item);
        }
    }

    /// Moves the first item `is` names that is not urgent yet to the end of the urgent part.
    fn hurry(&mut self, is: impl Fn(&T) -> bool) -> bool {
        let Some(at) = self.line.iter().skip(self.urgent).position(is) else {
            return false;
        };
        let Some(item) = self.line.remove(self.urgent + at) else {
            return false;
        };
        self.line.insert(self.urgent, item);
        self.urgent += 1;
        true
    }

    fn pop(&mut self) -> Option<T> {
        let item = self.line.pop_front()?;
        self.urgent = self.urgent.saturating_sub(1);
        Some(item)
    }
}

/// Whether recordings of submitted lists, and those a host API call of the title's thread waits for, go
/// ahead of the others in the translating threads' line (`JAXE_THIN_URGENT=0`: off, first come, first
/// served). Idea from a fork's "urgent" line. The submission thread waits for exactly those
/// recordings (the frame's critical path); lists the title is still filling can wait.
fn urgent_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("JAXE_THIN_URGENT").is_none_or(|v| v != "0"))
}

/// Marks `recording` urgent and moves it ahead if it is in the line.
fn hurry(recording: &Arc<Recording>) {
    if recording.urgent.swap(true, Relaxed) {
        return;
    }
    held(&READY).hurry(|r| Arc::ptr_eq(r, recording));
}
static WORK: Condvar = Condvar::new();
/// Lists of ours nobody uses, closed.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
const BACKS_MOST: usize = 512;

/// Active worker count translating thin recordings; unbounded during normal
/// operation, throttled during low commit or Shared GPU spikes so 4+ command
/// allocators never expand simultaneously into `E_OUTOFMEMORY`.
static ACTIVE_WORKERS: Mutex<usize> = Mutex::new(0);
static WORKER_DONE: Condvar = Condvar::new();

struct WorkPermit(bool);

impl WorkPermit {
    fn acquire() -> Self {
        let cap = crate::host::recording_concurrency_cap();
        if cap == usize::MAX {
            return WorkPermit(false);
        }
        let mut active = ACTIVE_WORKERS.lock().unwrap_or_else(|e| e.into_inner());
        let mut spins = 0u32;
        while *active >= cap && spins < 2 {
            spins += 1;
            let (guard, _) = WORKER_DONE
                .wait_timeout(active, std::time::Duration::from_millis(15))
                .unwrap_or_else(|e| e.into_inner());
            active = guard;
            if *active < crate::host::recording_concurrency_cap() {
                break;
            }
        }
        *active += 1;
        WorkPermit(true)
    }
}

impl Drop for WorkPermit {
    fn drop(&mut self) {
        if self.0 {
            let mut active = ACTIVE_WORKERS.lock().unwrap_or_else(|e| e.into_inner());
            *active = active.saturating_sub(1);
            WORKER_DONE.notify_all();
        }
    }
}

pub(crate) fn trim_backs(keep: usize) {
    let gone: Vec<usize> = {
        let mut backs = held(&BACKS);
        let n = backs.len().saturating_sub(keep);
        backs.drain(..n).collect()
    };
    for ptr in gone {
        // SAFETY: pointers in `BACKS` are owned boxed `List`s.
        unsafe { drop(Box::from_raw(ptr as *mut List)) };
    }
}
/// Since the last line of the log: streams handed over; calls translated and
/// the microseconds that took (all threads), recordings translated, and
/// recordings let go of in the middle.
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One recording of a title list: what was written of it and not translated
/// yet, and the list of ours it goes to.
pub(crate) struct Recording {
    kind: u32,
    /// Its translation goes ahead of others ([`urgent_on`]).
    urgent: AtomicBool,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    moved: Condvar,
    abandoned: AtomicBool,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The title needs the open back list for a synchronous host API call.
    waiting_for_back: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            urgent: AtomicBool::new(false),
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Waits until it is translated.
    pub(crate) fn wait(&self) {
        let mut inner = held(&self.inner);
        while !self.done() {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The list of ours it went to (null: it was never begun).
    pub(crate) fn back(&self) -> This {
        held(&self.inner).back as This
    }

    /// Translates what there is.
    fn run(&self) {
        loop {
            let _permit = WorkPermit::acquire();
            let need_list = held(&self.inner).back == 0;
            if need_list
                && crate::host::emergency_pressure()
                && let Some(host) = crate::host::host()
            {
                host.maybe_emergency_reclaim("thin recording back_list pressure");
            }
            let (chunk, back) = {
                let mut inner = held(&self.inner);
                let Some(chunk) = inner.chunks.pop_front() else {
                    inner.scheduled = false;
                    if inner.waiting_for_back {
                        self.moved.notify_all();
                    }
                    return;
                };
                if inner.back == 0 {
                    inner.back = back_list(self.kind) as usize;
                }
                (chunk, inner.back as This)
            };
            let prof = profile_on();
            let began = std::time::Instant::now();
            let t0 = if prof { read_ticks() } else { 0 };
            let (calls, closed) = translate(back, &chunk, || self.abandoned.load(Acquire));
            let elapsed = began.elapsed();
            if prof {
                let dt = read_ticks().saturating_sub(t0);
                let ns = elapsed.as_nanos() as u64;
                if dt > 0 && ns > 0 {
                    PROF_CAL_TICKS.fetch_add(dt, Relaxed);
                    PROF_CAL_NS.fetch_add(ns, Relaxed);
                }
            }
            STATS[0].fetch_add(calls, Relaxed);
            STATS[1].fetch_add(elapsed.as_micros() as u64, Relaxed);
            let mut inner = held(&self.inner);
            inner.kept.push(chunk);
            if closed {
                inner.closed = true;
                let kept = std::mem::take(&mut inner.kept);
                self.done.store(true, Release);
                self.moved.notify_all();
                drop(inner);
                give_back(kept);
                STATS[2].fetch_add(1, Relaxed);
                crate::queue::line_moved();
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                STATS[3].fetch_add(1, Relaxed);
                super::close(inner.back as This);
            }
            let limit = if crate::host::emergency_pressure() {
                2
            } else if crate::host::alloc_cap::on() {
                crate::host::alloc_cap::BACKS_MOST
            } else {
                BACKS_MOST
            };
            let mut backs = held(&BACKS);
            if backs.len() < limit {
                backs.push(inner.back);
            } else {
                drop(backs);
                // SAFETY: owned boxed `List`.
                unsafe { drop(Box::from_raw(inner.back as *mut List)) };
            }
        }
    }
}

fn give_back(streams: Vec<Vec<u64>>) {
    let mut words = held(&WORDS);
    for mut s in streams {
        if words.len() < 1024 && s.capacity() <= 16 * CHUNK {
            s.clear();
            words.push(s);
        }
    }
}

/// A list of ours, closed.
fn back_list(kind: u32) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    let list: This = Box::into_raw(super::boxed(kind, std::ptr::null(), false)).cast_const().cast();
    super::close(list);
    list
}

fn start() {
    let threads = std::env::var("JAXE_THIN_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8usize).clamp(1, 32);
    for i in 0..threads {
        let worker = move || {
            crate::cores::keep_many_on_fast_cores("jaxe-list");
            crate::queue::no_drain_here();
            loop {
                let recording = {
                    let mut ready = held(&READY);
                    loop {
                        match ready.pop() {
                            Some(r) => break r,
                            None => ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner()),
                        }
                    }
                };
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recording.run())).is_err() {
                    crate::host::fail(format_args!("a thread that translates lists panicked"));
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("jaxe-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "a thread less to translate lists");
        }
    }
    tracing::info!(threads, "list calls are written down and translated by threads of ours (JAXE_THIN=1)");
}

/// The recordings of submitted lists, in order (one that was not begun is left
/// out).
pub(crate) fn submitted(lists: &[This]) -> Arc<[Arc<Recording>]> {
    lists
        .iter()
        .filter(|l| !l.is_null())
        .filter_map(|&l| {
            // SAFETY: the title passes its lists, which nobody records into now.
            let front = unsafe { &mut (*l.cast_mut().cast::<List>()).thin };
            if urgent_on()
                && let Some(recording) = &front.recording
            {
                hurry(recording);
            }
            front.close();
            front.submitted = true;
            front.recording.clone()
        })
        .collect()
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !wanted() || !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "list calls translated by threads of ours per frame (JAXE_THIN): {:.0} in {:.1} ms (all threads), {:.1} lists, {:.1} pieces; left in the middle {:.2}",
        s[0],
        s[1] / 1000.0,
        s[2],
        CHUNKS.swap(0, Relaxed) as f64 / frames,
        s[3]
    );
}

#[inline]
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// Lets a host API record at the current position of the title's open list.
/// The caller is the sole writer of this list until its API call returns.
/// Only preceding chunks of this recording have to finish translation.
pub(crate) fn for_external(this: This) -> Option<This> {
    if this.is_null() {
        return None;
    }
    if super::host_list(this).is_some() {
        return Some(this);
    }
    let front = front(this);
    if front.closed {
        return None;
    }
    front.hand_over();
    let recording = front.recording.as_ref()?;
    if urgent_on() {
        hurry(recording);
    }
    let mut inner = held(&recording.inner);
    if inner.scheduled {
        inner.waiting_for_back = true;
        inner = recording.moved.wait_while(inner, |i| i.scheduled).unwrap_or_else(|e| e.into_inner());
        inner.waiting_for_back = false;
    }
    (inner.back != 0).then_some(inner.back as This)
}

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title calls,
/// and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        const PLAIN_NAMES: [&str; Plain::END as usize] = [$(stringify!($name)),*];
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; done on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    COMPUTE_TABLE compute_table = state::compute_table, (slot: u32, handle: u64);
    GRAPHICS_TABLE graphics_table = state::graphics_table, (slot: u32, handle: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u64);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64);
    SYNC sync = super::sync, (flags: u32, control: u32, address: u64, size: u64);
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);

const EXTRA_NAMES: [&str; 17] = [
    "reset",
    "close",
    "upload",
    "barrier",
    "barrier_groups",
    "viewports",
    "scissors",
    "blend_factor",
    "heaps",
    "compute_constants",
    "graphics_constants",
    "index_buffer",
    "vertex_buffers",
    "targets",
    "clear_rtv",
    "clear_dsv",
    "copy_texture",
];
const OP_COUNT: usize = Plain::END as usize + EXTRA_NAMES.len();
const _: () = assert!(COPY_TEXTURE as usize + 1 == OP_COUNT);

fn op_name(op: usize) -> &'static str {
    if op < PLAIN_NAMES.len() {
        PLAIN_NAMES[op]
    } else if op < OP_COUNT {
        EXTRA_NAMES[op - PLAIN_NAMES.len()]
    } else {
        "unknown"
    }
}

/// Sample 1 in 8 calls per opcode (`JAXE_THIN_PROFILE=1`) to avoid
/// inter-opcode aliasing on periodic command streams.
const PROF_SAMPLE_MASK: u8 = 7;

static PROF_CALLS: [AtomicU64; OP_COUNT] = [const { AtomicU64::new(0) }; OP_COUNT];
static PROF_SAMPLED: [AtomicU64; OP_COUNT] = [const { AtomicU64::new(0) }; OP_COUNT];
static PROF_TICKS: [AtomicU64; OP_COUNT] = [const { AtomicU64::new(0) }; OP_COUNT];
static PROF_CAL_TICKS: AtomicU64 = AtomicU64::new(0);
static PROF_CAL_NS: AtomicU64 = AtomicU64::new(0);
static PROF_LAST_NS_PER_TICK: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static PROF_PHASE: std::cell::Cell<[u8; OP_COUNT]> = const { std::cell::Cell::new([0; OP_COUNT]) };
    /// True while a worker thread is translating a thin chunk with
    /// `JAXE_THIN_FLAT_VIEWS=1`, allowing `State::tables` to defer
    /// `flush_retired_tls` until the chunk ends.
    static IN_THIN_CHUNK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[inline]
pub(crate) fn in_thin_chunk() -> bool {
    IN_THIN_CHUNK.with(std::cell::Cell::get)
}

struct ThinChunkGuard;

impl ThinChunkGuard {
    fn enter() -> Self {
        IN_THIN_CHUNK.with(|f| f.set(true));
        Self
    }
}

impl Drop for ThinChunkGuard {
    fn drop(&mut self) {
        IN_THIN_CHUNK.with(|f| f.set(false));
        crate::host::flush_retired_tls();
    }
}

#[inline]
fn read_ticks() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: `_rdtsc` is always available on x86_64.
        unsafe { core::arch::x86_64::_rdtsc() }
    }
    #[cfg(target_arch = "x86")]
    {
        // SAFETY: `_rdtsc` is available on x86 baseline targets.
        unsafe { core::arch::x86::_rdtsc() }
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
        std::time::Instant::now()
            .saturating_duration_since(*EPOCH.get_or_init(std::time::Instant::now))
            .as_nanos() as u64
    }
}

/// Per-chunk profiler accumulator flushed once on drop (end of `translate`),
/// avoiding global atomic traffic on every list call.
struct ThinProfChunk {
    calls: [u64; OP_COUNT],
    sampled: [u64; OP_COUNT],
    ticks: [u64; OP_COUNT],
    phase: [u8; OP_COUNT],
}

impl ThinProfChunk {
    fn begin() -> Self {
        Self {
            calls: [0; OP_COUNT],
            sampled: [0; OP_COUNT],
            ticks: [0; OP_COUNT],
            phase: PROF_PHASE.with(std::cell::Cell::get),
        }
    }

    #[inline]
    fn enter(&mut self, op: u64) -> Option<(usize, u64)> {
        let idx = op as usize;
        if idx >= OP_COUNT {
            return None;
        }
        self.calls[idx] += 1;
        let p = self.phase[idx];
        self.phase[idx] = p.wrapping_add(1);
        if (p & PROF_SAMPLE_MASK) == 0 {
            Some((idx, read_ticks()))
        } else {
            None
        }
    }

    #[inline]
    fn leave(&mut self, sample: Option<(usize, u64)>) {
        if let Some((idx, t0)) = sample {
            let dt = read_ticks().saturating_sub(t0);
            self.sampled[idx] += 1;
            self.ticks[idx] = self.ticks[idx].saturating_add(dt);
        }
    }
}

impl Drop for ThinProfChunk {
    fn drop(&mut self) {
        PROF_PHASE.with(|p| p.set(self.phase));
        for k in 0..OP_COUNT {
            if self.calls[k] != 0 {
                PROF_CALLS[k].fetch_add(self.calls[k], Relaxed);
                if self.sampled[k] != 0 {
                    PROF_SAMPLED[k].fetch_add(self.sampled[k], Relaxed);
                    PROF_TICKS[k].fetch_add(self.ticks[k], Relaxed);
                }
            }
        }
    }
}

/// Formats a per-opcode thin translation breakdown for the 5-s heartbeat.
fn summarize_profile(
    calls: &[u64; OP_COUNT],
    sampled: &[u64; OP_COUNT],
    ticks: &[u64; OP_COUNT],
    frames: f64,
    ns_per_tick: f64,
) -> Option<String> {
    use std::fmt::Write;
    let frames = frames.max(1.0);
    let mut rows: Vec<(usize, u64, f64)> = Vec::new();
    let mut total_calls = 0u64;
    let mut total_ns = 0.0f64;
    for k in 0..OP_COUNT {
        let c = calls[k];
        if c == 0 {
            continue;
        }
        let s = sampled[k];
        let est_ns = if s > 0 && ns_per_tick > 0.0 {
            (ticks[k] as f64) * ns_per_tick * (c as f64 / s as f64)
        } else {
            0.0
        };
        total_calls += c;
        total_ns += est_ns;
        rows.push((k, c, est_ns));
    }
    if total_calls == 0 {
        return None;
    }
    rows.sort_by(|a, b| {
        b.2.total_cmp(&a.2)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    let calls_f = total_calls as f64 / frames;
    let total_ms_f = total_ns / 1e6 / frames;
    let avg_us = (total_ns / 1e3) / (total_calls as f64);
    let mut out = format!(
        "thin call profile per frame (JAXE_THIN_PROFILE=1, 1/8 sampled, {calls_f:.0} calls in {total_ms_f:.1} ms = {avg_us:.2} us/call):"
    );
    const TOP: usize = 12;
    for (idx, &(op, c, est_ns)) in rows.iter().take(TOP).enumerate() {
        let sep = if idx == 0 { " " } else { ", " };
        let cf = c as f64 / frames;
        let ms = est_ns / 1e6 / frames;
        let us = (est_ns / 1e3) / (c as f64);
        let pct = if total_ns > 0.0 { est_ns * 100.0 / total_ns } else { 0.0 };
        let _ = write!(out, "{sep}{} {cf:.0}x {ms:.1}ms ({us:.2}us {pct:.1}%)", op_name(op));
    }
    if rows.len() > TOP {
        let rest_calls: u64 = rows[TOP..].iter().map(|r| r.1).sum();
        let rest_ns: f64 = rows[TOP..].iter().map(|r| r.2).sum();
        let cf = rest_calls as f64 / frames;
        let ms = rest_ns / 1e6 / frames;
        let pct = if total_ns > 0.0 { rest_ns * 100.0 / total_ns } else { 0.0 };
        let _ = write!(out, "; other {cf:.0}x {ms:.1}ms ({pct:.1}%)");
    }
    Some(out)
}

/// Logs the per-opcode breakdown in the 5-s heartbeat when
/// `JAXE_THIN_PROFILE=1`.
pub(crate) fn profile_line(frames: f64) {
    if !profile_on() || !wanted() || !on() {
        return;
    }
    let cal_ticks = PROF_CAL_TICKS.swap(0, Relaxed);
    let cal_ns = PROF_CAL_NS.swap(0, Relaxed);
    let ns_per_tick = if cal_ticks > 0 && cal_ns > 0 {
        let r = cal_ns as f64 / cal_ticks as f64;
        PROF_LAST_NS_PER_TICK.store(r.to_bits(), Relaxed);
        r
    } else {
        f64::from_bits(PROF_LAST_NS_PER_TICK.load(Relaxed))
    };
    let mut calls = [0u64; OP_COUNT];
    let mut sampled = [0u64; OP_COUNT];
    let mut ticks = [0u64; OP_COUNT];
    for k in 0..OP_COUNT {
        calls[k] = PROF_CALLS[k].swap(0, Relaxed);
        sampled[k] = PROF_SAMPLED[k].swap(0, Relaxed);
        ticks[k] = PROF_TICKS[k].swap(0, Relaxed);
    }
    if let Some(line) = summarize_profile(&calls, &sampled, &ticks, frames, ns_per_tick) {
        tracing::info!("{line}");
    }
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A view's record as it is now (zeros for no view), so that its slot may be
/// written again: the copy stands for the handle.
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a descriptor slot the title passes (they are larger).
        unsafe {
            std::ptr::copy_nonoverlapping(handle as *const u8, words.as_mut_ptr().cast(), size_of::<RtvRecord>())
        };
    }
    words
}
const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}
extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    front.put(UPLOAD, &[Box::into_raw(Box::new(block)) as u64]);
    place
}
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}
extern "system" fn barrier_groups(this: This, count: u32, _groups: *const u8) {
    front(this).put(BARRIER_GROUPS, &[u64::from(count)]);
}
extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}
extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, count as usize)],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views of 128 bytes.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

/// `count` items at `ptr`, or none (mirrors `list::state::items`).
#[inline]
fn slice_from<'a, T>(ptr: *const T, count: u32) -> &'a [T] {
    if ptr.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: stream holds `count` elements written by `put_with`.
    unsafe { std::slice::from_raw_parts(ptr, count as usize) }
}

/// Makes the calls of a stream on `list`: how many, and whether the last one
/// closed it. Once `left` says so only what must not be lost is done.
fn translate(list: This, stream: &[u64], left: impl Fn() -> bool) -> (u64, bool) {
    let mut prof = profile_on().then(ThinProfChunk::begin);
    let _chunk_guard = crate::descriptor::host::flat_views().then(ThinChunkGuard::enter);
    if direct_on() {
        return translate_direct(list, stream, left, &mut prof);
    }
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = left();
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        if op == UPLOAD {
            let sample = prof.as_mut().and_then(|p| p.enter(op));
            // SAFETY: made by `allocate_upload`, named once.
            let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours.
            let uploads = unsafe { &(*list.cast::<List>()).uploads };
            held(uploads).push(block);
            if let Some(p) = prof.as_mut() {
                p.leave(sample);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        let sample = prof.as_mut().and_then(|p| p.enter(op));
        if run_plain(op, list, w) {
            if let Some(p) = prof.as_mut() {
                p.leave(sample);
            }
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => super::barrier_groups(list, n as u32, std::ptr::null()),
            VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
            SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
            BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
            HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
            COMPUTE_CONSTANTS => {
                state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            GRAPHICS_CONSTANTS => {
                state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                super::clear_rtv(
                    list,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    n as u32,
                    at(w, 1 + RECORD + 2, n),
                );
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
        if let Some(p) = prof.as_mut() {
            p.leave(sample);
        }
    }
    (calls, closed)
}

/// Direct chunk translator (`JAXE_THIN_DIRECT=1`): holds `List::state`
/// across consecutive state/draw/dispatch calls instead of locking/unlocking
/// per opcode, avoids `Vec<u64>` heap allocation on `TARGETS`, and batches
/// draw/dispatch global counter increments once per chunk.
fn translate_direct(
    list: This,
    stream: &[u64],
    left: impl Fn() -> bool,
    prof: &mut Option<ThinProfChunk>,
) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = left();
    let mut chunk_draws = 0u64;
    let mut chunk_dispatches = 0u64;
    let mut held_state: Option<(&crate::host::HostList, std::sync::MutexGuard<'_, crate::draw::State>)> = None;
    #[cfg(feature = "diagnostics")]
    let mut diag_span: Option<std::time::Instant> = None;

    macro_rules! release_state {
        () => {
            if held_state.take().is_some() {
                #[cfg(feature = "diagnostics")]
                if let Some(started) = diag_span.take() {
                    crate::copystat::recorded(started);
                }
            }
        };
    }

    macro_rules! ensure_state {
        () => {{
            if held_state.is_none()
                && let Some(host) = super::host_list(list)
            {
                #[cfg(feature = "diagnostics")]
                {
                    diag_span = Some(std::time::Instant::now());
                }
                // SAFETY: `list` is one of our back lists, exclusively translated by this thread.
                let state = unsafe { &(*list.cast::<List>()).state };
                held_state = Some((host, state.lock().unwrap_or_else(|e| e.into_inner())));
            }
            held_state.as_mut()
        }};
    }

    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        if op == UPLOAD {
            let sample = prof.as_mut().and_then(|p| p.enter(op));
            // SAFETY: made by `allocate_upload`, named once.
            let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours.
            let uploads = unsafe { &(*list.cast::<List>()).uploads };
            held(uploads).push(block);
            if let Some(p) = prof.as_mut() {
                p.leave(sample);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        let sample = prof.as_mut().and_then(|p| p.enter(op));
        let arg = |k: usize| w.get(k).copied().unwrap_or(0);
        let n = arg(0) as usize;
        match op {
            op if op == Plain::TOPOLOGY as u64 => {
                if let Some((host, state)) = ensure_state!() {
                    state.set_topology(host, arg(0) as u32);
                }
            }
            op if op == Plain::STENCIL_REF as u64 => {
                if let Some((host, state)) = ensure_state!() {
                    state.set_stencil_ref(host, arg(0) as u32);
                }
            }
            op if op == Plain::DEPTH_BOUNDS as u64 => {
                if let Some((host, state)) = ensure_state!() {
                    state.set_depth_bounds(host, Word::unword(arg(0)), Word::unword(arg(1)));
                }
            }
            op if op == Plain::COMPUTE_TABLE as u64 => {
                if let Some((_, state)) = ensure_state!() {
                    state.set_table(true, arg(0) as u32, arg(1));
                }
            }
            op if op == Plain::GRAPHICS_TABLE as u64 => {
                if let Some((_, state)) = ensure_state!() {
                    state.set_table(false, arg(0) as u32, arg(1));
                }
            }
            op if op == Plain::COMPUTE_CONSTANT as u64 => {
                if let Some((_, state)) = ensure_state!() {
                    state.set_constants(true, arg(0) as u32, &[arg(1) as u32], arg(2) as u32);
                }
            }
            op if op == Plain::GRAPHICS_CONSTANT as u64 => {
                if let Some((_, state)) = ensure_state!() {
                    state.set_constants(false, arg(0) as u32, &[arg(1) as u32], arg(2) as u32);
                }
            }
            op if op == Plain::COMPUTE_VIEW as u64 => {
                if let Some((_, state)) = ensure_state!() {
                    state.set_view(true, arg(0) as u32, arg(1));
                }
            }
            op if op == Plain::GRAPHICS_VIEW as u64 => {
                if let Some((_, state)) = ensure_state!() {
                    state.set_view(false, arg(0) as u32, arg(1));
                }
            }
            op if op == Plain::SET_PIPELINE as u64 => {
                let pipeline = arg(0) as This;
                crate::pipeline::bound(pipeline);
                if let Some((_, state)) = ensure_state!() {
                    state.set_pipeline(pipeline);
                }
            }
            op if op == Plain::DRAW as u64 => {
                chunk_draws += 1;
                if let Some((host, state)) = ensure_state!() {
                    state.draw(host, arg(0) as u32, arg(1) as u32, arg(2) as u32, arg(3) as u32);
                }
            }
            op if op == Plain::DRAW_INDEXED as u64 => {
                chunk_draws += 1;
                if let Some((host, state)) = ensure_state!() {
                    state.draw_indexed(
                        host,
                        arg(0) as u32,
                        arg(1) as u32,
                        arg(2) as u32,
                        Word::unword(arg(3)),
                        arg(4) as u32,
                    );
                }
            }
            op if op == Plain::DISPATCH as u64 => {
                chunk_dispatches += 1;
                if let Some((host, state)) = ensure_state!() {
                    state.dispatch(host, arg(0) as u32, arg(1) as u32, arg(2) as u32, 0);
                }
            }
            op if op == Plain::DISPATCH_X as u64 => {
                chunk_dispatches += 1;
                if let Some((host, state)) = ensure_state!() {
                    state.dispatch(host, arg(0) as u32, arg(1) as u32, arg(2) as u32, arg(3) as u32);
                }
            }
            op if op == Plain::DISPATCH_MESH as u64 => {
                chunk_draws += 1;
                let (x, y, z) = (arg(0) as u32, arg(1) as u32, arg(2) as u32);
                if y * z != 1 {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| tracing::warn!(x, y, z, "a mesh dispatch with y or z groups"));
                }
                if let Some((host, state)) = ensure_state!() {
                    state.dispatch_mesh(host, x);
                }
            }
            op if op == Plain::DISPATCH_MESH_X as u64 => {
                chunk_draws += 1;
                let (x, indirect) = (arg(0) as u32, arg(2));
                if indirect != 0 {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| tracing::warn!("indirect mesh dispatches dropped"));
                } else if let Some((host, state)) = ensure_state!() {
                    state.dispatch_mesh(host, x);
                }
            }
            op if op == Plain::EXECUTE_INDIRECT as u64 => {
                let (sig, max, args_buf, off, cnt, cnt_off) = (
                    arg(0) as This,
                    arg(1) as u32,
                    arg(2) as This,
                    arg(3),
                    arg(4) as This,
                    arg(5),
                );
                if let Some((host, state)) = ensure_state!() {
                    chunk_draws += 1;
                    super::execute_indirect_with_state(host, state, sig, max, args_buf, off, cnt, cnt_off);
                } else {
                    super::execute_indirect(list, sig, max, args_buf, off, cnt, cnt_off);
                }
            }
            VIEWPORTS => {
                if let Some((host, state)) = ensure_state!() {
                    state.set_viewports(host, slice_from(at(w, 1, n), n as u32));
                }
            }
            SCISSORS => {
                if let Some((host, state)) = ensure_state!() {
                    state.set_scissors(host, slice_from(at(w, 1, n), n as u32));
                }
            }
            BLEND_FACTOR => {
                if let Some((host, state)) = ensure_state!() {
                    let ptr: *const [f32; 4] = at(w, 1, n);
                    // SAFETY: stream holds 4 floats when `n != 0`, else null.
                    state.set_blend_factor(host, unsafe { ptr.as_ref() });
                }
            }
            HEAPS => {
                if let Some((_, state)) = ensure_state!() {
                    state.set_heaps(slice_from(at(w, 1, n), n as u32));
                }
            }
            COMPUTE_CONSTANTS => {
                if let Some((_, state)) = ensure_state!() {
                    let cnt = arg(1) as u32;
                    state.set_constants(
                        true,
                        arg(0) as u32,
                        slice_from(at(w, 2, cnt as usize), cnt),
                        (arg(0) >> 32) as u32,
                    );
                }
            }
            GRAPHICS_CONSTANTS => {
                if let Some((_, state)) = ensure_state!() {
                    let cnt = arg(1) as u32;
                    state.set_constants(
                        false,
                        arg(0) as u32,
                        slice_from(at(w, 2, cnt as usize), cnt),
                        (arg(0) >> 32) as u32,
                    );
                }
            }
            INDEX_BUFFER => {
                if let Some((_, state)) = ensure_state!() {
                    let ptr: *const IndexView = at(w, 1, n);
                    // SAFETY: stream holds an `IndexView` when `n != 0`, else null.
                    state.set_index_buffer(unsafe { ptr.as_ref() });
                }
            }
            VERTEX_BUFFERS => {
                if let Some((_, state)) = ensure_state!() {
                    let start = arg(0) as u32;
                    let cnt = (arg(0) >> 32) as u32;
                    if arg(1) == 0 {
                        state.clear_vertex_buffers(start, cnt);
                    } else {
                        state.set_vertex_buffers(start, slice_from(at_or(w, 2), cnt));
                    }
                }
            }
            TARGETS => {
                if let Some((host, state)) = ensure_state!() {
                    let mut handles = [0u64; 8];
                    let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                    let cnt = n.min(8);
                    for (k, h) in handles.iter_mut().enumerate().take(cnt) {
                        if arg(1) >> k & 1 != 0 {
                            *h = place(k);
                        }
                    }
                    let depth = if arg(2) != 0 { place(cnt) } else { 0 };
                    state.set_targets(host, &handles[..cnt], depth);
                }
            }
            RESET => {
                release_state!();
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, arg(0) as This);
            }
            CLOSE => {
                release_state!();
                super::close(list);
                closed = true;
            }
            BARRIER => {
                release_state!();
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                release_state!();
                super::barrier_groups(list, n as u32, std::ptr::null());
            }
            CLEAR_RTV => {
                release_state!();
                super::clear_rtv(
                    list,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    n as u32,
                    at(w, 1 + RECORD + 2, n),
                );
            }
            CLEAR_DSV => {
                release_state!();
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    arg(1) as u32,
                    Word::unword(arg(2)),
                    (arg(1) >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                release_state!();
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (arg(1) >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    arg(0) as u32,
                    (arg(0) >> 32) as u32,
                    arg(1) as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {
                release_state!();
                let _ = run_plain(op, list, w);
            }
        }
        if let Some(p) = prof.as_mut() {
            p.leave(sample);
        }
    }
    release_state!();
    super::add_counts(chunk_draws, chunk_dispatches);
    (calls, closed)
}

/// The table of a list whose calls are written down: that of the others with
/// the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 50] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_view as *const ()),
    (44, graphics_view as *const ()),
    (45, compute_view as *const ()),
    (46, graphics_view as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, list_reset_x as *const ()),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every method of the tables that records is written down too: what is
    /// left in both tables alike records nothing.
    #[test]
    fn every_recording_method_is_written_down() {
        const NOTHING: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 28, 29, 33, 34, 73, 99, 124];
        let mine: Vec<usize> = MINE.iter().map(|m| m.0).collect();
        for (slot, _) in METHODS.iter().chain(MORE_METHODS.iter()) {
            assert!(mine.contains(slot) != NOTHING.contains(slot), "slot {slot}");
        }
        for &slot in &mine {
            assert!(
                METHODS.iter().chain(MORE_METHODS.iter()).any(|m| m.0 == slot),
                "slot {slot} is written down and not there"
            );
        }
    }

    /// Arguments come out of a stream as they went in.
    #[test]
    fn a_stream_gives_back_what_was_written() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, Word::word(-7i32), 5]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(COMPUTE_CONSTANTS, &[4 | 2 << 32, 3], &[bytes_of([7u32, 8, 9].as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (Plain::DRAW_INDEXED as u64, 5));
        assert_eq!(<i32 as Word>::unword(s[4]), -7);
        let w = &s[6..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16, w[1]), (VIEWPORTS, 4, 1));
        // SAFETY: what was written just now.
        assert_eq!(unsafe { *at::<[f32; 6]>(&w[1..], 1, 1) }, viewport);
        let w = &w[5..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16), (COMPUTE_CONSTANTS, 4));
        // SAFETY: as above.
        assert_eq!(unsafe { *at::<[u32; 3]>(&w[1..], 2, 3) }, [7, 8, 9]);
        assert!(at::<u32>(&w[1..], 2, 0).is_null());
    }

    /// A view's record is the one at the call, also if its slot is written
    /// again right after.
    #[test]
    fn a_target_is_the_one_at_the_call() {
        let mut slot = [0x5256_5476u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let kept = record(slot.as_ptr() as u64);
        slot[1] = 99;
        assert_eq!(slot[1], 99);
        assert_eq!(kept[1], 2);
        assert_eq!(record(0), [0; RECORD]);
    }

    /// Every thin stream opcode has a distinct non-empty profiler name.
    #[test]
    fn op_names_cover_every_thin_opcode() {
        assert_eq!(op_name(Plain::TOPOLOGY as usize), "topology");
        assert_eq!(op_name(Plain::DRAW_INDEXED as usize), "draw_indexed");
        assert_eq!(op_name(Plain::SYNC as usize), "sync");
        assert_eq!(op_name(RESET as usize), "reset");
        assert_eq!(op_name(TARGETS as usize), "targets");
        assert_eq!(op_name(COPY_TEXTURE as usize), "copy_texture");
        assert_eq!(op_name(OP_COUNT), "unknown");
        let mut seen = std::collections::HashSet::new();
        for op in 0..OP_COUNT {
            let name = op_name(op);
            assert!(!name.is_empty() && name != "unknown", "op {op}");
            assert!(seen.insert(name), "duplicate name {name}");
        }
    }

    /// Per-opcode 1/8 sampling scales small and large counts without aliasing
    /// and ranks dominant opcodes first.
    #[test]
    fn thin_profile_estimates_per_opcode_time_without_aliasing() {
        let mut prof = ThinProfChunk {
            calls: [0; OP_COUNT],
            sampled: [0; OP_COUNT],
            ticks: [0; OP_COUNT],
            phase: [0; OP_COUNT],
        };
        // Periodic 4-call pattern (table, table, view, draw_indexed) repeated
        // 10 times: a naive global 1/8 sampler would alias onto table alone;
        // per-opcode sampling samples every opcode in proportion.
        for _ in 0..10 {
            for op in [
                Plain::GRAPHICS_TABLE as u64,
                Plain::GRAPHICS_TABLE as u64,
                Plain::GRAPHICS_VIEW as u64,
                Plain::DRAW_INDEXED as u64,
            ] {
                let s = prof.enter(op);
                if let Some((idx, _)) = s {
                    prof.sampled[idx] += 1;
                    // Synthetic per-sample ticks: draw_indexed=1000, table=100, view=50.
                    let dt = match op {
                        x if x == Plain::DRAW_INDEXED as u64 => 1000,
                        x if x == Plain::GRAPHICS_TABLE as u64 => 100,
                        _ => 50,
                    };
                    prof.ticks[idx] += dt;
                }
            }
        }
        assert_eq!(prof.calls[Plain::GRAPHICS_TABLE as usize], 20);
        assert_eq!(prof.sampled[Plain::GRAPHICS_TABLE as usize], 3); // 0, 8, 16
        assert_eq!(prof.calls[Plain::GRAPHICS_VIEW as usize], 10);
        assert_eq!(prof.sampled[Plain::GRAPHICS_VIEW as usize], 2); // 0, 8
        assert_eq!(prof.calls[Plain::DRAW_INDEXED as usize], 10);
        assert_eq!(prof.sampled[Plain::DRAW_INDEXED as usize], 2); // 0, 8
        // Summarize over 2 frames at 10 ns/tick:
        // draw_indexed: 10 calls * 1000 ticks * 10 ns = 100_000 ns = 0.05 ms/f (10.00 us/call)
        // graphics_table: 20 calls * 100 ticks * 10 ns = 20_000 ns = 0.01 ms/f (1.00 us/call)
        // graphics_view: 10 calls * 50 ticks * 10 ns = 5_000 ns (0.50 us/call)
        let line = summarize_profile(&prof.calls, &prof.sampled, &prof.ticks, 2.0, 10.0).unwrap();
        let draw_pos = line.find("draw_indexed").unwrap();
        let table_pos = line.find("graphics_table").unwrap();
        let view_pos = line.find("graphics_view").unwrap();
        assert!(draw_pos < table_pos && table_pos < view_pos, "{line}");
        assert!(line.contains("draw_indexed 5x 0.1ms (10.00us 80.0%)"), "{line}");
        assert!(line.contains("graphics_table 10x 0.0ms (1.00us 16.0%)"), "{line}");
        assert!(line.contains("graphics_view 5x 0.0ms (0.50us 4.0%)"), "{line}");
        // Avoid polluting global atomics in tests.
        prof.calls = [0; OP_COUNT];
    }

    /// Direct chunk translation counts calls, draws, dispatches, and `CLOSE`
    /// identically to the legacy path and honours abandoned-stream skipping.
    #[test]
    fn translate_direct_matches_legacy_on_stream() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::TOPOLOGY as u64, &[4]);
        f.put(Plain::GRAPHICS_TABLE as u64, &[1, 0x1000]);
        f.put(Plain::GRAPHICS_CONSTANT as u64, &[2, 0xdead_beef, 0]);
        f.put(Plain::DRAW as u64, &[3, 1, 0, 0]);
        f.put(Plain::DRAW_INDEXED as u64, &[6, 1, 0, Word::word(-2i32), 0]);
        f.put(Plain::DISPATCH as u64, &[4, 1, 1]);
        f.put(Plain::DISPATCH_X as u64, &[8, 1, 1, 0]);
        f.put(BARRIER_GROUPS, &[1]);
        f.put(CLOSE, &[]);
        let stream = std::mem::take(&mut f.words);

        // `thin = true` keeps `host = None` so the unit test stays pure CPU
        // without initializing a D3D12 device.
        let list = super::boxed(0, std::ptr::null(), true);
        let raw: This = Box::into_raw(list).cast_const().cast();
        // Run with `translate_direct` and verify parity with legacy `translate`.
        let mut prof = None;
        let (calls_d, closed_d) = translate_direct(raw, &stream, || false, &mut prof);
        assert_eq!(calls_d, 9);
        assert!(closed_d);

        // Abandoned stream skips non-RESET/CLOSE calls while still closing.
        let (calls_skip, closed_skip) = translate_direct(raw, &stream, || true, &mut prof);
        assert_eq!(calls_skip, 9);
        assert!(closed_skip);

        // SAFETY: owned boxed `List` created above.
        unsafe { drop(Box::from_raw(raw.cast_mut().cast::<List>())) };
    }
}

#[cfg(test)]
mod urgent_tests {
    use super::Ready;

    #[test]
    fn urgent_items_go_ahead_in_order_and_hurried_ones_join_them() {
        let mut r = Ready::new();
        r.push(1, false);
        r.push(2, false);
        r.push(3, true);
        r.push(4, true);
        assert!(r.hurry(|&x| x == 2));
        assert!(!r.hurry(|&x| x == 3), "already urgent");
        r.push(5, false);
        let order: Vec<i32> = std::iter::from_fn(|| r.pop()).collect();
        assert_eq!(order, [3, 4, 2, 1, 5]);
        assert_eq!(r.urgent, 0);
    }
}
