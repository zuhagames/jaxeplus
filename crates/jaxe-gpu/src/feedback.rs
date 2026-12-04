//! Texture read feedback (`JAXE_TEXTURE_FEEDBACK=1`, off by default).
//!
//! Textures shaders pick from the view heap by index are held by their slot
//! for as long as the slot shows them: nothing on the CPU says whether a frame
//! still reads them, so the copies of every texture the world ever showed
//! stayed on the card (4.7 GB on the beach save, 4.3 GB of it not brought up
//! to date for a minute). With this, every such pick also stores 1 into the
//! slot's dword of a buffer on the card (`jaxe_shader::emit::feedback_slot`
//! is its view). Once a second the buffer is copied out and cleared; the slots
//! read are noted. While the card is over [`line`] of its budget, slots of
//! textures nothing read for [`idle_s`] are parked: made null, their texture
//! let go by the usual sweep, and queued not to be made again until a read is
//! seen. A parked slot read again is due at once: its texture is uploaded
//! again by the queue (a second or so with nothing there, as streaming in).
//!
//! The shaders' store is a plain one of the same value from every lane.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

/// Whether it is on. Read before the first shader is translated
/// ([`crate::descriptor::host::probe_view_limit`] tells the translator).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("JAXE_TEXTURE_FEEDBACK").is_some_and(|v| v == "1"))
}

/// Percent of the card's budget over which idle slots are parked
/// (`JAXE_TEXTURE_FEEDBACK_PERCENT`, 60), and the texture keep line then.
pub(crate) fn line() -> u64 {
    static P: crate::live::Cached = crate::live::Cached::new();
    P.get(|| {
        crate::residency::env_override_u64("JAXE_TEXTURE_FEEDBACK_PERCENT").unwrap_or(60).clamp(30, 95)
    })
}

/// Seconds a slot nothing read is kept (`JAXE_TEXTURE_FEEDBACK_IDLE_S`, 30).
fn idle_s() -> u32 {
    static S: crate::live::Cached = crate::live::Cached::new();
    S.get(|| crate::residency::env_override_u64("JAXE_TEXTURE_FEEDBACK_IDLE_S").unwrap_or(30).clamp(5, 3600)) as u32
}

struct Rig {
    buffer: ID3D12Resource,
    zeros: ID3D12Resource,
    back: [(ID3D12Resource, usize); 2],
    lists: [(ID3D12CommandAllocator, ID3D12GraphicsCommandList); 2],
    fence: ID3D12Fence,
    slots: u32,
}

// SAFETY: free-threaded D3D12 objects; the mappings are only read under `STATE`.
unsafe impl Send for Rig {}
// SAFETY: as above.
unsafe impl Sync for Rig {}

struct State {
    /// Fence value each read-back buffer waits for (0: free).
    sent: [u64; 2],
    value: u64,
    /// By slot: second (since the start, plus one) a read was last seen, or
    /// the slot first looked at by the parking (0: neither).
    read: Vec<u32>,
    /// Slots parked and not seen read since.
    parked: Vec<u64>,
}

static RIG: OnceLock<Option<Rig>> = OnceLock::new();
static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Since the start: slots parked, slots woken by a read, reads seen; last
/// scan's slots read.
pub(crate) static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn now_s() -> u32 {
    (crate::host::coarse_ms() / 1000) as u32 + 1
}

/// The buffer for view heaps of `slots` slots (the null slot's index plus one).
fn rig(slots: u32) -> Option<&'static Rig> {
    RIG.get_or_init(|| match make(slots) {
        Ok(rig) => {
            tracing::info!(slots, mb = (u64::from(slots) * 4) >> 20, "texture read feedback: on");
            Some(rig)
        }
        Err(e) => {
            tracing::warn!(error = %e, "texture read feedback: no buffer, off");
            None
        }
    })
    .as_ref()
}

fn buffer(host: &crate::host::Host, kind: D3D12_HEAP_TYPE, bytes: u64, uav: bool) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    };
    let state = if kind == D3D12_HEAP_TYPE_READBACK { D3D12_RESOURCE_STATE_COPY_DEST } else { D3D12_RESOURCE_STATE_COMMON };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation.
    unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

fn make(slots: u32) -> windows::core::Result<Rig> {
    let host = crate::host::host().ok_or_else(windows::core::Error::empty)?;
    let bytes = u64::from(slots) * 4;
    let main = buffer(host, D3D12_HEAP_TYPE_DEFAULT, bytes, true)?;
    let zeros = buffer(host, D3D12_HEAP_TYPE_DEFAULT, bytes, false)?;
    crate::host::name(&main, || "texture read feedback".into());
    let mut back = Vec::new();
    let mut lists = Vec::new();
    for _ in 0..2 {
        let b = buffer(host, D3D12_HEAP_TYPE_READBACK, bytes, false)?;
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer, mapped for good.
        unsafe { b.Map(0, None, Some(&mut data))? };
        back.push((b, data as usize));
        // SAFETY: plain creation.
        let allocator: ID3D12CommandAllocator = unsafe { host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)? };
        // SAFETY: as above.
        let list: ID3D12GraphicsCommandList =
            unsafe { host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)? };
        // SAFETY: a fresh list.
        unsafe { list.Close()? };
        lists.push((allocator, list));
    }
    // SAFETY: plain creation.
    let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    let [b0, b1] = <[_; 2]>::try_from(back).map_err(|_| windows::core::Error::empty())?;
    let [l0, l1] = <[_; 2]>::try_from(lists).map_err(|_| windows::core::Error::empty())?;
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(State { sent: [0; 2], value: 0, read: vec![0; slots as usize], parked: vec![0; (slots as usize).div_ceil(64)] });
    Ok(Rig { buffer: main, zeros, back: [b0, b1], lists: [l0, l1], fence, slots })
}

/// A view heap's slot `slot` (the feedback slot) is made the buffer's raw
/// view; `slots` is the heap's null slot plus one.
pub(crate) fn put_view(device: &ID3D12Device, at: D3D12_CPU_DESCRIPTOR_HANDLE, slots: u32) {
    let Some(rig) = rig(slots) else { return };
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                FirstElement: 0,
                NumElements: rig.slots,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            },
        },
    };
    // SAFETY: a live buffer and a slot of a live heap.
    unsafe { device.CreateUnorderedAccessView(&rig.buffer, None, Some(&desc), at) };
}

/// Once a second (the host's sweep): takes in what the card wrote since the
/// last copy, sends the next copy-and-clear, then parks or wakes slots.
pub(crate) fn tick() {
    if !on() {
        return;
    }
    let (Some(Some(rig)), Some(host)) = (RIG.get(), crate::host::host()) else { return };
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_mut() else { return };
    let now = now_s();
    let frame = crate::frame::current();
    // SAFETY: a live fence.
    let done = unsafe { rig.fence.GetCompletedValue() };
    let mut woken = Vec::new();
    for i in 0..2 {
        if state.sent[i] == 0 || done < state.sent[i] {
            continue;
        }
        state.sent[i] = 0;
        // SAFETY: the copy into it ran (its fence passed); `slots` dwords.
        let words = unsafe { std::slice::from_raw_parts(rig.back[i].1 as *const u32, rig.slots as usize) };
        let mut seen = 0u64;
        for (slot, &w) in words.iter().enumerate() {
            if w == 0 {
                continue;
            }
            seen += 1;
            state.read[slot] = now;
            let bit = 1u64 << (slot % 64);
            if state.parked[slot / 64] & bit != 0 {
                state.parked[slot / 64] &= !bit;
                woken.push(slot as u32);
            }
        }
        STATS[2].fetch_add(seen, Ordering::Relaxed);
        STATS[3].store(seen, Ordering::Relaxed);
    }
    if let Some(i) = (0..2).find(|&i| state.sent[i] == 0) {
        let (allocator, list) = &rig.lists[i];
        let bytes = u64::from(rig.slots) * 4;
        // SAFETY: the list's last run is done (its read-back was free); live
        // buffers. The feedback buffer decays to common after each submission.
        let sent = unsafe {
            (|| -> windows::core::Result<u64> {
                allocator.Reset()?;
                list.Reset(allocator, None)?;
                list.CopyBufferRegion(&rig.back[i].0, 0, &rig.buffer, 0, bytes);
                list.ResourceBarrier(&[crate::host::transition(
                    &rig.buffer,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
                list.CopyBufferRegion(&rig.buffer, 0, &rig.zeros, 0, bytes);
                list.Close()?;
                let order = crate::host::queue_order();
                host.queue().ExecuteCommandLists(&[Some(list.cast()?)]);
                state.value += 1;
                host.queue().Signal(&rig.fence, state.value)?;
                drop(order);
                Ok(state.value)
            })()
        };
        match sent {
            Ok(v) => state.sent[i] = v,
            Err(e) => tracing::warn!(error = %e, "texture read feedback: copy not sent"),
        }
    }
    // Over the line: idle slots of textures parked; woken ones due now.
    let over = host.video_memory().is_some_and(|[budget, used, ..]| budget > 0 && used * 100 > budget * line());
    let idle = idle_s();
    let read = &mut state.read;
    let parked_bits = &mut state.parked;
    let (mut parked, mut wake) = (0u64, 0u64);
    crate::descriptor::each_host_view_heap(|heap| {
        for &slot in &woken {
            heap.feedback_wake(slot, frame);
            wake += 1;
        }
        if over {
            for slot in heap.feedback_park(read, now, idle, frame, 4096) {
                parked_bits[slot as usize / 64] |= 1 << (slot % 64);
                parked += 1;
            }
        }
    });
    STATS[0].fetch_add(parked, Ordering::Relaxed);
    STATS[1].fetch_add(wake, Ordering::Relaxed);
    static LAST: AtomicU64 = AtomicU64::new(0);
    if u64::from(now) >= LAST.load(Ordering::Relaxed) + 10 {
        LAST.store(u64::from(now), Ordering::Relaxed);
        let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
        tracing::info!(
            "texture read feedback: {} slots read in the last copy; since the start {} parked (card over {} %), {} woken by a read",
            s[3],
            s[0],
            line(),
            s[1]
        );
    }
}
