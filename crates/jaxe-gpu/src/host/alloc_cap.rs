//! A bound on command-allocator memory (`JAXE_ALLOCATOR_CAP_MB=N`, N MB;
//! off by default: allocators and the idle pools stay as before).
//!
//! A D3D12 command allocator keeps the memory of the largest recording it
//! ever took over every reset, and the idle pools keep hundreds of them
//! (`JAXE_LIST_IDLE_MOST` 512 host lists, 512 preludes, 512 back lists).
//! D3D12 does not say how big an allocator is, so each host list's is
//! estimated from the calls recorded into it ([`super::rec::Rec`] counts
//! every use) times `JAXE_ALLOCATOR_CALL_BYTES` (96 by default; the
//! ignored test `probe` below measures it on a driver). With the switch:
//! - an allocator whose high-water mark is past [`DROP_HWM`] while its last
//!   recording took under half of that is replaced by a new one at its reset
//!   (a list that is always big keeps its allocator: a new one would only
//!   grow again);
//! - a host list with such an allocator, or any while the estimate of all is
//!   past N, is let go instead of kept idle;
//! - the pools keep at most 48 host lists, 64 preludes and 64 back lists,
//!   and idle host lists none took go after 10 s (`JAXE_LIST_IDLE_TRIM_S`
//!   and `JAXE_LIST_IDLE_MOST` still win when set).
//!
//! Why off: replacing allocators and making lists anew costs CPU time
//! (allocation hitches when the pools churn), and whether the driver gives the
//! memory back to Windows when an allocator goes is for the probe to show.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// An allocator with a high-water mark past this (estimated) is replaced at
/// a reset when its last recording took under half of it, and not kept idle.
pub(crate) const DROP_HWM: u64 = 4 << 20;

/// Pool limits with the switch on: host lists, preludes, back lists.
pub(crate) const IDLE_MOST: usize = 48;
pub(crate) const PRELUDES_MOST: usize = 64;
pub(crate) const BACKS_MOST: usize = 64;
/// Idle host lists none took go after this, with the switch on.
pub(crate) const TRIM_MS: u64 = 10_000;

/// The estimated bytes of every host list's allocator, and how many were
/// replaced or let go for their size (for the log line).
static ESTIMATE: AtomicU64 = AtomicU64::new(0);
pub(crate) static DROPPED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The cap in bytes (`None`: the switch is off).
pub(crate) fn cap() -> Option<u64> {
    static CAP: OnceLock<Option<u64>> = OnceLock::new();
    *CAP.get_or_init(|| {
        let mb = std::env::var("JAXE_ALLOCATOR_CAP_MB").ok()?.trim().parse::<u64>().ok()?;
        let cap = (mb > 0).then_some(mb << 20);
        if cap.is_some() {
            tracing::info!(cap_mb = mb, call_bytes = call_bytes(), "command allocator memory bound on (JAXE_ALLOCATOR_CAP_MB)");
        }
        cap
    })
}

pub(crate) fn on() -> bool {
    cap().is_some()
}

/// Whether the estimate of all host lists' allocators is past the cap.
pub(crate) fn over() -> bool {
    cap().is_some_and(|c| ESTIMATE.load(Relaxed) > c)
}

/// Bytes a recorded call is taken to cost in an allocator.
// ponytail: one average for every kind of call; per-kind costs if the probe shows draws and copies far apart.
fn call_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("JAXE_ALLOCATOR_CALL_BYTES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(96).max(1)
    })
}

/// Whether an allocator that took at most `hwm` bytes, and `last` in its
/// last recording, is replaced: big, and mostly unused now.
fn replace_due(hwm: u64, last: u64) -> bool {
    hwm > DROP_HWM && last < hwm / 2
}

/// One host list allocator's estimated high-water mark, counted in the total
/// while it lives.
#[derive(Default)]
pub(crate) struct Mark(AtomicU64);

impl Mark {
    /// A recording of `calls` calls finished (the list is being reset):
    /// whether its allocator should be replaced by a new one.
    pub(crate) fn note(&self, calls: u64) -> bool {
        if !on() {
            return false;
        }
        let last = calls.saturating_mul(call_bytes());
        let hwm = self.0.load(Relaxed);
        if last > hwm {
            ESTIMATE.fetch_add(last - hwm, Relaxed);
            self.0.store(last, Relaxed);
            return false;
        }
        replace_due(hwm, last)
    }

    /// The allocator was replaced by a new, empty one.
    pub(crate) fn replaced(&self) {
        ESTIMATE.fetch_sub(self.0.swap(0, Relaxed), Relaxed);
        DROPPED[0].fetch_add(1, Relaxed);
    }

    /// Whether the list should not be kept idle: its allocator is big, or all
    /// of them are past the cap.
    pub(crate) fn not_idle(&self) -> bool {
        on() && (self.0.load(Relaxed) > DROP_HWM || over())
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        ESTIMATE.fetch_sub(*self.0.get_mut(), Relaxed);
    }
}

/// Once every 15 s with the switch on: the estimate and what was let go.
pub(crate) fn log(idle: usize) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = super::now_ms();
    if !on() || now.saturating_sub(LAST.load(Relaxed)) < 15_000 {
        return;
    }
    LAST.store(now, Relaxed);
    tracing::info!(
        estimate_mb = ESTIMATE.load(Relaxed) >> 20,
        cap_mb = cap().unwrap_or(0) >> 20,
        idle_lists = idle,
        replaced = DROPPED[0].load(Relaxed),
        not_kept_idle = DROPPED[1].load(Relaxed),
        "command allocator memory (estimated, JAXE_ALLOCATOR_CAP_MB)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_only_big_and_mostly_unused() {
        assert!(!replace_due(DROP_HWM, 0), "at the line: kept");
        assert!(replace_due(DROP_HWM + 1, 0));
        assert!(replace_due(16 << 20, (8 << 20) - 1));
        assert!(!replace_due(16 << 20, 8 << 20), "half used: kept");
        assert!(!replace_due(1 << 20, 0), "small: kept");
    }

    /// Measures what command allocators cost in this process on this PC's
    /// card and driver: which private allocations appear when allocators
    /// record, whether a reset keeps them, whether a release gives them back.
    /// Answers "are the 16,192 KB private blocks of the memory map allocator
    /// memory" and calibrates `JAXE_ALLOCATOR_CALL_BYTES`.
    /// `cargo test -p jaxe-gpu --release --lib alloc_cap::tests::probe -- --ignored --nocapture`
    #[test]
    #[ignore = "creates a D3D12 device and a few hundred MB of command memory"]
    fn probe() {
        use std::collections::BTreeMap;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery};

        /// Committed private bytes by allocation base, and whether write-combined.
        fn private() -> BTreeMap<usize, (u64, bool)> {
            let mut out = BTreeMap::new();
            let mut at = 0usize;
            loop {
                // SAFETY: plain data the call fills in.
                let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: any address may be asked about.
                if unsafe { VirtualQuery(at as *const _, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
                    break;
                }
                if m.State == MEM_COMMIT && m.Type == MEM_PRIVATE {
                    let e = out.entry(m.AllocationBase as usize).or_insert((0, false));
                    e.0 += m.RegionSize as u64;
                    e.1 |= m.Protect & PAGE_WRITECOMBINE != 0;
                }
                at = m.BaseAddress as usize + m.RegionSize;
            }
            out
        }
        fn report(what: &str, before: &BTreeMap<usize, (u64, bool)>, now: &BTreeMap<usize, (u64, bool)>) -> u64 {
            let total = |m: &BTreeMap<usize, (u64, bool)>| m.values().map(|v| v.0).sum::<u64>();
            let mut shapes: BTreeMap<(u64, bool), (u32, u64)> = BTreeMap::new();
            for (base, &(bytes, wc)) in now {
                let was = before.get(base).map_or(0, |b| b.0);
                if bytes > was {
                    let s = shapes.entry((bytes >> 10, wc)).or_default();
                    s.0 += 1;
                    s.1 += bytes - was;
                }
            }
            let delta = total(now) as i64 - total(before) as i64;
            println!("{what}: private committed {:+} KB", delta >> 10);
            for ((kb, wc), (n, grew)) in shapes.iter().rev().take(8) {
                println!("    {n} x {kb} KB{} (grew {} KB)", if *wc { " write-combined" } else { "" }, grew >> 10);
            }
            delta.max(0) as u64
        }

        const LISTS: usize = 16;
        const COPIES: u32 = 200_000;
        // SAFETY: plain object creation and recording on a device of our own.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                println!("no D3D12 device");
                return;
            }
            let device = device.unwrap();
            let buffer = || -> ID3D12Resource {
                let mut r: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: 1 << 16,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut r,
                    )
                    .unwrap();
                r.unwrap()
            };
            let (from, to) = (buffer(), buffer());
            let record = |list: &ID3D12GraphicsCommandList, copies: u32| {
                for i in 0..copies {
                    let at = u64::from(i % 255) * 256;
                    list.CopyBufferRegion(&to, at, &from, at, 256);
                }
                list.Close().unwrap();
            };
            let start = private();
            let mut pairs = Vec::new();
            for _ in 0..LISTS {
                let a: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let l: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
                l.Close().unwrap();
                pairs.push((a, l));
            }
            let made = private();
            report(&format!("{LISTS} empty allocators + lists made"), &start, &made);
            for (a, l) in &pairs {
                l.Reset(a, None).unwrap();
                record(l, COPIES);
            }
            let big = private();
            let grew = report(&format!("each recorded {COPIES} copies"), &made, &big);
            println!("    = {} bytes a recorded copy", grew / (LISTS as u64 * u64::from(COPIES)));
            for (a, l) in &pairs {
                a.Reset().unwrap();
                l.Reset(a, None).unwrap();
                record(l, 10);
            }
            let reset = private();
            report("reset, 10 copies each", &big, &reset);
            drop(pairs);
            let gone = private();
            report("allocators + lists released", &reset, &gone);
            report("overall", &start, &gone);
        }
    }
}
