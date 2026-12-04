//! `JAXE_LOD_SCALE=<scale>` (off by default): holds the title's base LOD
//! scale at `<scale>` (1.0 is the title's own). Lower draws less detail in the
//! distance, for frame rate. The title resets the value at boot, on a settings
//! change and on scene loads, so it is checked once a second and set again
//! when it differs. The word is the LOD scale manager's base float
//! (VA 0x14a15e200 of <title>.exe v1.0.2.1).

use std::time::Duration;

/// Offset of the base LOD scale (f32) in the title's image.
const BASE_LOD: usize = 0xa15_e200;

/// The scale `text` asks for, if it is a usable one.
fn scale(text: &str) -> Option<f32> {
    text.trim().parse::<f32>().ok().filter(|s| s.is_finite() && *s > 0.0 && *s <= 4.0)
}

fn read(at: usize) -> Option<f32> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut value = [0u8; 4];
    // SAFETY: the kernel copies at most four bytes into `value`, and fails
    // where there is nothing to read.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), at as *const _, value.as_mut_ptr().cast(), 4, std::ptr::null_mut())
    };
    (ok != 0).then(|| f32::from_le_bytes(value))
}

fn write(at: usize, value: f32) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let bytes = value.to_le_bytes();
    // SAFETY: four bytes into the title's own data; the kernel fails where the
    // page cannot be written instead of faulting.
    unsafe { WriteProcessMemory(GetCurrentProcess(), at as *const _, bytes.as_ptr().cast(), 4, std::ptr::null_mut()) != 0 }
}

/// Starts holding the LOD scale of the image at `base`, if asked for.
pub(crate) fn start(base: usize) {
    let Some(want) = std::env::var("JAXE_LOD_SCALE").ok().as_deref().and_then(scale) else {
        return;
    };
    if base == 0 {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let at = base + BASE_LOD;
        let _ = std::thread::Builder::new().name("jaxe-lod-scale".into()).spawn(move || loop {
            std::thread::sleep(Duration::from_secs(1));
            // 0 (or garbage) until the title has set its own scale: leave it.
            if let Some(now) = read(at).filter(|v| v.is_finite() && *v > 0.0 && *v <= 8.0) {
                if (now - want).abs() > 1e-4 && write(at, want) {
                    tracing::info!("LOD scale set to {want} (the title had {now})");
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_are_read() {
        assert_eq!(scale("0.5"), Some(0.5));
        assert_eq!(scale(" 0.3 "), Some(0.3));
        assert_eq!(scale("0"), None);
        assert_eq!(scale("-1"), None);
        assert_eq!(scale("x"), None);
    }

    #[test]
    fn words_are_read_and_written() {
        let mut word = 1.0f32;
        let at = &mut word as *mut f32 as usize;
        assert_eq!(read(at), Some(1.0));
        assert!(write(at, 0.5));
        assert_eq!(read(at), Some(0.5));
    }
}
