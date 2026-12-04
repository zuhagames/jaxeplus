use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

#[cfg(windows)]
#[path = "fsr_4k.rs"]
mod fsr_4k;
#[path = "native_1440p.rs"]
mod native_1440p;
#[cfg(any(windows, test))]
#[path = "stretch.rs"]
mod stretch;

#[cfg(any(windows, test))]
const SKIP_CPU_CHECK_ENV: &str = "JAXE_SKIP_CPU_CHECK";

#[cfg(any(windows, test))]
fn skip_cpu_check(value: Option<&str>) -> bool {
    value == Some("1")
}

#[cfg(any(windows, test))]
fn check_cpu_features_with(has_avx2: bool, skip_env: Option<&str>) -> Result<()> {
    if has_avx2 || skip_cpu_check(skip_env) {
        return Ok(());
    }
    anyhow::bail!(
        "this CPU does not support AVX2, which Xbox Series titles require; \
         set {SKIP_CPU_CHECK_ENV}=1 to bypass this check (for example under CPU emulation such as Intel SDE)"
    );
}

/// Pre-flight check before executing title code: Xbox Series binaries are
/// compiled for Zen 2 and require AVX2.
#[cfg(windows)]
fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    let skip = std::env::var(SKIP_CPU_CHECK_ENV).ok();
    check_cpu_features_with(has_avx2, skip.as_deref())
}

#[cfg(windows)]
mod skip_intro {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use jaxe_loader::{ImportResolver, Provenance, Resolution};
    use jaxe_pe::ImportSymbol;

    const BINK_DLL: &str = "Bink2Scarlett.dll";
    // Standard Bink 2 header layout (verified against Bink2Scarlett.dll):
    // +0x00 Width (u32), +0x04 Height (u32), +0x08 Frames (u32), +0x0C FrameNum (u32).
    const OFF_FRAMES: usize = 0x08;
    const OFF_FRAME_NUM: usize = 0x0C;

    static REAL_WAIT: AtomicUsize = AtomicUsize::new(0);
    static REAL_NEXT_FRAME: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn enabled() -> bool {
        std::env::var_os("JAXE_SKIP_INTRO").is_some_and(|v| v == "1")
    }

    unsafe extern "system" fn bink_wait_hook(bink: *mut u8) -> i32 {
        if !jaxe_hle::world_entered() {
            return 0;
        }
        let f = REAL_WAIT.load(Ordering::Acquire);
        if f == 0 {
            return 0;
        }
        // SAFETY: resolved export pointer for `Bink2Scarlett.dll!BinkWait`.
        let real: unsafe extern "system" fn(*mut u8) -> i32 = unsafe { std::mem::transmute(f) };
        unsafe { real(bink) }
    }

    unsafe extern "system" fn bink_next_frame_hook(bink: *mut u8) {
        let f = REAL_NEXT_FRAME.load(Ordering::Acquire);
        if f != 0 {
            // SAFETY: resolved export pointer for `Bink2Scarlett.dll!BinkNextFrame`.
            let real: unsafe extern "system" fn(*mut u8) = unsafe { std::mem::transmute(f) };
            unsafe { real(bink) };
        }
        if jaxe_hle::world_entered() || bink.is_null() {
            return;
        }
        // SAFETY: live Bink handle whose `Frames` (+0x08) and `FrameNum` (+0x0C) are u32 fields.
        unsafe {
            let frames = bink.add(OFF_FRAMES).cast::<u32>().read();
            let frame_num_ptr = bink.add(OFF_FRAME_NUM).cast::<u32>();
            let frame_num = frame_num_ptr.read();
            if (2..=100_000).contains(&frames) && frame_num < frames {
                frame_num_ptr.write(frames);
                tracing::info!(
                    frames,
                    from = frame_num,
                    "skip-intro: fast-forwarded startup Bink video (JAXE_SKIP_INTRO=1)"
                );
            }
        }
    }

    pub(super) struct SkipIntroResolver<'a> {
        pub(super) inner: &'a dyn ImportResolver,
        pub(super) active: bool,
    }

    impl ImportResolver for SkipIntroResolver<'_> {
        fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
            let resolved = self.inner.resolve(dll, symbol);
            if !self.active || !dll.eq_ignore_ascii_case(BINK_DLL) {
                return resolved;
            }
            let Resolution::Found { address, .. } = resolved else {
                return resolved;
            };
            let ImportSymbol::Name { name, .. } = symbol else {
                return resolved;
            };
            match name.as_str() {
                "BinkWait" => {
                    REAL_WAIT.store(address, Ordering::Release);
                    Resolution::Found {
                        address: bink_wait_hook as *const () as usize,
                        provenance: Provenance::Hle,
                    }
                }
                "BinkNextFrame" => {
                    REAL_NEXT_FRAME.store(address, Ordering::Release);
                    Resolution::Found {
                        address: bink_next_frame_hook as *const () as usize,
                        provenance: Provenance::Hle,
                    }
                }
                _ => resolved,
            }
        }
    }
}

#[cfg(windows)]
pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
) -> Result<()> {
    use std::sync::Arc;
    use jaxe_hle::{HleResolver, HostPolicy};
    use jaxe_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    if execute {
        check_cpu_features()?;
    }
    // A title that relaunched itself: the old process must be gone first.
    if execute {
        // Before anything else maps memory: room below 4 GiB for the title's 32-bit heap.
        jaxe_hle::modules::xmem::hold_low_address_space();
    }
    jaxe_hle::modules::lifecycle::wait_for_previous();
    if execute {
        // Before the host's own memory (the image read below, the GPU
        // device, the caches) takes the space the title's 32-bit memory needs.
        jaxe_hle::modules::xmem::low_guards::install();
    }
    let cfg = jaxe_core::Config::load()?;
    let fsr = fsr_4k::FsrPreset::requested()?;
    let stretch = stretch::requested()?;
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let mut prepared = jaxe_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    match jaxe_game::identify(&hash) {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }

    let images = cfg.cache_subdir("images")?;
    jaxe_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    // A 1440p output made by the title's own settings (`native_1440p`): the legacy UI flag and size kept as
    // Series S has them, so the HUD, minimap and pause map are laid out as on the console and scaled onto the
    // 1440p targets. Not with the resolution mod, which sizes the output itself.
    let native = !ultrawide_mod() && std::env::var("JAXE_NATIVE_1440P").as_deref() == Ok("1");
    // The console's own picture size: what a stretched scene is scaled onto.
    let output = match console {
        Console::SeriesS => [1920, 1080],
        Console::SeriesX => [3840, 2160],
    };
    // Not applied: the title stops in its own code (an assert in its
    // allocator, both traces) a few frames after a scene of another shape
    // than the picture is set up, and a uniform scene is just a render
    // scale. Tried at 1440x1080, 1440x864 and 1280x1080 on 1920x1080 (all
    // stopped), while 1152x648 runs: the check to find before this can be
    // offered. The rest of the path stays in place behind that.
    let stretched: Option<stretch::Stretch> =
        match stretch.as_ref().map(|s| s.for_output(output)).transpose()? {
            Some(s) => {
                tracing::warn!(
                    scene = ?s.scene,
                    output = ?output,
                    "JAXE_STRETCH: not applied (the title stops on a scene of another shape than the picture)"
                );
                None
            }
            None => None,
        };
    anyhow::ensure!(
        !(native && stretched.is_some()),
        "JAXE_STRETCH is not used together with the 1440p output (JAXE_NATIVE_1440P)"
    );
    let image = if native {
        let series_s = matches!(console, Console::SeriesS);
        native_1440p::prepare(&mut prepared, false, series_s)?;
        // SAFETY: nothing else runs yet; the title and the renderer read these later. The display mode stays
        // the stock 3840x2160 (as on Series S): the output is 1440p from the title's own settings.
        unsafe {
            std::env::set_var("JAXE_NATIVE_1440P", "1");
            std::env::set_var("JAXE_DISPLAY_MODE", "3840x2160");
        }
        if fsr.is_some() || std::env::var_os("JAXE_FSR_PC").is_some_and(|v| v == "1") {
            let dir = cfg.fidelityfx_dir.as_deref().context(
                "the PC FSR upscaler needs amd_fidelityfx_upscaler_dx12.dll. Set JAXE_FIDELITYFX_DIR or [paths].fidelityfx_dir to its folder.",
            )?;
            jaxe_hle::modules::fidelityfx::use_host_dir(dir)
                .map_err(anyhow::Error::msg)
                .with_context(|| format!("loading the PC FSR upscaler from {}", dir.display()))?;
        }
        let (w, h) = (native_1440p::width(), native_1440p::height());
        let s = if series_s { "-s" } else { "" };
        let name = match fsr {
            Some(preset) => {
                native_1440p::prepare_upscaler(&mut prepared, preset)?;
                println!("display        {w}x{h} SDR, scene at {} of it through the title's FidelityFX path ({})", preset.render_scale(), preset.name());
                format!("images/native-{w}x{h}-fsr-{}-sdr{s}", preset.name())
            }
            None => {
                println!("display        {w}x{h} SDR from the title's own settings");
                format!("images/native-{w}x{h}-sdr{s}")
            }
        };
        let cache = cfg.cache_subdir(&name)?;
        jaxe_loader::load(&prepared, &cache)?
    } else if let Some(preset) = fsr {
        // On Series S the title keeps its 1080p output: the preset is then the PC FSR's quality at that size
        // (performance: 960x540 to 1920x1080), which runs (2026-12-03, beach save, camera turning).
        // The scanout the preset's render size is taken from: Series S presents its own 1080p (so
        // performance is a 960x540 render), Series X the stock 4K.
        if let Some(s) = &stretched {
            println!(
                "display        {}x{} SDR, scene {}x{} stretched over it (JAXE_STRETCH)",
                output[0], output[1], s.scene.0, s.scene.1
            );
        }
        fsr_4k::prepare_fsr_4k(&mut prepared, preset, !ultrawide_mod(), output, stretched.as_ref())?;
        let dir = cfg.fidelityfx_dir.as_deref().context(
            "FSR 4K requires amd_fidelityfx_upscaler_dx12.dll. Set JAXE_FIDELITYFX_DIR or [paths].fidelityfx_dir to its folder.",
        )?;
        // Select the provider before the first lookup builds the import registry.
        jaxe_hle::modules::fidelityfx::use_host_dir(dir)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("loading the PC FSR upscaler from {}", dir.display()))?;
        // SAFETY: Windows supports setting the environment across threads.
        // No title code has run or queried DXGI yet.
        // (With the ultrawide mod the output is the mod's size, which the launcher reports.)
        if !ultrawide_mod() {
            unsafe { std::env::set_var("JAXE_DISPLAY_MODE", "3840x2160") };
        }
        let cache = cfg.cache_subdir(&match &stretched {
            Some(s) => format!("images/stretch-{}x{}-fsr-{}-sdr", s.scene.0, s.scene.1, preset.name()),
            None => format!("images/fsr-{}-4k-sdr", preset.name()),
        })?;
        jaxe_loader::load(&prepared, &cache)?
    } else {
        if std::env::var_os("JAXE_FSR_PC").is_some_and(|v| v == "1") || stretched.is_some() {
            use_host_upscaler(&cfg)?;
        }
        if let Some(s) = &stretched {
            // The renderer picker is made to return FidelityFX and the render size is that path's, so
            // this is the one that runs (the title's own upscaler has a single shape only).
            stretch::prepare(&mut prepared, s, 3, false)?;
            println!(
                "display        {}x{} SDR, scene {}x{} stretched over it (JAXE_STRETCH)",
                output[0], output[1], s.scene.0, s.scene.1
            );
            let cache = cfg.cache_subdir(&format!("images/stretch-{}x{}-sdr", s.scene.0, s.scene.1))?;
            jaxe_loader::load(&prepared, &cache)?
        } else {
            jaxe_loader::load(&prepared, &images)?
        }
    };
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: run 65's memory map).
    let image_name = prepared.file_name();
    drop(prepared);
    drop(original);
    jaxe_hle::runtime::set_main_image(image.base());
    jaxe_hle::runtime::set_image_path(image.base(), exe);
    load_ultrawide_mod();
    #[cfg(windows)]
    if fsr.is_some() && ultrawide_mod() {
        // SAFETY: the image is mapped and none of its code has run.
        unsafe { select_fsr_after_mod(image.base()) };
    }
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = jaxe_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    jaxe_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    jaxe_hle::modules::files::mount_at('T', &temp);
    jaxe_hle::runtime::set_title(jaxe_hle::runtime::Title { storage, ..title });
    jaxe_hle::console::set(match console {
        Console::SeriesX => jaxe_hle::console::Console::SeriesX,
        Console::SeriesS => jaxe_hle::console::Console::SeriesS,
    });
    println!("console        {}", jaxe_hle::console::current().name());
    let dlls = jaxe_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        jaxe_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }
    let imported: Vec<&str> = image
        .info()
        .imports
        .iter()
        .map(|m| m.dll.as_str())
        .collect();
    let mapped: Vec<&str> = dlls.iter().map(|(name, _)| name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &wanted);
    if !absent.is_empty() {
        let message = format!(
            "{} not in {}, and neither the host nor jaxe provides {}: the package is \
             incomplete; copy every file of the package next to the executable",
            absent.join(", "),
            title_dir.display(),
            if absent.len() == 1 { "it" } else { "them" },
        );
        println!("missing dlls   {message}");
        // None of their imports can be bound, so the title stops at its first
        // call into one (the Starry Studio's great auto-borrower 1.0.2.1 at +0x2237178 during
        // System Init, #930) with nothing saying why. Stubs only if asked for.
        if execute && matches!(unimplemented, Unimplemented::Trap) {
            anyhow::bail!(
                "the title's own DLLs are missing: {message} (`--unimplemented zero` runs it anyway)"
            );
        }
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    let skip_intro = skip_intro::enabled();
    if skip_intro {
        tracing::info!("skip-intro: enabled for startup Bink videos (JAXE_SKIP_INTRO=1)");
    }
    let exe_resolver = skip_intro::SkipIntroResolver {
        inner: &with_dlls,
        active: skip_intro,
    };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    show(&exe_name, image.bind_imports(&exe_resolver, policy)?);
    if execute {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, and nothing of it has run yet.
        unsafe { jaxe_loader::write_sites::apply_asked(&image_name, image.base(), size) };
    }
    // Renderer port #2 (JAXE_PORT_DESCRIPTORS=1): the title's stores of
    // descriptor records tell the layer their slots.
    #[cfg(windows)]
    if execute && jaxe_hle::port_descriptors::on() {
        use jaxe_loader::descriptor_sites::{Hooked, SITES, apply};
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, nothing of it has run yet, and the
        // marks are a static.
        let done = unsafe { apply(image.base(), size, jaxe_hle::port_descriptors::marks_address(), &SITES) };
        let patched = done.iter().filter(|d| **d == Hooked::Done).count();
        println!("renderer port 2: {patched} of {} descriptor record stores of the title patched", SITES.len());
        jaxe_hle::port_descriptors::hooked(image.base(), size, patched);
    }
    // The frame rate (JAXE_FRAME_INTERVAL_MS, off without it): our frame
    // clock ticks at that interval (jaxe-gpu), and the title is given
    // the matching rate in place of its setting's 30 (JAXE_TITLE_FPS
    // overrides it; `off` leaves the title alone).
    #[cfg(windows)]
    if execute && let Some(ms) = jaxe_loader::frame_rate::asked_interval_ms() {
        use jaxe_loader::frame_rate::{Patched, SITES, apply, title_interval_us, title_rate};
        let asked = std::env::var("JAXE_TITLE_FPS").ok();
        match title_rate(ms, asked.as_deref()) {
            Some(rate) => {
                let size = image.info().size_of_image as usize;
                // SAFETY: the image stays mapped and nothing of it has run yet.
                let done = unsafe { apply(image.base(), size, rate, &SITES) };
                let patched = done.iter().filter(|d| **d == Patched::Done).count();
                println!(
                    "frame rate: our clock {ms} ms; the title's rate {rate} ({patched} of {} reads of its setting patched; it asks for {} us at 60 Hz)",
                    SITES.len(),
                    title_interval_us(rate, false)
                );
            }
            None => println!("frame rate: our clock {ms} ms; the title's own rate (30) left as it is"),
        }
    }
    // The output size and render scale (JAXE_OUTPUT, JAXE_RENDER_SCALE,
    // JAXE_UPSCALER; each off without it).
    #[cfg(windows)]
    if execute {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped and nothing of it has run yet.
        unsafe { jaxe_loader::resolution::apply_always(image.base(), size) };
    }
    // (A stretched session configured its own render size and upscaler above.)
    #[cfg(windows)]
    if execute && fsr.is_none() && stretched.is_none() {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped and nothing of it has run yet.
        unsafe { jaxe_loader::resolution::apply_asked(image.base(), size) };
    }
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    jaxe_loader::report_crashes();
    jaxe_loader::set_before_thread_shutdown(jaxe_hle::known_pipelines::flush);
    jaxe_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    jaxe_hle::runtime::use_console_timers();
    #[cfg(feature = "diagnostics")]
    diagnostics(&image, &cfg);
    quiet_title_watchdog(image.base(), image.info().size_of_image as usize);
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    jaxe_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    jaxe_hle::known_pipelines::flush();
    println!("title exited with {code}");
    Ok(())
}

/// The debugging aids (README): scheduled stack dumps, watched values and
/// memory saved on a crash.
#[cfg(all(windows, feature = "diagnostics"))]
fn diagnostics(image: &jaxe_loader::LoadedImage, cfg: &jaxe_core::Config) {
    jaxe_loader::dump_stacks_on_schedule();
    jaxe_loader::profile_on_schedule(jaxe_hle::frame_phase);
    jaxe_hle::modules::audio::capture::start();
    watch(image.base(), image.info().size_of_image as usize);
    timers(image.base(), image.info().size_of_image as usize);
    poke(image.base(), image.info().size_of_image as usize);
    channel(image.base(), image.info().size_of_image as usize);
    // Debugging aid: `JAXE_CRASH_SAVE=<rva>:<len>,...` (hex) writes those
    // title ranges to `crash-<rva>.bin` in the cache dir on a crash.
    let size = image.info().size_of_image as usize;
    let ranges = std::env::var("JAXE_CRASH_SAVE").unwrap_or_default();
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    jaxe_loader::save_on_crash(
        ranges
            .split(',')
            .filter_map(|r| r.split_once(':'))
            .filter_map(|(rva, len)| Some((hex(rva)?, hex(len)?)))
            .filter(|&(rva, len)| rva.checked_add(len).is_some_and(|end| end <= size))
            .map(|(rva, len)| {
                let file = cfg.cache_dir.join(format!("crash-{rva:x}.bin"));
                (image.base() + rva, len, file)
            })
            .collect(),
    );
}

/// Debugging aid: `JAXE_WATCH=<rva>,...` (hex) logs the u32 at each
/// title+rva whenever it changes, polled every 5 ms (an engine's state, say).
#[cfg(all(windows, feature = "diagnostics"))]
fn watch(base: usize, size: usize) {
    let Ok(list) = std::env::var("JAXE_WATCH") else {
        return;
    };
    let rvas: Vec<usize> = list
        .split(',')
        .filter_map(|r| usize::from_str_radix(r.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&rva| rva + 4 <= size)
        .collect();
    std::thread::spawn(move || {
        let mut seen = vec![None; rvas.len()];
        loop {
            for (&rva, seen) in rvas.iter().zip(&mut seen) {
                // SAFETY: four bytes inside the mapped image, checked above.
                let value = unsafe { ((base + rva) as *const u32).read_volatile() };
                if *seen != Some(value) {
                    eprintln!("jaxe: title+{rva:#x} = {value:#x}");
                    *seen = Some(value);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
}

/// Debugging aid: `JAXE_TIMER_LOG=1` logs the title's timers once a
/// second (`jaxe_loader::frame_rate`): its frame time and limiter flag,
/// and each timer's two times, step in seconds and in milliseconds. Whether
/// game time keeps to the wall clock at any frame rate is read from these.
#[cfg(all(windows, feature = "diagnostics"))]
fn timers(base: usize, size: usize) {
    use jaxe_loader::frame_rate::{FRAME_US, LIMITER_ON, TIMERS};
    if std::env::var("JAXE_TIMER_LOG").ok().as_deref() != Some("1") {
        return;
    }
    if TIMERS.iter().chain([&FRAME_US, &LIMITER_ON]).any(|&rva| rva + 0x14 > size) {
        return;
    }
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let u32_at = |rva: usize| {
            // SAFETY: inside the mapped image (checked above), title data.
            unsafe { ((base + rva) as *const u32).read_volatile() }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let timers: Vec<String> = TIMERS
                .iter()
                .map(|&t| {
                    let step = f32::from_bits(u32_at(t + 0xc));
                    format!("{} {} {step:.4} {}", u32_at(t), u32_at(t + 4), u32_at(t + 0x10))
                })
                .collect();
            eprintln!(
                "jaxe: the title's timers at {} ms: frame_us {} limiter {} frames {}; timers (time ms, frames, step s, step ms): {}",
                start.elapsed().as_millis(),
                u32_at(FRAME_US),
                u32_at(LIMITER_ON) & 0xff,
                jaxe_hle::frames_begun(),
                timers.join(" | ")
            );
        }
    });
}

/// Debugging aid: `JAXE_POKE=<rva>:<byte>,...` (hex) writes the byte at
/// each title+rva twice a second. A title that ends itself when its main
/// loop has not ticked for a while (the Starry Studio's flagship sandbox: 30 s) runs on
/// through slower frames with its tick flag poked. The address must be
/// writable title data.
#[cfg(all(windows, feature = "diagnostics"))]
fn poke(base: usize, size: usize) {
    let Ok(list) = std::env::var("JAXE_POKE") else {
        return;
    };
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let pokes: Vec<(usize, u8)> = list
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(rva, byte)| Some((hex(rva)?, u8::try_from(hex(byte)?).ok()?)))
        .filter(|&(rva, _)| rva < size)
        .collect();
    std::thread::spawn(move || {
        loop {
            for &(rva, byte) in &pokes {
                // SAFETY: a byte inside the mapped image, checked above.
                unsafe { ((base + rva) as *mut u8).write_volatile(byte) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// A live channel for a menu outside the process: `JAXE_CHANNEL=<file>` names a
/// file that is watched; every time its contents change the commands in it are
/// applied to title memory and the answers are written to `<file>.log` beside
/// it. Nothing is written unless the file says so.
///
/// One command per line, numbers in hex, `#` starts a comment:
///
/// ```text
/// read 1a2b00 40          # log the bytes there; writes nothing
/// patch 1a2b3c 00         # write one byte, once
/// patch 1a2b3c 00 keep    # write it every 250 ms until the file changes
/// ```
///
/// A patch or a read is refused unless its rva lies inside the mapped image
/// **and** inside a range declared in the allow list (`JAXE_CHANNEL_ALLOW`,
/// default `<channel>.allow`). The allow list is re-read whenever it changes,
/// one range per line, hex, `#` comments: `<rva>` or `<rva> <len>`; nothing is
/// writable before a range has been declared.
#[cfg(all(windows, feature = "diagnostics"))]
fn channel(base: usize, size: usize) {
    let Ok(path) = std::env::var("JAXE_CHANNEL") else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    let log = path.with_extension("log");
    let allow_path = std::env::var("JAXE_CHANNEL_ALLOW")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| path.with_extension("allow"));
    println!(
        "channel: watching {} (answers in {}, allowed ranges in {})",
        path.display(),
        log.display(),
        allow_path.display()
    );
    std::thread::spawn(move || {
        let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
        let mut seen: Vec<u8> = Vec::new();
        let mut apply = true;
        let mut keep: Vec<(usize, u8)> = Vec::new();
        // (start, end) pairs the owner declared; empty means nothing is writable.
        let mut allow: Vec<(usize, usize)> = Vec::new();
        let mut allow_seen: Vec<u8> = Vec::new();
        loop {
            if let Ok(text) = std::fs::read(&allow_path) {
                if text != allow_seen {
                    allow_seen = text.clone();
                    allow = String::from_utf8_lossy(&text)
                        .lines()
                        .filter_map(|line| {
                            let line = line.split('#').next().unwrap_or("").trim().to_owned();
                            let mut w = line.split_whitespace();
                            let at = hex(w.next()?)?;
                            let len = match w.next() {
                                Some(len) => hex(len)?,
                                None => 1,
                            };
                            Some((at, at.checked_add(len.max(1))?))
                        })
                        .collect();
                }
            }
            let declared = |at: usize, len: usize| {
                allow.iter().any(|&(from, to)| at >= from && at.checked_add(len).is_some_and(|end| end <= to))
            };
            if let Ok(text) = std::fs::read(&path) {
                if text != seen {
                    seen = text.clone();
                    apply = true;
                }
            }
            if apply {
                apply = false;
                keep.clear();
                let mut out = String::new();
                let text = String::from_utf8_lossy(&seen).to_string();
                for line in text.lines() {
                    let line = line.split('#').next().unwrap_or("").trim().to_owned();
                    if line.is_empty() {
                        continue;
                    }
                    let mut words = line.split_whitespace();
                    match (words.next(), words.next(), words.next(), words.next()) {
                        (Some("patch"), Some(rva), Some(byte), rest) => {
                            let at = hex(rva);
                            let value = hex(byte).and_then(|b| u8::try_from(b).ok());
                            match (at, value) {
                                (Some(at), Some(value)) if at < size && declared(at, 1) => {
                                    // SAFETY: a byte inside the mapped image, checked above.
                                    unsafe { ((base + at) as *mut u8).write_volatile(value) };
                                    let held = rest.is_some_and(|r| r == "keep");
                                    if held {
                                        keep.push((at, value));
                                    }
                                    out.push_str(&format!(
                                        "patch {at:x} = {value:02x}{}\n",
                                        if held { " (kept)" } else { "" }
                                    ));
                                }
                                (Some(at), _) if at >= size => {
                                    out.push_str(&format!("patch {at:x} refused: past the image\n"))
                                }
                                (Some(at), _) => out.push_str(&format!(
                                    "patch {at:x} refused: not in the allow list\n"
                                )),
                                _ => out.push_str(&format!("patch line unreadable: {line}\n")),
                            }
                        }
                        (Some("read"), Some(rva), Some(len), _) => {
                            match (hex(rva), hex(len)) {
                                (Some(at), Some(len))
                                    if len <= 4096
                                        && at.checked_add(len).is_some_and(|end| end <= size)
                                        && declared(at, len) =>
                                {
                                    // SAFETY: the whole range is inside the mapped image.
                                    let bytes = unsafe {
                                        std::slice::from_raw_parts((base + at) as *const u8, len)
                                    };
                                    out.push_str(&format!("read {at:x}+{len:x}:"));
                                    for chunk in bytes.chunks(16) {
                                        out.push('\n');
                                        out.push_str(&format!("  {at:x}: "));
                                        for b in chunk {
                                            out.push_str(&format!("{b:02x} "));
                                        }
                                    }
                                    out.push('\n');
                                }
                                _ => out.push_str(&format!(
                                    "read refused (outside the allow list or past the image): {line}\n"
                                )),
                            }
                        }
                        (Some(other), ..) => out.push_str(&format!("unknown command {other}\n")),
                        _ => {}
                    }
                }
                if let Some(dir) = log.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(&log, out);
            }
            for &(at, value) in &keep {
                // SAFETY: checked when the line was read.
                unsafe { ((base + at) as *mut u8).write_volatile(value) };
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    });
}

/// Loads the PC FSR upscaler a stretched or FSR session needs, once.
#[cfg(windows)]
fn use_host_upscaler(cfg: &jaxe_core::Config) -> Result<()> {
    let dir = cfg.fidelityfx_dir.as_deref().context(
        "a stretched or FSR session needs amd_fidelityfx_upscaler_dx12.dll. Set JAXE_FIDELITYFX_DIR or [paths].fidelityfx_dir to its folder.",
    )?;
    match jaxe_hle::modules::fidelityfx::use_host_dir(dir) {
        Ok(()) => Ok(()),
        // Another branch selected it: one provider per run.
        Err(why) if why.contains("already initialized") => Ok(()),
        Err(why) => Err(anyhow::Error::msg(why))
            .with_context(|| format!("loading the PC FSR upscaler from {}", dir.display())),
    }
}

/// DLLs the host or our runtime provide are never taken from the title.
#[cfg(windows)]
fn title_dll(host: &jaxe_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !jaxe_hle::registry().iter().any(|m| m.serves(dll))
}

/// The DLLs among `imported` (the main image's static imports) that must
/// come from the title's folder (`wanted`) but were not mapped from it:
/// none of their imports can be bound. Each named once, case ignored.
#[cfg(any(windows, test))]
fn absent_title_dlls(
    imported: &[&str],
    mapped: &[&str],
    wanted: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let known = |list: &[&str]| list.iter().any(|m| m.eq_ignore_ascii_case(dll));
        if wanted(dll) && !known(mapped) && !absent.iter().any(|a| a.eq_ignore_ascii_case(dll)) {
            absent.push(dll.to_owned());
        }
    }
    absent
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
#[cfg(windows)]
struct LateDlls {
    host: jaxe_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: jaxe_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, jaxe_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, jaxe_loader::BindReport),
    ) -> Result<Option<usize>> {
        use jaxe_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = jaxe_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = jaxe_hle::HleResolver::new(self.host.clone());
                let old = jaxe_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = jaxe_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

#[cfg(windows)]
impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

#[cfg(test)]
mod absent_tests {
    use super::absent_title_dlls;

    #[test]
    fn title_dlls_missing_from_the_folder_are_named_once() {
        // The host provides kernel32, our runtime d3d12_xs; the rest are the
        // title's own (#930: the four DLLs beside the executable missing).
        let wanted = |dll: &str| {
            !["KERNEL32.dll", "d3d12_xs.dll"]
                .iter()
                .any(|h| h.eq_ignore_ascii_case(dll))
        };
        let imported = [
            "KERNEL32.dll",
            "d3d12_xs.dll",
            "XboxBvhBuilder.dll",
            "MSVCP140.dll",
            "Bink2Scarlett.dll",
            "xboxbvhbuilder.dll",
        ];
        let mapped = ["msvcp140.dll"];
        assert_eq!(
            absent_title_dlls(&imported, &mapped, &wanted),
            ["XboxBvhBuilder.dll", "Bink2Scarlett.dll"]
        );
    }

    #[test]
    fn a_complete_package_has_nothing_absent() {
        let wanted = |dll: &str| dll.starts_with("Title");
        assert!(absent_title_dlls(&["Title.dll", "Host.dll"], &["TITLE.DLL"], &wanted).is_empty());
        assert!(absent_title_dlls(&[], &[], &wanted).is_empty());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::{Arc, Mutex};

    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(super::LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (theirs, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                theirs.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn cpu_feature_check_matches_host() {
        let skip = std::env::var(super::SKIP_CPU_CHECK_ENV).ok();
        #[cfg(target_arch = "x86_64")]
        let expected_ok =
            std::arch::is_x86_feature_detected!("avx2") || skip.as_deref() == Some("1");
        #[cfg(not(target_arch = "x86_64"))]
        let expected_ok = true;
        assert_eq!(super::check_cpu_features().is_ok(), expected_ok);
    }
}

#[cfg(test)]
mod cpu_check_tests {
    use super::{SKIP_CPU_CHECK_ENV, check_cpu_features_with};

    #[test]
    fn avx2_present_passes() {
        assert!(check_cpu_features_with(true, None).is_ok());
        assert!(check_cpu_features_with(true, Some("0")).is_ok());
        assert!(check_cpu_features_with(true, Some("1")).is_ok());
    }

    #[test]
    fn avx2_missing_fails_with_clear_error() {
        for skip in [None, Some(""), Some("0"), Some("true")] {
            let err = check_cpu_features_with(false, skip).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AVX2"), "unexpected error: {msg}");
            assert!(msg.contains("Xbox Series"), "unexpected error: {msg}");
            assert!(msg.contains(SKIP_CPU_CHECK_ENV), "unexpected error: {msg}");
        }
    }

    #[test]
    fn skip_env_var_bypasses_missing_avx2() {
        assert!(check_cpu_features_with(false, Some("1")).is_ok());
    }
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: Unimplemented, _: bool, _: bool, _: Console) -> Result<()> {
    anyhow::bail!("running titles requires Windows")
}

/// Whether `JAXE_ULTRAWIDE_DLL` names the ultrawide mod to load.
fn ultrawide_mod() -> bool {
    std::env::var_os("JAXE_ULTRAWIDE_DLL").is_some_and(|p| !p.is_empty())
}

/// FSR with the ultrawide mod: once the mod has patched (or given up, a few seconds), the title's
/// renderer selection is made FidelityFX's ([`fsr_4k::PICKER_FSR`]), so the PC FSR upscales to the
/// mod's output size. Before the mod, it would have found other bytes there and patched nothing.
#[cfg(windows)]
unsafe fn select_fsr_after_mod(base: usize) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualProtect(at: *mut std::ffi::c_void, len: usize, protect: u32, old: *mut u32) -> i32;
    }
    let at = (base + fsr_4k::PICKER_AT) as *mut u8;
    // The mod's last write there: its `cmovne` (+5) made nops.
    let started = std::time::Instant::now();
    // SAFETY: inside the mapped image.
    while unsafe { std::ptr::read_volatile(at.add(5)) } != 0x90 && started.elapsed() < std::time::Duration::from_secs(5) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let mut old = 0u32;
    // SAFETY: eight bytes of the image's code, made writable for the copy and given back.
    unsafe {
        if VirtualProtect(at.cast(), 8, 0x40, &mut old) == 0 {
            tracing::warn!("FSR with the ultrawide mod: renderer selection not writable; the game's own upscaler runs");
            return;
        }
        std::ptr::copy_nonoverlapping(fsr_4k::PICKER_FSR.as_ptr(), at, 8);
        VirtualProtect(at.cast(), 8, old, &mut old);
    }
    tracing::info!(waited_ms = started.elapsed().as_millis() as u64, "FSR with the ultrawide mod: FidelityFX selected after the mod patched");
}

/// `JAXE_ULTRAWIDE_DLL`: the community ultrawide mod, loaded
/// here and not as a `dxgi.dll` beside the exe. Its patcher takes the first
/// large program image it finds for the game and gives up when it is not: as a
/// `dxgi.dll` it starts before the game is mapped and finds the AMD driver's
/// DLL (141 MB) instead. Loaded now, with the game mapped and none of its code
/// run, it finds the game; the wait gives its patcher thread time to finish
/// before the title starts. Its own lines (`uw: ...`) go to the console.
fn load_ultrawide_mod() {
    let Some(path) = std::env::var_os("JAXE_ULTRAWIDE_DLL").filter(|p| !p.is_empty()) else {
        return;
    };
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = std::path::Path::new(&path).as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: a NUL-terminated path; the module stays loaded for the run.
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LoadLibraryW(name: *const u16) -> *mut std::ffi::c_void;
        }
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            tracing::warn!(path = %std::path::Path::new(&path).display(), error = %std::io::Error::last_os_error(), "ultrawide mod did not load");
            return;
        }
        tracing::info!(path = %std::path::Path::new(&path).display(), "ultrawide mod loaded");
        std::thread::sleep(std::time::Duration::from_millis(1500));
    }
}

/// Ported from upstream (v2026.11.30.02). The title's watchdog
/// thread ends the process when its heartbeat has not changed for 30 one-second ticks, or when a
/// subsystem's timestamp is older than its limit: it writes `0x4D8BD421` to address 0 (`+0x23cf683`,
/// a crash). A long stall that recovers (shader builds, stream-in) is not a hang. Bit 0 of the byte
/// at `+0x71b6340` is the watchdog's quit flag (upstream), set every half
/// second; the subsystem branch does not read it, so both conditional jumps into the trap (`jae` at
/// +0x2215bdc, the count's `je` at +0x2215c70) are made no-ops. Only when the trap's bytes are where
/// they are in the image this was read from. Off by default: `JAXE_QUIET_WATCHDOG=1` turns it on.
#[cfg(windows)]
fn quiet_title_watchdog(base: usize, size: usize) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualProtect(at: *mut std::ffi::c_void, len: usize, protect: u32, old: *mut u32) -> i32;
    }
    const PAGE_EXECUTE_READWRITE: u32 = 0x40;
    const TRAP: usize = 0x23cf683;
    const TRAP_BYTES: [u8; 11] = [0xc7, 0x04, 0x25, 0x00, 0x00, 0x00, 0x00, 0x21, 0xd4, 0x8b, 0x4d];
    const QUIT: usize = 0x71b6340;
    if !std::env::var_os("JAXE_QUIET_WATCHDOG").is_some_and(|v| v == "1") {
        return;
    }
    if TRAP + TRAP_BYTES.len() > size || QUIT >= size {
        return;
    }
    // SAFETY: inside the mapped image (checked above); code is readable.
    let found = unsafe { std::slice::from_raw_parts((base + TRAP) as *const u8, TRAP_BYTES.len()) };
    if found != TRAP_BYTES {
        eprintln!("jaxe: the title's watchdog was not found where it is in the image this was made for: left alone");
        return;
    }
    for (rva, expected) in [(0x2215bdc_usize, [0x73_u8, 0x2e]), (0x2215c70, [0x74, 0x04])] {
        if rva + 2 > size {
            continue;
        }
        let at = (base + rva) as *mut u8;
        // SAFETY: two bytes of the mapped image's code, inside its size (checked above).
        let now = unsafe { [at.read(), at.add(1).read()] };
        if now != expected {
            eprintln!("jaxe: the title's watchdog jump at +{rva:#x} is not the expected one: left alone");
            continue;
        }
        let mut old = 0u32;
        // SAFETY: the same two bytes; their protection is put back after the write.
        unsafe {
            if VirtualProtect(at.cast(), 2, PAGE_EXECUTE_READWRITE, &mut old) != 0 {
                at.write_volatile(0x90);
                at.add(1).write_volatile(0x90);
                let mut back = 0u32;
                VirtualProtect(at.cast(), 2, old, &mut back);
                eprintln!("jaxe: the title's watchdog jump at +{rva:#x} into the trap is now a no-op");
            }
        }
    }
    let flag = base + QUIT;
    let started = std::thread::Builder::new().name("jaxe-watchdog-off".to_owned()).spawn(move || {
        loop {
            // SAFETY: a byte of the image's writable data (the flag the watchdog reads), checked above.
            let byte = unsafe { &*(flag as *const std::sync::atomic::AtomicU8) };
            byte.fetch_or(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
    match started {
        Ok(_) => eprintln!("jaxe: the title's 30 s watchdog is told to quit, so a long stall is not ended as a crash"),
        Err(error) => eprintln!("jaxe: the title's watchdog could not be told to quit: {error}"),
    }
}

#[cfg(not(windows))]
fn quiet_title_watchdog(_: usize, _: usize) {}
