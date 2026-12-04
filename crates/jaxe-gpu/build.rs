//! Fingerprints the shader translator, so that cached translations
//! (`src/shader_cache.rs`) last until the translator itself changes and not
//! only until the next build of anything. Also sets `cfg(agility_runtime)` for
//! the unit-test executable when the D3D12 runtime staged by
//! `cargo xtask agility` is present.

use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// The `[[package]]` entries of `Cargo.lock` that `jaxe-shader` depends on
/// (itself included), as text in lock order. Hashing the whole lock threw every
/// player's translated shaders away on any dependency bump anywhere in the
/// workspace (tip from a contributor's fork, 2026-12-01); only the translator's
/// own dependency tree can change what it emits.
fn translator_lock(lock: &str) -> String {
    let mut packages: Vec<(String, String, Vec<String>)> = Vec::new();
    for block in lock.split("[[package]]").skip(1) {
        let field = |key: &str| {
            block
                .lines()
                .find_map(|l| l.strip_prefix(key).map(|v| v.trim_matches([' ', '=', '"']).to_owned()))
                .unwrap_or_default()
        };
        let deps = block.split_once("dependencies = [").map_or(Vec::new(), |(_, rest)| {
            rest.split(']').next().unwrap_or("").split(',')
                .map(|d| d.trim().trim_matches('"').split(' ').next().unwrap_or("").to_owned())
                .filter(|d| !d.is_empty())
                .collect()
        });
        packages.push((field("name"), block.trim().to_owned(), deps));
    }
    let mut wanted = vec!["jaxe-shader".to_owned()];
    let mut i = 0;
    while i < wanted.len() {
        if let Some((_, _, deps)) = packages.iter().find(|(n, ..)| *n == wanted[i]) {
            for d in deps {
                if !wanted.contains(d) {
                    wanted.push(d.clone());
                }
            }
        }
        i += 1;
    }
    packages.iter().filter(|(n, ..)| wanted.contains(n)).map(|(_, text, _)| text.as_str()).collect::<Vec<_>>().join("\n")
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(agility_runtime)");
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let crates = here.join("..");
    let root = crates.join("..");
    // The translator, what it is built from, and the form entries are kept in.
    let mut all = vec![
        crates.join("jaxe-shader/Cargo.toml"),
        here.join("src/shader_cache.rs"),
        root.join("rust-toolchain.toml"),
    ];
    let source = crates.join("jaxe-shader/src");
    println!("cargo:rerun-if-changed={}", source.display());
    files(&source, &mut all);
    all.sort();
    let mut hash = blake3::Hasher::new();
    for path in &all {
        println!("cargo:rerun-if-changed={}", path.display());
        // Names and line endings as they are in every checkout.
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let bytes: Vec<u8> = std::fs::read(path).unwrap_or_default().into_iter().filter(|&b| b != 13).collect();
        hash.update(name.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    let lock_path = root.join("Cargo.lock");
    println!("cargo:rerun-if-changed={}", lock_path.display());
    let lock = std::fs::read_to_string(&lock_path).unwrap_or_default().replace('\r', "");
    let ours = translator_lock(&lock);
    assert!(ours.contains("name = \"jaxe-shader\""), "Cargo.lock has no jaxe-shader entry");
    hash.update(b"Cargo.lock:jaxe-shader");
    hash.update(ours.as_bytes());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=JAXE_TRANSLATOR={}", hash.finalize().to_hex());

    // D3D12 uses the runtime an executable names only if it is there: with the
    // exports but no D3D12Core.dll, device creation fails. So the tests export
    // them only when the runtime is staged; without it they use the in-box
    // runtime. The exports are a linker directive in src/agility.rs, which
    // only the unit-test executable has: a link argument from here would
    // reach the integration tests too, which lack the symbols.
    // OUT_DIR is <target>/<profile>/build/<package>-<hash>/out.
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let Some(profile) = out
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "build"))
        .and_then(|p| p.parent())
    else {
        return;
    };
    let core = profile.join("D3D12").join("D3D12Core.dll");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if msvc && core.exists() {
        println!("cargo::rerun-if-changed={}", core.display());
        println!("cargo::rustc-cfg=agility_runtime");
    } else {
        // Watching a missing file would rebuild the crate every time;
        // `cargo xtask agility` touches this file instead.
        println!("cargo::rerun-if-changed=build.rs");
    }
}
