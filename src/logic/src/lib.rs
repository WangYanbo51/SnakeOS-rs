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
//! - [`input`]: hardware-independent key/event/LED types,
//! - [`ps2`]: PS/2 set-1 keyboard and 3-byte mouse packet decoders,
//! - [`hid`]: HID report descriptor parser and boot/generic report decoders,
//! - [`iso9660`]: PVD and directory record parsing for the UEFI loader,
//! - [`initramfs`]: uncompressed cpio `newc` initramfs archive parser,
//! - [`elf`]: the loader's ELF64 `ET_EXEC` contract.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod console;
pub mod elf;
pub mod fat;
pub mod hid;
pub mod initramfs;
pub mod input;
pub mod iso9660;
pub mod partition;
pub mod path;
pub mod process;
pub mod ps2;
pub mod stack;
pub mod vma;
