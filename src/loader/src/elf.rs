//! Minimal, defensive ELF64 loader for the SnakeOS kernel.
//!
//! Design contract (enforced here, not assumed):
//! - The kernel must be a **fixed-address `ET_EXEC`** in the higher half:
//!   `p_vaddr == p_paddr + PHYS_MAP_BASE` with `p_paddr` starting at
//!   [`KERNEL_BASE`]. No PIE, no interpreter, no dynamic section, hence
//!   **no runtime relocations**. This is what makes loading 30 lines
//!   instead of a relocation engine.
//! - Every read is bounds-checked against the actual file length. Integer
//!   arithmetic uses checked/wrapping ops so a corrupt file can only produce
//!   an `Err`, never a panic (the loader runs before exit, but a panic there
//!   would leave the machine in firmware UI) or an out-of-bounds copy.
//! - Segments must not overlap and the entry point must land inside a
//!   `PT_LOAD` segment.

pub use snake_logic::elf::{parse, ElfError};
