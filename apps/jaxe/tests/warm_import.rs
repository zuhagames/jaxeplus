#![cfg(windows)]

use std::fs;
use std::path::Path;
use std::process::Command;

fn warm(root: &Path, cache: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jaxe"))
        .current_dir(root)
        .env_remove("JAXE_CONFIG")
        .env_remove("JAXE_WARM_BAD")
        .env_remove("JAXE_WAVE_WIDE")
        .env("JAXE_CACHE_DIR", cache)
        .env("JAXE_DATA_DIR", root.join("data"))
        // Keep fingerprint computation deterministic without probing a host GPU.
        .env("JAXE_D3D12_ADAPTER", u32::MAX.to_string())
        .env("JAXE_D3D12_WARP", "0")
        .args(["warm", "--jobs", "1", "--limit", "0"])
        .args(args)
        .output()
        .unwrap()
}

/// A shader record: stage, hash, length, container.
fn shader(id: u8, container: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8];
    out.extend([id; 32]);
    out.extend((container.len() as u32).to_le_bytes());
    out.extend(container);
    out
}

/// A minimal pipeline record (the key alone, as `warm_bad` writes them).
fn pipeline(id: u8) -> Vec<u8> {
    let mut out = 16u32.to_le_bytes().to_vec();
    out.extend([id; 16]);
    out
}

fn key(id: u8) -> String {
    format!("{id:02x}").repeat(16)
}

#[test]
fn warm_import_adds_what_is_missing_once() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("cache");
    let ours = cache.join("pipelines");
    let other = root.path().join("other");
    let theirs = other.join("cache").join("pipelines");
    fs::create_dir_all(&ours).unwrap();
    fs::create_dir_all(&theirs).unwrap();

    // Ours: shader 1, pipelines 1 and 2, a torn pipeline at the end, an early
    // list without its last newline.
    fs::write(ours.join("known-shaders.bin"), shader(1, b"one")).unwrap();
    let mut book = [pipeline(0x11), pipeline(0x22)].concat();
    book.extend([16, 0, 0, 0, 0x99]);
    fs::write(ours.join("known-pipelines.bin"), book).unwrap();
    fs::write(ours.join("early-pipelines.txt"), key(0x11)).unwrap();
    // Theirs: shaders 1 and 2, pipelines 2 and 3, early 2 and 3.
    fs::write(theirs.join("known-shaders.bin"), [shader(1, b"one"), shader(2, b"two!")].concat()).unwrap();
    fs::write(theirs.join("known-pipelines.bin"), [pipeline(0x22), pipeline(0x33)].concat()).unwrap();
    fs::write(theirs.join("early-pipelines.txt"), format!("{}\n{}\n", key(0x22), key(0x33))).unwrap();

    // The install's folder is enough: its cache\pipelines is found.
    let out = warm(root.path(), &cache, &["--import", other.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("1 pipelines, 1 shaders, 2 keys drawn with"), "{stdout}");
    assert!(stdout.contains("3 pipelines known"), "{stdout}");

    assert_eq!(fs::read(ours.join("known-shaders.bin")).unwrap(), [shader(1, b"one"), shader(2, b"two!")].concat());
    assert_eq!(
        fs::read(ours.join("known-pipelines.bin")).unwrap(),
        [pipeline(0x11), pipeline(0x22), pipeline(0x33)].concat()
    );
    let early = fs::read_to_string(ours.join("early-pipelines.txt")).unwrap();
    assert_eq!(early.lines().collect::<Vec<_>>(), [key(0x11), key(0x22), key(0x33)]);

    // Again: nothing new.
    let out = warm(root.path(), &cache, &["--import", theirs.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("0 pipelines, 0 shaders, 0 keys drawn with"), "{stdout}");

    // Its own book, or a folder without one: refused, nothing changed.
    for bad in [&ours, &root.path().join("data")] {
        let out = warm(root.path(), &cache, &["--import", bad.to_str().unwrap()]);
        assert!(!out.status.success(), "{out:?}");
    }
    assert_eq!(
        fs::read(ours.join("known-pipelines.bin")).unwrap(),
        [pipeline(0x11), pipeline(0x22), pipeline(0x33)].concat()
    );
}
