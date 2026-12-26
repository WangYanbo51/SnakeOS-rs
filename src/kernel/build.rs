//! Link layout arguments owned by the `snake-kernel` package (not by the
//! `x86_64-unknown-none` target triple in `.cargo/config.toml`).

use std::path::PathBuf;

fn main() {
    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    if std::env::var_os("CARGO_FEATURE_SELFTEST").is_some() {
        build_smoke(&manifest_dir.join("../user"));
    }
    let script = manifest_dir.join("linker.ld");
    println!("cargo:rerun-if-changed={}", script.display());
    // rustc invokes rust-lld for x86_64-unknown-none; normalise separators and
    // emit -T via an absolute path so cwd never matters. max-page-size=4096
    // keeps PT_LOAD p_vaddr/p_offset page-congruent for loader validation.
    let script = script.to_string_lossy().replace('\\', "/");
    println!("cargo:rustc-link-arg=-T{script}");
    println!("cargo:rustc-link-arg=-z");
    println!("cargo:rustc-link-arg=max-page-size=4096");
}

// Keep direct cargo builds independent of previously staged disk images.
// A separate target directory avoids the parent Cargo build lock.
fn build_smoke(user: &std::path::Path) {
    for path in [
        "Cargo.toml",
        "Cargo.lock",
        "smoke/Cargo.toml",
        "smoke/build.rs",
        "smoke/src/hello.rs",
        "smoke/src/fault.rs",
        "smoke/src/wait.rs",
        "smoke/src/fork.rs",
        "smoke/src/kill.rs",
        "libc",
        "libgfx",
        "user.ld",
        "../user-abi",
        "../font",
    ] {
        println!("cargo:rerun-if-changed={}", user.join(path).display());
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("user");
    let script = user.join("user.ld").to_string_lossy().replace('\\', "/");
    let flags = [
        "-Crelocation-model=static",
        "-Ccode-model=small",
        "-Cpanic=abort",
        &format!("-Clink-arg=-T{script}"),
        "-Clink-arg=-z",
        "-Clink-arg=max-page-size=4096",
    ]
    .join("\x1f");
    let status = std::process::Command::new(std::env::var_os("CARGO").unwrap())
        .current_dir(user)
        .args([
            "build",
            "--offline",
            "--locked",
            "--release",
            "-j1",
            "-p",
            "snake-smoke",
            "--bin",
            "rust-hello",
            "--bin",
            "rust-fault",
            "--bin",
            "rust-wait",
            "--bin",
            "rust-fork",
            "--bin",
            "rust-kill",
            "--target",
            "x86_64-unknown-none",
            "--target-dir",
        ])
        .arg(out)
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env("CARGO_ENCODED_RUSTFLAGS", flags)
        .status()
        .expect("run Cargo for user programs");
    assert!(status.success(), "building Ring 3 Rust programs failed");
}
