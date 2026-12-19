fn main() {
    println!("cargo:rerun-if-changed=linker.ld");
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap().replace('\\', "/");
    // rustc invokes rust-lld for x86_64-unknown-none; pass the linker script
    // and ask for 4 KiB max page alignment so segment p_vaddr/p_offset stay
    // page-congruent for the loader's validation.
    println!("cargo:rustc-link-arg=-T{dir}/linker.ld");
    println!("cargo:rustc-link-arg=-z");
    println!("cargo:rustc-link-arg=max-page-size=4096");
}
