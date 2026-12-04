//! Memory mirror, step 1 (`JAXE_MIRROR=1`, off by default): the card's copies of windows of
//! title memory share one tile of the card's memory per page of title memory.
//!
//! A window in the card's memory (`shadow::window_room_for`) was a buffer of its own; windows
//! overlap (4.9 GB of them over 2.6 GB of title memory on the beach save), so the same bytes lay
//! on the card two times and more, and went up for each. Here a window is a reserved buffer whose
//! 64 KiB tiles are mapped onto tiles of heaps of ours: one tile per page of title memory, by what
//! the page is (a page of a section, whichever view shows it; else its address), so every window
//! and every view over a page reads and writes the same card memory, as the console's one memory.
//! Everything else about a window (what is sent up, compared, fetched back) is as before.
//!
//! Tile mappings into heaps opened on title memory remove the device (`crate::inplace`); these
//! heaps are ours. A window whose title memory is mapped anew is let go
//! (`shadow::in_place_let_go`): its tiles are another page's then.
//!
//! A tile is counted by the windows that map it and given back (to be another page's) when the last
//! of them goes ([`release`]). At most [`most`] bytes of tiles; past that windows are made as before.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

const TILE: u64 = 64 << 10;
/// Tiles of one heap (64 MiB).
const HEAP_TILES: u32 = 1024;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("JAXE_MIRROR").is_some_and(|v| v == "1"))
}

/// The most bytes of tiles (`JAXE_MIRROR_MB`, 3072).
fn most() -> u64 {
    static M: OnceLock<u64> = OnceLock::new();
    *M.get_or_init(|| crate::residency::env_override_u64("JAXE_MIRROR_MB").unwrap_or(3072) << 20)
}

/// Where tiles live: the card's memory, or with `JAXE_MIRROR_HOST=1` the
/// PC's (GPU-only system memory): on an 8 GB card the tiles did not fit
/// beside the textures and spilled anyway, but in the PC's memory the
/// mirror still holds each title page once where windows held it ~2x.
fn heap_place() -> D3D12_HEAP_PROPERTIES {
    static HOST: OnceLock<bool> = OnceLock::new();
    if *HOST.get_or_init(|| std::env::var_os("JAXE_MIRROR_HOST").is_some_and(|v| v == "1")) {
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        }
    } else {
        D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
    }
}

struct Win {
    start: u64,
    buffer: ID3D12Resource,
    keys: Vec<(usize, u64)>,
}

struct Rig {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    value: u64,
    heaps: Vec<ID3D12Heap>,
    /// Tiles taken in the last heap.
    used: u32,
    /// By page (section, offset; or 0 and the address): heap, tile, and how many windows map it.
    tiles: HashMap<(usize, u64), (u32, u32, u32)>,
    /// Tiles no window maps.
    free: Vec<(u32, u32)>,
    /// By window (its buffer's address): where it starts, its buffer, and the pages its tiles are.
    windows: HashMap<usize, Win>,
    /// The windows by where they start (address, buffer's address).
    by_start: std::collections::BTreeSet<(u64, usize)>,
    /// The longest window, for looking back from an address.
    longest: u64,
    /// Reserved buffers of windows gone (nothing on the card uses them), by length: mapped anew
    /// for the next window of that length instead of made.
    spare: HashMap<u64, Vec<ID3D12Resource>>,
}

// SAFETY: free-threaded D3D12 objects, used under the lock.
unsafe impl Send for Rig {}

static RIG: Mutex<Option<Rig>> = Mutex::new(None);
/// Windows made, their bytes, tile bytes, pages found shared with a window made before.
pub(crate) static STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
// [8] bytes of mirrored windows' sends, [9] of them left out (another window's send has them).
// [7] tiles of live windows mapped anew when the title mapped their memory anew.
// [4] ns in window(), [5] ns of it waiting for the mapping, [6] longest wait ns.

fn rig(device: &ID3D12Device) -> windows::core::Result<Rig> {
    // SAFETY: plain creation.
    unsafe {
        // A copy queue of high priority: the mappings do not wait behind the frame's drawing.
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
            ..Default::default()
        })?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        Ok(Rig { queue, fence, value: 0, heaps: Vec::new(), used: HEAP_TILES, tiles: HashMap::new(), free: Vec::new(), windows: HashMap::new(), by_start: Default::default(), longest: 0, spare: HashMap::new() })
    }
}

/// A window over title memory `[start, start + len)` (64 KiB aligned) in the mirror, or `None`
/// (off, not aligned, over [`most`], or the host refused): the caller makes it as before.
pub(crate) fn window(start: u64, len: u64) -> Option<ID3D12Resource> {
    if !on() || start % TILE != 0 || len % TILE != 0 || len == 0 {
        return None;
    }
    let began = std::time::Instant::now();
    let made = window_in(start, len);
    STATS[4].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    made
}

fn window_in(start: u64, len: u64) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    // (Asked before our lock: the views' lock is taken by every fault and mapping call.)
    let page_keys: Vec<(usize, u64)> =
        (0..len / TILE).map(|k| crate::inplace::page_key((start + k * TILE) as usize)).collect();
    let device = &host.device;
    let mut guard = RIG.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        match rig(device) {
            Ok(r) => *guard = Some(r),
            Err(e) => {
                tracing::warn!(error = %e, "memory mirror: no queue; windows as before");
                return None;
            }
        }
    }
    let rig = guard.as_mut()?;
    let pages = (len / TILE) as u32;
    // The tile of each page, new ones taken from the heaps.
    let mut maps: Vec<(u32, u32, u32)> = Vec::with_capacity(pages as usize);
    let mut keys: Vec<(usize, u64)> = Vec::with_capacity(pages as usize);
    let mut shared = 0u64;
    for k in 0..pages {
        let key = page_keys[k as usize];
        let at = match take_tile(rig, device, key) {
            Some((at, was)) => {
                shared += u64::from(was);
                at
            }
            None => {
                give_back(rig, &keys);
                return None;
            }
        };
        keys.push(key);
        maps.push((k, at.0, at.1));
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: len,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let kept = rig.spare.get_mut(&len).and_then(Vec::pop);
    let reserved = match kept {
        Some(r) => r,
        None => {
            let mut reserved: Option<ID3D12Resource> = None;
            // SAFETY: plain creation.
            if unsafe { device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut reserved) }.is_err() {
                give_back(rig, &keys);
                return None;
            }
            reserved?
        }
    };
    let maps: Vec<(u32, u32, u32)> = maps;
    map(rig, &reserved, &maps);
    if !wait(rig) {
        give_back(rig, &keys);
        return None;
    }
    rig.by_start.insert((start, reserved.as_raw() as usize));
    rig.longest = rig.longest.max(len);
    rig.windows.insert(reserved.as_raw() as usize, Win { start, buffer: reserved.clone(), keys });
    STATS[0].fetch_add(1, Ordering::Relaxed);
    STATS[1].fetch_add(len, Ordering::Relaxed);
    STATS[3].fetch_add(shared * TILE, Ordering::Relaxed);
    Some(reserved)
}

/// The tile of page `key`: one a window maps already (and whether it was), one given back, or a
/// new one (a heap more when the last is full, up to [`most`]).
fn take_tile(rig: &mut Rig, device: &ID3D12Device, key: (usize, u64)) -> Option<((u32, u32), bool)> {
    if let Some(t) = rig.tiles.get_mut(&key) {
        t.2 += 1;
        return Some(((t.0, t.1), true));
    }
    let at = match rig.free.pop() {
        Some(at) => at,
        None => {
            if rig.used == HEAP_TILES {
                if (rig.heaps.len() as u64 + 1) * u64::from(HEAP_TILES) * TILE > most() {
                    return None;
                }
                let mut heap: Option<ID3D12Heap> = None;
                // SAFETY: plain creation.
                let made = unsafe {
                    device.CreateHeap(
                        &D3D12_HEAP_DESC {
                            SizeInBytes: u64::from(HEAP_TILES) * TILE,
                            Properties: heap_place(),
                            Alignment: 0,
                            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                        },
                        &mut heap,
                    )
                };
                let Some(heap) = made.ok().and(heap) else {
                    tracing::warn!("memory mirror: no heap; windows as before");
                    return None;
                };
                crate::host::name(&heap, || "memory mirror tiles".into());
                rig.heaps.push(heap);
                rig.used = 0;
                STATS[2].fetch_add(u64::from(HEAP_TILES) * TILE, Ordering::Relaxed);
            }
            let at = (rig.heaps.len() as u32 - 1, rig.used);
            rig.used += 1;
            at
        }
    };
    rig.tiles.insert(key, (at.0, at.1, 1));
    Some((at, false))
}

/// `buffer`'s tiles `maps` (its tile, heap, heap tile) mapped, one call per heap.
fn map(rig: &mut Rig, buffer: &ID3D12Resource, maps: &[(u32, u32, u32)]) {
    let mut maps = maps.to_vec();
    maps.sort_unstable_by_key(|m| m.1);
    for run in maps.chunk_by(|a, b| a.1 == b.1) {
        let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
            run.iter().map(|m| D3D12_TILED_RESOURCE_COORDINATE { X: m.0, Y: 0, Z: 0, Subresource: 0 }).collect();
        let sizes: Vec<D3D12_TILE_REGION_SIZE> =
            run.iter().map(|_| D3D12_TILE_REGION_SIZE { NumTiles: 1, UseBox: false.into(), Width: 1, Height: 1, Depth: 1 }).collect();
        let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; run.len()];
        let starts: Vec<u32> = run.iter().map(|m| m.2).collect();
        let counts = vec![1u32; run.len()];
        // SAFETY: a live reserved buffer and heap of ours; arrays of the stated lengths.
        unsafe {
            rig.queue.UpdateTileMappings(
                buffer,
                coords.len() as u32,
                Some(coords.as_ptr()),
                Some(sizes.as_ptr()),
                &rig.heaps[run[0].1 as usize],
                flags.len() as u32,
                Some(flags.as_ptr()),
                Some(starts.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
}

/// The mappings sent so far are signalled on our fence; the queues that use windows wait for it
/// on the card before their next work ([`order`]), so no CPU waits for them.
fn wait(rig: &mut Rig) -> bool {
    rig.value += 1;
    let began = std::time::Instant::now();
    // SAFETY: our queue and fence.
    let done = unsafe { rig.queue.Signal(&rig.fence, rig.value).is_ok() };
    if done {
        let _ = FENCE.set(rig.fence.clone());
        SIGNALLED.store(rig.value, Ordering::Release);
    }
    let w = began.elapsed().as_nanos() as u64;
    STATS[5].fetch_add(w, Ordering::Relaxed);
    STATS[6].fetch_max(w, Ordering::Relaxed);
    done
}

static FENCE: OnceLock<ID3D12Fence> = OnceLock::new();
/// The last value signalled on [`FENCE`].
static SIGNALLED: AtomicU64 = AtomicU64::new(0);

/// Before `queue` (one of the queues that read or write windows) gets work: it waits, on the card,
/// for the mappings sent until now. `waited` is that queue's own record of the value it waited for.
pub(crate) fn order(queue: &ID3D12CommandQueue, waited: &AtomicU64) {
    let value = SIGNALLED.load(Ordering::Acquire);
    if value == 0 || waited.load(Ordering::Relaxed) >= value {
        return;
    }
    if let Some(fence) = FENCE.get() {
        // SAFETY: a live queue and fence.
        if unsafe { queue.Wait(fence, value) }.is_ok() {
            waited.fetch_max(value, Ordering::Relaxed);
        }
    }
}

/// The title mapped `[at, at + len)` anew (`inplace::title_memory_view`): the windows over it
/// get the tiles of the pages shown there now, instead of being let go and made again.
pub(crate) fn remapped(at: usize, len: usize) {
    if !on() {
        return;
    }
    let (from, to) = ((at as u64) & !(TILE - 1), (at + len) as u64);
    let Some(host) = crate::host::host() else { return };
    // Pages and what they are now (asked before our lock).
    let now: Vec<(u64, (usize, u64))> =
        (from..to).step_by(TILE as usize).map(|p| (p, crate::inplace::page_key(p as usize))).collect();
    let mut guard = RIG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(rig) = guard.as_mut() else { return };
    let hits: Vec<usize> = rig
        .by_start
        .range((from.saturating_sub(rig.longest), 0)..(to, 0))
        .map(|&(_, b)| b)
        .filter(|b| rig.windows.get(b).is_some_and(|w| w.start + w.keys.len() as u64 * TILE > from))
        .collect();
    let mut any = false;
    for b in hits {
        let Some(win) = rig.windows.remove(&b) else { continue };
        let mut win = win;
        let mut maps = Vec::new();
        for &(page, key) in &now {
            if page < win.start {
                continue;
            }
            let k = ((page - win.start) / TILE) as usize;
            if k >= win.keys.len() || win.keys[k] == key {
                continue;
            }
            let Some((tile, _)) = take_tile(rig, &host.device, key) else { continue };
            give_back(rig, &[win.keys[k]]);
            win.keys[k] = key;
            maps.push((k as u32, tile.0, tile.1));
        }
        if !maps.is_empty() {
            map(rig, &win.buffer, &maps);
            STATS[7].fetch_add(maps.len() as u64, Ordering::Relaxed);
            any = true;
        }
        rig.windows.insert(b, win);
    }
    if any {
        wait(rig);
    }
}

/// The sends of one submission's copies (`shadow::card_dirty`): ranges of mirrored windows whose
/// bytes another window of the same submission sends already (the same pages, the same tiles)
/// are left out. Off with `JAXE_MIRROR_DEDUPE=0` (counted all the same).
pub(crate) struct Dedupe {
    /// By page: the in-page byte ranges sent so far.
    seen: HashMap<(usize, u64), Vec<(u32, u32)>>,
    drop: bool,
}

impl Dedupe {
    pub(crate) fn new() -> Self {
        static ON: OnceLock<bool> = OnceLock::new();
        let drop = *ON.get_or_init(|| std::env::var_os("JAXE_MIRROR_DEDUPE").is_none_or(|v| v != "0"));
        Dedupe { seen: HashMap::new(), drop }
    }

    /// `ranges` (offsets in the window, sorted, joined) of the window whose buffer is `buffer`,
    /// less what was sent for its pages already; unchanged for a window not in the mirror.
    pub(crate) fn filter(&mut self, buffer: &ID3D12Resource, ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
        let keys = {
            let guard = RIG.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref().and_then(|r| r.windows.get(&(buffer.as_raw() as usize))) {
                Some(w) => w.keys.clone(),
                None => return ranges,
            }
        };
        let mut out = Vec::with_capacity(ranges.len());
        let (mut all, mut left) = (0u64, 0u64);
        for (from, to) in ranges {
            all += (to - from) as u64;
            // Piece by page.
            let mut at = from;
            while at < to {
                let page = at / TILE as usize;
                let end = to.min((page + 1) * TILE as usize);
                let (lo, hi) = ((at % TILE as usize) as u32, (end - page * TILE as usize) as u32);
                let fresh = match keys.get(page) {
                    Some(key) => {
                        let seen = self.seen.entry(*key).or_default();
                        let covered = seen.iter().any(|&(a, b)| a <= lo && hi <= b);
                        if !covered {
                            seen.push((lo, hi));
                        }
                        !covered
                    }
                    None => true,
                };
                if fresh || !self.drop {
                    match out.last_mut() {
                        Some((_, e)) if *e == at => *e = end,
                        _ => out.push((at, end)),
                    }
                } else {
                    left += (end - at) as u64;
                }
                at = end;
            }
        }
        STATS[8].fetch_add(all, Ordering::Relaxed);
        STATS[9].fetch_add(left, Ordering::Relaxed);
        out
    }
}

/// One fewer window maps each of `keys`' tiles; those none maps go back.
fn give_back(rig: &mut Rig, keys: &[(usize, u64)]) {
    for key in keys {
        if let Some(t) = rig.tiles.get_mut(key) {
            t.2 -= 1;
            if t.2 == 0 {
                rig.free.push((t.0, t.1));
                rig.tiles.remove(key);
            }
        }
    }
}

/// The window whose buffer is `buffer` went (nothing on the card uses it any more): its tiles
/// are one window fewer's.
pub(crate) fn release(buffer: &ID3D12Resource) {
    let mut guard = RIG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(rig) = guard.as_mut() else { return };
    if let Some(win) = rig.windows.remove(&(buffer.as_raw() as usize)) {
        rig.by_start.remove(&(win.start, buffer.as_raw() as usize));
        let keys = win.keys;
        give_back(rig, &keys);
        // Its tiles are mapped anew when it is taken again; at most 64 kept of a length.
        // SAFETY: a live buffer.
        let len = unsafe { buffer.GetDesc() }.Width;
        let spare = rig.spare.entry(len).or_default();
        if spare.len() < 64 {
            spare.push(buffer.clone());
        }
    }
}

fn in_use() -> u64 {
    RIG.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |r| r.tiles.len() as u64 * TILE)
}

/// The line for the memory heartbeat.
pub(crate) fn line() -> Option<String> {
    if !on() {
        return None;
    }
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    Some(format!(
        "memory mirror: {} windows made ({} MB), on {} MB of tiles ({} MB of them in use); {} MB of their pages were another window's already; {} ms making them, {} ms waiting for mappings (longest {:.1} ms); {} tiles mapped anew in place; sends {} MB, {} MB of them left out as another window's",
        s[0],
        s[1] >> 20,
        s[2] >> 20,
        in_use() >> 20,
        s[3] >> 20,
        s[4] / 1_000_000,
        s[5] / 1_000_000,
        s[6] as f64 / 1e6,
        s[7],
        s[8] >> 20,
        s[9] >> 20
    ))
}
