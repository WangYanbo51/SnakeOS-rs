// Cargo does not track files referenced only by linker flags.
fn main() {
    println!("cargo:rerun-if-changed=../user.ld");
}
