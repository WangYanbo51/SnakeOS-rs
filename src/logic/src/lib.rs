//! Host-testable pure logic shared by the kernel, the UEFI loader and the
//! BIOS stage 2.
//!
//! Every module works on plain byte slices and `alloc` types with no hardware
//! access and no kernel services, so `cargo test -p snake-logic` runs the same
//! algorithms on the host in well under a second while the kernel and loader
//! reuse them unchanged:
//!
//! - [`path`]: VFS path normalization and parent/name splitting,
//! - [`fat`]: FAT32 8.3 short-name encoding/decoding and directory entries,
//! - [`partition`]: MBR/GPT header and entry parsing, CRC-32,
//! - [`hid`]: HID report descriptor parser (keyboard/pointer layouts),
//! - [`iso9660`]: PVD and directory record parsing for the UEFI loader,
//! - [`elf`]: the loader's ELF64 `ET_EXEC` contract.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod elf;
pub mod fat;
pub mod hid;
pub mod iso9660;
pub mod partition;
pub mod path;
