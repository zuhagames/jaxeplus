//! `JAXE_STRETCH`: a scene drawn at another shape than the picture, stretched
//! onto the whole output (the "stretched resolution" shooters use), through
//! the title's FidelityFX path.
//!
//! The title's FidelityFX render size (`0x28ef680`) multiplies the output's
//! width and height by one scale. Here that one multiply becomes two: the
//! width by `sx`, the height by `sy`, read from the function's own int3
//! padding, so a 4:3 scene (1440x1080) on a 16:9 output (1920x1080) is scaled
//! up unevenly and fills the screen with no black bars. The renderer picker
//! is made to return 7 (FidelityFX) so that path is the one that runs, and
//! the scene is smaller than the output, so it is also cheaper than the
//! same-shaped render would be.
//!
//! `JAXE_STRETCH` spells the scene's shape:
//!
//! - `1`, `on`, `auto`: 4:3, the classic stretched shape (1440x1080 at
//!   1080p, 2880x2160 at 4K);
//! - an aspect, `4:3`, `16:10`, `21:9`: that many lines at the output's
//!   height (a shape wider than the output is made no wider than it);
//! - a size, `1440x1080`: exactly that many pixels rendered (fractions of
//!   the output's width and height).
//!
//! The output stays the console's own (Series S 1920x1080, Series X
//! 3840x2160), so the game still presents a full-size picture; only the
//! scene inside it is another shape. Every patched place is checked against
//! the stock bytes first: another build is refused, not patched.

use anyhow::{Context, Result, ensure};
use jaxe_loader::PreparedImage;

/// The smallest share of the output a stretched scene may take.
const LEAST: f32 = 0.05;

/// The title's FidelityFX render-size method, its first 0x1A bytes: the
/// prologue up to the store of the quality mode (never touched here).
const FUNCTION: u32 = 0x028e_f680;
const PROLOGUE_LEN: usize = 0x1a;
const STOCK_PROLOGUE: [u8; PROLOGUE_LEN] = [
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x44, 0x89, 0xcb, 0x4c, 0x89, 0xc6, 0x48,
    0x89, 0xd7, 0x49, 0x89, 0xce, 0xe8, 0xa6, 0x5a, 0x78, 0xfd,
];
/// The quality-mode store and the stock branch after it: `movzx eax, al;
/// mov [r14+90h], eax; test al, al; jne`.
const MODE_AT: u32 = 0x028e_f69a;
const STOCK_MODE: [u8; 12] = [0x0f, 0xb6, 0xc0, 0x41, 0x89, 0x86, 0x90, 0, 0, 0, 0x84, 0xc0];
/// `mov eax, mode; mov [r14+90h], eax` (no jump: the site below follows).
fn mode_code(mode: u8) -> [u8; 12] {
    [0xb8, mode, 0, 0, 0, 0x41, 0x89, 0x86, 0x90, 0, 0, 0]
}
/// From the branch (`jne`/its fall-through) to the end of the two scale
/// loads: `jne +0a`, `vmovss xmm0,[1.0]`, `jmp +8`, `vmovss xmm0,[2/3]`.
const SITE_AT: u32 = 0x028e_f6a6;
const SITE_LEN: usize = 20;
const STOCK_SITE: [u8; SITE_LEN] = [
    0x75, 0x0a, 0xc5, 0xfa, 0x10, 0x05, 0x28, 0x78, 0x6d, 0x03, 0xeb, 0x08, 0xc5, 0xfa, 0x10, 0x05,
    0xa2, 0xe2, 0x86, 0x03,
];
/// The scale floats, in the function's int3 padding after its `ret`.
const SX_AT: u32 = 0x028e_f6e2;
const SY_AT: u32 = 0x028e_f6e6;
const PAD_AT: u32 = SX_AT;
const PAD_LEN: usize = 14;
/// The 60-byte `int3` gap between two functions, our code's home (the
/// settings cave at `0x55fff284`, which the 1440p output uses, stays free).
const CAVE_AT: u32 = 0x055e_824c;
const CAVE_LEN: usize = 52;

/// The upscaler picker (`resolution::PICKER`), made to return 7.
const PICKER_AT: u32 = 0x007e_93f0;
const PICKER_LEN: usize = 62;
const STOCK_PICKER: [u8; PICKER_LEN] = [
    0x48, 0x83, 0xec, 0x28, 0x80, 0x3d, 0x6d, 0xf0, 0x3a, 0x07, 0x00, 0x75, 0x09, 0x83, 0x3d, 0x68,
    0xf0, 0x3a, 0x07, 0x00, 0x74, 0x28, 0xe8, 0x35, 0xbd, 0x88, 0xff, 0x8a, 0x0d, 0x5b, 0xf0, 0x3a,
    0x07, 0x80, 0xe1, 0x40, 0x80, 0xf9, 0x01, 0xb9, 0x07, 0x00, 0x00, 0x00, 0x83, 0xd9, 0x00, 0x84,
    0xc0, 0xb8, 0x06, 0x00, 0x00, 0x00, 0x0f, 0x45, 0xc1, 0x48, 0x83, 0xc4, 0x28, 0xc3,
];

/// What `JAXE_STRETCH` asks for, before the output size is known.
#[derive(Clone, Copy)]
pub(super) struct Asked {
    shape: Shape,
}

#[derive(Clone, Copy)]
enum Shape {
    /// Width as this many times the height.
    Aspect(f32),
    /// Exactly this many pixels.
    Size(u32, u32),
}

/// A scene size worked out for the output, and its two scales.
#[derive(Clone, Copy)]
pub(super) struct Stretch {
    pub(super) sx: f32,
    pub(super) sy: f32,
    pub(super) scene: (u32, u32),
}

/// `JAXE_STRETCH`: `None` if unset or off; an error if unreadable.
pub(super) fn requested() -> Result<Option<Asked>> {
    let Ok(spec) = std::env::var("JAXE_STRETCH") else {
        return Ok(None);
    };
    parse(&spec).with_context(|| {
        format!("JAXE_STRETCH={spec}: expected 1, an aspect (4:3, 16:10, 21:9) or a size (1440x1080)")
    })
}

fn parse(spec: &str) -> Result<Option<Asked>> {
    let spec = spec.trim().to_ascii_lowercase();
    match spec.as_str() {
        "" | "0" | "off" | "no" | "false" => return Ok(None),
        "1" | "on" | "yes" | "true" | "auto" => {
            return Ok(Some(Asked {
                shape: Shape::Aspect(4.0 / 3.0),
            }));
        }
        _ => {}
    }
    if let Some((w, h)) = spec.split_once(['x', '×']) {
        let size = (w.trim().parse::<u32>()?, h.trim().parse::<u32>()?);
        ensure!(
            (64..=7680).contains(&size.0) && (64..=4320).contains(&size.1),
            "a size of 64..7680 by 64..4320"
        );
        return Ok(Some(Asked {
            shape: Shape::Size(size.0, size.1),
        }));
    }
    if let Some((a, b)) = spec.split_once([':', '/']) {
        let (a, b) = (a.trim().parse::<f32>()?, b.trim().parse::<f32>()?);
        ensure!(a > 0.0 && b > 0.0, "an aspect of two positive numbers");
        let aspect = a / b;
        ensure!((0.4..=4.0).contains(&aspect), "an aspect between 4:10 and 4:1");
        return Ok(Some(Asked {
            shape: Shape::Aspect(aspect),
        }));
    }
    anyhow::bail!("not 1, an aspect or a size")
}

impl Asked {
    /// The scene size and scales for an `output` of this many pixels.
    pub(super) fn for_output(&self, output: [u32; 2]) -> Result<Stretch> {
        let (ow, oh) = (output[0] as f32, output[1] as f32);
        ensure!(ow >= 64.0 && oh >= 64.0, "an output to stretch onto");
        let (want_w, want_h) = match self.shape {
            Shape::Aspect(aspect) => ((oh * aspect).round(), oh),
            Shape::Size(w, h) => (w as f32, h as f32),
        };
        // Never wider or taller than the output: a wider shape would render
        // more pixels than the picture has, and stretch nothing.
        let sx = (want_w / ow).clamp(LEAST, 1.0);
        let sy = (want_h / oh).clamp(LEAST, 1.0);
        let scene = (
            ((ow * sx).round() as u32).max(2) & !1,
            ((oh * sy).round() as u32).max(2) & !1,
        );
        Ok(Stretch { sx, sy, scene })
    }
}

/// Patches `image` so the FidelityFX render size is `scene` and the upscale
/// onto the output stretches it. `mode` is the quality mode the title notes
/// (1 quality, 2 balanced, 3 performance); with `after_fsr` the caller has
/// already written the mode store (the FSR preset's), otherwise it is
/// written here.
pub(super) fn prepare(
    image: &mut PreparedImage,
    stretch: &Stretch,
    mode: u8,
    after_fsr: bool,
) -> Result<()> {
    ensure!(
        *field::<PROLOGUE_LEN>(image, FUNCTION)? == STOCK_PROLOGUE,
        "stretched resolution is only known for the supported retail build"
    );
    let picker = *field::<PICKER_LEN>(image, PICKER_AT)?;
    // Its first 0x31 bytes are stock always; the renderer selection in them
    // is the FSR preset's `mov eax, 7; nops` once that ran (or stock).
    const PICKER_HEAD: usize = 0x31;
    ensure!(
        picker[..PICKER_HEAD] == STOCK_PICKER[..PICKER_HEAD]
            && (picker[PICKER_HEAD..PICKER_HEAD + 8] == STOCK_PICKER[PICKER_HEAD..PICKER_HEAD + 8]
                || picker[PICKER_HEAD..PICKER_HEAD + 8] == [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90]),
        "unexpected upscaler picker"
    );
    ensure!(
        field::<PAD_LEN>(image, PAD_AT)?.iter().all(|b| *b == 0xcc),
        "the FidelityFX render size's padding is not free"
    );
    ensure!(
        field::<CAVE_LEN>(image, CAVE_AT)?.iter().all(|b| *b == 0xcc),
        "the code cave is not free padding"
    );
    let stock_mode = *field::<12>(image, MODE_AT)?;
    if stock_mode == STOCK_MODE {
        ensure!(!after_fsr, "the FSR preset's quality mode was not written");
        *field::<12>(image, MODE_AT)? = mode_code(mode);
    } else {
        // The FSR preset's `mov eax, mode; mov [r14+90h], eax` (no jump).
        ensure!(
            stock_mode[0] == 0xb8 && stock_mode[5..] == mode_code(mode)[5..],
            "unexpected FidelityFX quality mode store"
        );
    }
    let site = *field::<SITE_LEN>(image, SITE_AT)?;
    if after_fsr {
        // The FSR preset checked these bytes itself before it recorded the
        // quality mode over the 12 bytes before them, leaving the stock
        // `jne` (0x75) here, or its own `jmp` (0xeb), or our site (0xc5).
        ensure!(
            site[0] == 0x75 || site[0] == 0xeb || site[0] == 0xc5,
            "unexpected FSR render scale site"
        );
    } else {
        ensure!(site == STOCK_SITE, "unexpected FidelityFX render scale loads");
    }
    *field::<PICKER_LEN>(image, PICKER_AT)? = picker_code();
    // The scales live in the function's padding; the code in the cave.
    image_write(image, SX_AT, &stretch.sx.to_le_bytes())?;
    image_write(image, SY_AT, &stretch.sy.to_le_bytes())?;
    image_write(image, CAVE_AT, &cave_code()?)?;
    image_write(image, SITE_AT, &site_code()?)?;
    tracing::info!(
        scene = ?stretch.scene,
        sx = stretch.sx,
        sy = stretch.sy,
        "stretched resolution: the scene is scaled unevenly onto the whole picture"
    );
    Ok(())
}

/// `mov eax, 7 ; ret`.
fn picker_code() -> [u8; PICKER_LEN] {
    let mut c = [0x90; PICKER_LEN];
    c[..6].copy_from_slice(&[0xb8, 7, 0, 0, 0, 0xc3]);
    c
}

/// From the site, into the cave: `vmovss xmm3,[sy]; jmp cave` and NOPs.
fn site_code() -> Result<[u8; SITE_LEN]> {
    let mut c = [0x90; SITE_LEN];
    let load = [0xc5, 0xfa, 0x10, 0x1d];
    c[..4].copy_from_slice(&load);
    let next = i64::from(SITE_AT) + 8;
    c[4..8].copy_from_slice(&i32::try_from(i64::from(SY_AT) - next)?.to_le_bytes());
    let next = i64::from(SITE_AT) + 13;
    c[8] = 0xe9;
    c[9..13].copy_from_slice(&i32::try_from(i64::from(CAVE_AT) - next)?.to_le_bytes());
    Ok(c)
}

/// The scale math, then the function's own epilogue.
fn cave_code() -> Result<Vec<u8>> {
    let mut c = Vec::with_capacity(CAVE_LEN);
    // vcvtsi2ss xmm2, xmm1, dword [rsp+70h] (the height)
    c.extend_from_slice(&[0xc5, 0xf2, 0x2a, 0x54, 0x24, 0x70]);
    // vcvtsi2ss xmm1, xmm1, ebx (the width)
    c.extend_from_slice(&[0xc5, 0xf2, 0x2a, 0xcb]);
    // vmovss xmm0, [rip+sx]
    c.extend_from_slice(&[0xc5, 0xfa, 0x10, 0x05]);
    let next = i64::from(CAVE_AT) + c.len() as i64 + 4;
    c.extend_from_slice(&i32::try_from(i64::from(SX_AT) - next)?.to_le_bytes());
    c.extend_from_slice(&[0xc5, 0xfa, 0x59, 0xc9]); // vmulss xmm1, xmm0, xmm1
    c.extend_from_slice(&[0xc5, 0xfa, 0x2c, 0xc1]); // vcvttss2si eax, xmm1
    c.extend_from_slice(&[0x89, 0x07]); // mov [rdi], eax
    c.extend_from_slice(&[0xc5, 0xe2, 0x59, 0xda]); // vmulss xmm3, xmm3, xmm2
    c.extend_from_slice(&[0xc5, 0xfa, 0x2c, 0xc3]); // vcvttss2si eax, xmm3
    c.extend_from_slice(&[0x89, 0x06]); // mov [rsi], eax
    c.extend_from_slice(&[0x48, 0x83, 0xc4, 0x28]); // add rsp, 28h
    c.extend_from_slice(&[0x5b, 0x5f, 0x5e, 0x41, 0x5e]); // pop rbx, rdi, rsi, r14
    c.push(0xc3); // ret
    ensure!(c.len() <= CAVE_LEN, "the code cave is too small");
    Ok(c)
}

fn field<const N: usize>(image: &mut PreparedImage, rva: u32) -> Result<&mut [u8; N]> {
    let offset = image.info.rva_to_file_offset(rva).context("stretch field missing")? as usize;
    image
        .bytes
        .get_mut(offset..offset + N)
        .context("incomplete stretch field")?
        .try_into()
        .context("invalid stretch field length")
}

fn image_write(image: &mut PreparedImage, rva: u32, code: &[u8]) -> Result<()> {
    let offset = image.info.rva_to_file_offset(rva).context("stretch place missing")? as usize;
    let there = image
        .bytes
        .get_mut(offset..offset + code.len())
        .context("incomplete stretch place")?;
    there.copy_from_slice(code);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_and_their_scenes() {
        let four_three = parse("1").unwrap().unwrap().for_output([1920, 1080]).unwrap();
        assert_eq!(four_three.scene, (1440, 1080));
        assert_eq!((four_three.sx, four_three.sy), (0.75, 1.0));
        let tall = parse("16:10").unwrap().unwrap().for_output([1920, 1080]).unwrap();
        assert_eq!(tall.scene, (1728, 1080));
        let size = parse("1280x960").unwrap().unwrap().for_output([1920, 1080]).unwrap();
        assert_eq!(size.scene, (1280, 960));
        assert_eq!((size.sx, size.sy), (1280.0 / 1920.0, 960.0 / 1080.0));
        // Wider than the output: no wider than the picture.
        let wide = parse("21:9").unwrap().unwrap().for_output([1920, 1080]).unwrap();
        assert_eq!(wide.scene, (1920, 1080));
        assert!(parse("0").unwrap().is_none());
        assert!(parse("").unwrap().is_none());
        assert!(parse("nonsense").is_err());
        assert!(parse("4:3x").is_err());
    }

    #[test]
    fn the_codes_load_the_cave_and_the_scales() {
        let site = site_code().unwrap();
        assert_eq!(site[0..4], [0xc5, 0xfa, 0x10, 0x1d]);
        let disp = i32::from_le_bytes(site[4..8].try_into().unwrap());
        assert_eq!(0x28e_f6a6 + 8 + disp, 0x28e_f6e6);
        assert_eq!(site[8], 0xe9);
        let jmp = i32::from_le_bytes(site[9..13].try_into().unwrap());
        assert_eq!(0x28e_f6a6 + 13 + jmp, CAVE_AT as i32);
        let cave = cave_code().unwrap();
        assert!(cave.len() <= CAVE_LEN);
        assert_eq!(*cave.last().unwrap(), 0xc3);
        // The sx load's displacement points at the padding.
        let at = 10;
        let disp = i32::from_le_bytes(cave[at + 4..at + 8].try_into().unwrap());
        assert_eq!(CAVE_AT as i32 + at as i32 + 8 + disp, 0x28e_f6e2);
        assert_eq!(mode_code(3)[0..5], [0xb8, 3, 0, 0, 0]);
    }
}
