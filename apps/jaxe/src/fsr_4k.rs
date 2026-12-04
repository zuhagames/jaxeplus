//! Series X SDR 4K profiles for the title's PC FidelityFX dispatch.
use anyhow::{Context, Result, ensure};
use jaxe_loader::PreparedImage;

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SDR_MODE: u32 = 0x0615_c100;
const STOCK_SDR_MODE: [u8; 16] = [0, 15, 0, 0, 112, 8, 0, 0, 60, 0, 0, 0, 1, 0, 0, 0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FsrPreset {
    Quality,
    Balanced,
    Performance,
}

impl FsrPreset {
    pub(super) fn requested() -> Result<Option<Self>> {
        match std::env::var("JAXE_FSR_4K") {
            Err(std::env::VarError::NotPresent) => Ok(None),
            Ok(name) if name == "0" => Ok(None),
            Ok(name) => Self::from_name(&name.trim().to_ascii_lowercase())
                .map(Some)
                .with_context(|| {
                    format!("JAXE_FSR_4K={name}: expected quality, balanced, performance or 0")
                }),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        match name {
            "quality" => Some(Self::Quality),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            _ => None,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    // AMD SDK FFX_UPSCALE_QUALITY_MODE values and ratios.
    pub(super) fn mode(self) -> u8 {
        match self {
            Self::Quality => 1,
            Self::Balanced => 2,
            Self::Performance => 3,
        }
    }

    pub(super) fn render_scale(self) -> f32 {
        match self {
            Self::Quality => 2.0 / 3.0,
            Self::Balanced => 1.0 / 1.7,
            Self::Performance => 0.5,
        }
    }

    pub(super) fn render_size(self) -> [u32; 2] {
        self.render_size_for([3840, 2160])
    }

    /// The size the title renders for this preset with `output` as the frontend's scanout size: Series
    /// S keeps its 1080p there (performance: 960x540), Series X its 4K.
    pub(super) fn render_size_for(self, output: [u32; 2]) -> [u32; 2] {
        self.render_size_for_scale(output, self.render_scale())
    }

    /// The size rendered with `scale` of `output` (the preset's step unless
    /// the user asked for another share).
    pub(super) fn render_size_for_scale(self, output: [u32; 2], scale: f32) -> [u32; 2] {
        output.map(|size| (size as f32 * scale) as u32)
    }
}

/// The render scale asked for by the user: `JAXE_RENDER_SCALE` or
/// `JAXE_FFX_SCALE` (0.05 to 1.0), or else the launcher's own `RenderScale`
/// row (`jaxe.ini` beside `jaxe.exe`, `10%` to `100%`).
///
/// The launcher maps a 3D render scale onto the nearest FSR step for this
/// path (anything below 52 % became `performance`, a half), so a 10 % scene
/// still rendered 960x540. The title's own scale constant is patched here to
/// whatever was asked for, and the upscaler is told the smaller size, so
/// 10 % renders 192x108 and looks it.
fn asked_scale() -> Option<f32> {
    for name in ["JAXE_RENDER_SCALE", "JAXE_FFX_SCALE"] {
        let Ok(spec) = std::env::var(name) else {
            continue;
        };
        match spec.trim().parse::<f32>() {
            Ok(scale) if (0.05..=1.0).contains(&scale) => {
                tracing::info!(name, scale, "render scale: asked by the environment");
                return Some(scale);
            }
            _ => tracing::warn!(name, spec, "render scale: expected 0.05 to 1.0; ignored"),
        }
    }
    let ini = ini_path()?;
    let text = std::fs::read_to_string(&ini).ok()?;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "RenderScale" {
            continue;
        }
        let value = value.trim().trim_end_matches('%').replace(',', ".");
        let share = value.parse::<f32>().ok()?;
        let scale = share / 100.0;
        if (0.05..=1.0).contains(&scale) {
            tracing::info!(file = %ini.display(), percent = share, "render scale: asked by the launcher");
            return Some(scale);
        }
    }
    None
}

/// `jaxe.ini` beside the executable, else in the current folder.
fn ini_path() -> Option<std::path::PathBuf> {
    let beside = std::env::current_exe().ok()?;
    let beside = beside.parent()?.join("jaxe.ini");
    if beside.is_file() {
        return Some(beside);
    }
    let here = std::env::current_dir().ok()?.join("jaxe.ini");
    here.is_file().then_some(here)
}

/// The renderer selection (+0x7e9421): `mov eax, 6 ; cmovne eax, ecx` becomes `mov eax, 7` and nops.
pub(super) const PICKER_AT: usize = 0x007e_9421;
pub(super) const PICKER_FSR: [u8; 8] = [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90];

/// `picker`: also select FidelityFX in the image. Without it ([`PICKER_FSR`] is written into the
/// mapped image later, by the caller): the ultrawide mod checks the stock bytes there before it
/// patches the output size, and patches nothing if they differ.
pub(super) fn prepare_fsr_4k(
    image: &mut PreparedImage,
    preset: FsrPreset,
    picker: bool,
    output: [u32; 2],
    stretch: Option<&super::stretch::Stretch>,
) -> Result<()> {
    ensure!(
        image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "FSR at 4K is unavailable for this retail game build"
    );
    ensure!(
        *field::<16>(image, SDR_MODE)? == STOCK_SDR_MODE,
        "Unexpected Series X SDR mode"
    );
    ensure!(
        *field::<4>(image, 0x0615_d95c)? == (2.0f32 / 3.0).to_le_bytes(),
        "Unexpected Series X FSR scene scale"
    );
    ensure!(
        *field::<8>(image, 0x007e_9421)? == [0xb8, 6, 0, 0, 0, 0x0f, 0x45, 0xc1],
        "Unexpected Series X temporal renderer selection"
    );
    ensure!(
        *field::<14>(image, 0x028e_f69a)?
            == [
                0x0f, 0xb6, 0xc0, 0x41, 0x89, 0x86, 0x90, 0, 0, 0, 0x84, 0xc0, 0x75, 0x0a
            ],
        "Unexpected Series X FSR render size selection"
    );
    const NATIVE_LOAD: u32 = 0x028e_f6a8;
    const QUALITY_LOAD: u32 = 0x028e_f6b2;
    // The preset's step, unless the user asked for another share of the output.
    let asked = asked_scale();
    let scale = asked.unwrap_or_else(|| preset.render_scale());
    let rescaled = preset != FsrPreset::Quality || scale.to_bits() != preset.render_scale().to_bits();
    if rescaled {
        ensure!(
            *field::<10>(image, NATIVE_LOAD)?
                == [0xc5, 0xfa, 0x10, 0x05, 0x28, 0x78, 0x6d, 0x03, 0xeb, 0x08]
                && *field::<8>(image, QUALITY_LOAD)?
                    == [0xc5, 0xfa, 0x10, 0x05, 0xa2, 0xe2, 0x86, 0x03],
            "Unexpected Series X FSR scale instructions"
        );
    }
    // The original selector has already run its capability check. An
    // explicit FSR session uses renderer 7 every time it queries this.
    if picker || stretch.is_some() {
        *field::<8>(image, PICKER_AT as u32)? = PICKER_FSR;
    }
    if let Some(stretch) = stretch {
        // Record the SDK mode without the jump: the stretched site right
        // after it does the scale math (a different scale per axis).
        *field::<12>(image, 0x028e_f69a)? = [
            0xb8,
            preset.mode(),
            0,
            0,
            0,
            0x41,
            0x89,
            0x86,
            0x90,
            0,
            0,
            0,
        ];
        super::stretch::prepare(image, stretch, preset.mode(), true)?;
    } else {
        // Record the SDK mode and jump to the scaled-scene branch.
        *field::<14>(image, 0x028e_f69a)? = [
            0xb8,
            preset.mode(),
            0,
            0,
            0,
            0x41,
            0x89,
            0x86,
            0x90,
            0,
            0,
            0,
            0xeb,
            0x0a,
        ];
        if rescaled {
            // The jump makes the native-scale instruction unreachable. Reuse
            // its RIP operand bytes for a private literal, leaving the constants
            // used by other passes unchanged.
            let local_scale = NATIVE_LOAD + 4;
            *field::<4>(image, local_scale)? = scale.to_le_bytes();
            let displacement = local_scale as i32 - (QUALITY_LOAD as i32 + 8);
            *field::<4>(image, QUALITY_LOAD + 4)? = displacement.to_le_bytes();
        }
    }
    tracing::info!(
        renderer = 7,
        preset = preset.name(),
        quality = preset.mode(),
        scale,
        asked = ?asked,
        stretched = ?stretch.map(|s| s.scene),
        expected_render = ?stretch.map_or_else(
            || preset.render_size_for_scale(output, scale),
            |s| [s.scene.0, s.scene.1]
        ),
        output = ?output,
        "Selected the FSR frontend (stock scanout)"
    );
    Ok(())
}

fn field<const N: usize>(image: &mut PreparedImage, rva: u32) -> Result<&mut [u8; N]> {
    let offset = image
        .info
        .rva_to_file_offset(rva)
        .context("Display profile field missing")? as usize;
    image
        .bytes
        .get_mut(offset..offset + N)
        .context("Incomplete display profile field")?
        .try_into()
        .context("Invalid display profile field length")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fsr_presets_leave_the_stock_scanout_and_settings_viewport() {
        let Some(path) = std::env::var_os("JAXE_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for (preset, size) in [
            (FsrPreset::Quality, [2560, 1440]),
            (FsrPreset::Balanced, [2258, 1270]),
            (FsrPreset::Performance, [1920, 1080]),
        ] {
            let mut image = jaxe_loader::prepare(&bytes).unwrap();
            let scanout = *field::<5>(&mut image, 0x0247_ad4a).unwrap();
            let settings = *field::<8>(&mut image, 0x0580_48d4).unwrap();
            prepare_fsr_4k(&mut image, preset, true, [3840, 2160], None).unwrap();
            assert_eq!(*field::<16>(&mut image, SDR_MODE).unwrap(), STOCK_SDR_MODE);
            assert_eq!(*field::<5>(&mut image, 0x0247_ad4a).unwrap(), scanout);
            assert_eq!(*field::<8>(&mut image, 0x0580_48d4).unwrap(), settings);
            assert_eq!(
                *field::<4>(&mut image, 0x007e_9422).unwrap(),
                7u32.to_le_bytes()
            );
            assert_eq!(
                *field::<4>(&mut image, 0x028e_f69b).unwrap(),
                u32::from(preset.mode()).to_le_bytes()
            );
            assert_eq!(preset.render_size(), size);
            let disp = i32::from_le_bytes(*field::<4>(&mut image, 0x028e_f6b6).unwrap());
            let reference = 0x028e_f6ba_u32.wrapping_add_signed(disp);
            let scale = f32::from_le_bytes(*field::<4>(&mut image, reference).unwrap());
            assert_eq!([3840.0, 2160.0].map(|w| (w * scale) as u32), size);
        }
    }
}
