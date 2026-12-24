//! Link layout arguments owned by the `snake-kernel` package (not by the
//! `x86_64-unknown-none` target triple in `.cargo/config.toml`).

use std::path::PathBuf;

fn main() {
    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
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
