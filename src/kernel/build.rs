//! Linker script selection for the kernel binary.
//!
//! The other target flags (`code-model=large`, `no-redzone=y`,
//! `relocation-model=static`, `panic=abort`, `max-page-size=4096`) live in
//! the repository `.cargo/config.toml`. The `-T` linker script is emitted
//! here, package-scoped, because cargo concatenates `target.<triple>.rustflags`
//! from parent and child config files: keeping `-Tsrc/kernel/linker.ld` in the
//! root config would also be passed to the independent `src/user` workspace
//! (which targets the same `x86_64-unknown-none` triple and links with
//! `src/user/user.ld`).

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let script = manifest.join("linker.ld");
    println!("cargo:rerun-if-changed={}", script.display());
    let script = script.display().to_string().replace('\\', "/");
    println!("cargo:rustc-link-arg=-T{script}");
}
