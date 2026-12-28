//! User address-space layout, initial stack layout and hard resource limits.
//!
//! The user address space lives in the lower half, entirely inside PML4 entry
//! 0 (the first 512 GiB). The kernel keeps its higher-half mapping in PML4
//! entries 256..511 with supervisor-only permissions; a per-process address
//! space is a fresh PML4 with the kernel entries copied and `PML4[0]` owned by
//! the process.
//!
//! ```text
//! 0x0000_0000_0000_0000  unmapped (NULL page, never mapped)
//! 0x0000_0000_0040_0000  USER_BASE          ELF image (ET_EXEC, non-PIE)
//!   ...                  heap (brk)          grows up from end of image
//! 0x0000_0000_1000_0000  USER_BRK_LIMIT / USER_MMAP_BASE
//!   ...                  mmap window         [USER_MMAP_BASE, USER_MMAP_TOP)
//! 0x0000_0000_4000_0000  USER_MMAP_TOP
//!   ...                  (unmapped guard gap)
//! 0x0000_0000_7FFE_E000  USER_STACK_GUARD_BASE  (one non-present page)
//! 0x0000_0000_7FFE_F000  USER_STACK_BASE        64 KiB stack (grows down)
//! 0x0000_0000_7FFF_F000  USER_STACK_TOP
//!   ...                  (unmapped)
//! 0x0000_0000_8000_0000  USER_LIMIT         end of user space (2 GiB)
//! ```
//!
//! Nothing here is a mapping by itself: the kernel builds `AddressSpace` on top of
//! these constants, and the ELF loader (stage 8) rejects images that would leave
//! the `[USER_BASE, USER_BRK_LIMIT)` window (after merging segment
//! permissions page by page, no user page may be writable and executable at
//! the same time).
//!
//! ## Initial user stack
//!
//! At process entry `rsp` is 16-byte aligned and points at (all entries are
//! 64-bit words):
//!
//! ```text
//! [rsp + 0]                    argc
//! [rsp + 8 .. +8*argc]         argv[0..argc]   (user pointers, NUL-terminated strings)
//! [rsp + 8 + 8*argc]           NULL            (argv terminator, written by the kernel)
//! [rsp + 16 + 8*argc]          envp[0..envc], then NULL (legacy exec: envc=0)
//! [rsp + 24 + 8*(argc+envc)]          auxv pairs: (AT_PAGESZ, PAGE_SIZE),
//!                              (AT_ENTRY, entry), (AT_ABI_VERSION, USER_ABI_VERSION),
//!                              (AT_NULL, 0)
//! ```
//!
//! The argument strings and the argv array live higher on the same stack
//! (the kernel copies them there before entering the image). `MAX_ARGS`
//! counts the trailing NULL slot the kernel writes, so the number of real
//! arguments `argc` must satisfy `argc < MAX_ARGS` (`argc >= MAX_ARGS`
//! returns `E2BIG`); the total string bytes including NUL terminators must
//! not exceed `MAX_ARG_BYTES` (otherwise `SYS_EXEC` returns `E2BIG`).
//!
//! Entry alignment note: `rsp` is 16-byte aligned (`rsp % 16 == 0`) for the
//! psABI `_start` entry contract, which is not the SysV `rsp % 16 == 8` seen by
//! a normal Rust function after `call`. `e_entry` must point to a short
//! assembly trampoline (such as `snake_user_libc::entry!`) rather than a plain
//! `extern "C"` Rust function body (see `docs/abi/arch/x86_64.md`).

/// Architectural page size (global prerequisite G2).
pub const PAGE_SIZE: u64 = 4096;

/// Lowest user virtual address (base of the ELF image for non-PIE `ET_EXEC`).
pub const USER_BASE: u64 = 0x0000_0000_0040_0000;

/// Ceiling for the program image + `brk` heap (exclusive).
pub const USER_BRK_LIMIT: u64 = 0x0000_0000_1000_0000;

/// Base of the `mmap` window (exclusive end of the brk window).
pub const USER_MMAP_BASE: u64 = USER_BRK_LIMIT;

/// End of the `mmap` window (exclusive).
pub const USER_MMAP_TOP: u64 = 0x0000_0000_4000_0000;

/// Top of the initial user stack (exclusive; first pushed word is at
/// `USER_STACK_TOP - 8`).
pub const USER_STACK_TOP: u64 = 0x0000_0000_7FFF_F000;

/// Size of the initial user stack.
pub const USER_STACK_SIZE: u64 = 64 * 1024;

/// Size of the non-present guard page below the user stack.
pub const USER_STACK_GUARD: u64 = PAGE_SIZE;

/// Lowest mapped address of the user stack (`USER_STACK_TOP - USER_STACK_SIZE`).
/// Written as a literal so host fixture checks can parse it; the compile-time
/// assertions below tie it to `USER_STACK_TOP`/`USER_STACK_SIZE`.
pub const USER_STACK_BASE: u64 = 0x0000_0000_7FFE_F000;

/// Lowest address of the stack guard page (`USER_STACK_BASE - USER_STACK_GUARD`).
pub const USER_STACK_GUARD_BASE: u64 = 0x0000_0000_7FFE_E000;

/// End of the user address space (exclusive). Everything below this lies in
/// PML4 entry 0; the kernel never maps user-accessible pages at or above it.
pub const USER_LIMIT: u64 = 0x0000_0000_8000_0000;

/// Alignment of the user stack pointer at process entry (System V-like:
/// `rsp % 16 == 0` right before the entry point executes).
pub const USER_STACK_ALIGN: u64 = 16;

// ---------------------------------------------------------------------------
// Auxiliary vector (auxv) types for the initial stack
// ---------------------------------------------------------------------------

/// End of the auxiliary vector.
pub const AT_NULL: u64 = 0;
/// Page size (`PAGE_SIZE`).
pub const AT_PAGESZ: u64 = 6;
/// Entry point of the program.
pub const AT_ENTRY: u64 = 9;
/// SnakeOS-specific auxv key for the ABI version. The paired value is
/// [`crate::USER_ABI_VERSION`] (currently `1`); `0x534E_0001` ("SN" + tag 1)
/// is the key itself, chosen inside the OS-specific auxv tag space, not a
/// standard `AT_*` type and not the version value.
pub const AT_ABI_VERSION: u64 = 0x534E_0001;

// ---------------------------------------------------------------------------
// ELF ABI note (PT_NOTE segment of every user image)
// ---------------------------------------------------------------------------

/// Owner name of the SnakeOS ELF ABI note: `"SnakeOS\0"` (8 bytes including
/// the terminating NUL). The note is carried in a `PT_NOTE` segment of every
/// user image (the linker script emits it and `tools/mkuser.py` validates it).
pub const ABI_NOTE_NAME: [u8; 8] = *b"SnakeOS\0";
/// Type of the SnakeOS ELF ABI note (`NT_SNAKEOS_ABI`). The note descriptor
/// is the little-endian `u32` [`crate::USER_ABI_VERSION`]; `SYS_EXEC`
/// rejects images whose note is missing or differs with `-ENOEXEC`.
pub const ABI_NOTE_TYPE: u32 = 1;

// ---------------------------------------------------------------------------
// Hard resource limits
// ---------------------------------------------------------------------------

/// Maximum path length in bytes (the `path_len` argument of path syscalls
/// excludes any trailing NUL). Shared with `snake-logic::path::MAX_PATH_LEN`.
pub const MAX_PATH: usize = 1024;
/// Maximum UTF-8 bytes per directory component, excluding separators.
pub const MAX_NAME: usize = 255;

/// Maximum `argv` entries **including** the trailing NULL slot the kernel
/// adds. The `argc` passed to `SYS_EXEC` excludes that slot, so it must be
/// `< MAX_ARGS`; `argc >= MAX_ARGS` returns `E2BIG`. The kernel therefore
/// writes `argc + 1` pointer slots (`MAX_ARGS` at most).
pub const MAX_ARGS: usize = 16;

/// Maximum total bytes of `argv` strings including NUL terminators.
pub const MAX_ARG_BYTES: usize = 4096;

/// Maximum open file descriptors per process (0, 1, 2 are console/pipe ends).
pub const MAX_FDS: usize = 32;
pub const MAX_THREADS: usize = 16;
pub const MAX_RANDOM_BYTES: usize = 256;

/// Maximum live processes (kernel threads are not counted).
pub const MAX_PROCS: usize = 32;

/// Capacity of one anonymous pipe in bytes.
pub const PIPE_CAPACITY: usize = 4096;
pub const CHANNEL_MESSAGE_MAX: usize = 512;
pub const CHANNEL_DEPTH: usize = 8;
pub const SHM_MAX_BYTES: u64 = 65536;

/// Largest user image file footprint (sum of `PT_LOAD` `p_filesz` bytes).
/// See `docs/abi/arch/x86_64.md`.
pub const MAX_USER_IMAGE: u64 = 16 * 1024 * 1024;

/// Largest sum of page-rounded `PT_LOAD` `p_memsz` sizes (in pages), bounding
/// mapped image pages including BSS (2048 pages = 8 MiB).
/// See `docs/abi/arch/x86_64.md`.
pub const MAX_USER_VM_PAGES: u64 = 2048;

// ---------------------------------------------------------------------------
// ramfs (/tmp) limits — enforced by the kernel ramfs backend (stage 9)
// ---------------------------------------------------------------------------

/// Total data bytes all ramfs files may hold (2 MiB).
pub const RAMFS_TOTAL_BYTES: usize = 2 * 1024 * 1024;
/// Maximum size of one ramfs file (512 KiB).
pub const RAMFS_MAX_FILE_BYTES: usize = 512 * 1024;
/// Maximum number of ramfs entries (files + directories).
pub const RAMFS_MAX_FILES: usize = 64;

const _: () = {
    assert!(PAGE_SIZE == 4096);
    assert!(USER_BASE.is_multiple_of(PAGE_SIZE));
    assert!(USER_BASE < USER_BRK_LIMIT);
    assert!(USER_BRK_LIMIT == USER_MMAP_BASE);
    assert!(USER_MMAP_BASE < USER_MMAP_TOP);
    assert!(USER_MMAP_TOP < USER_STACK_GUARD_BASE);
    assert!(USER_STACK_GUARD_BASE.is_multiple_of(PAGE_SIZE));
    assert!(USER_STACK_BASE == USER_STACK_TOP - USER_STACK_SIZE);
    assert!(USER_STACK_GUARD_BASE == USER_STACK_BASE - USER_STACK_GUARD);
    assert!(USER_STACK_BASE == USER_STACK_GUARD_BASE + USER_STACK_GUARD);
    assert!(USER_STACK_SIZE.is_multiple_of(PAGE_SIZE));
    assert!(USER_STACK_TOP.is_multiple_of(PAGE_SIZE));
    assert!(USER_STACK_TOP < USER_LIMIT);
    // The whole user space must stay inside PML4 entry 0 (512 GiB).
    assert!(USER_LIMIT <= 0x0000_0080_0000_0000);
    // Limits must be usable and bounded.
    assert!(MAX_PATH >= 64 && MAX_PATH <= 4096);
    assert!(MAX_ARGS >= 4);
    assert!(MAX_ARG_BYTES >= 256 && MAX_ARG_BYTES <= 64 * 1024);
    assert!(MAX_FDS >= 8);
    assert!(MAX_PROCS >= 8);
    assert!(PIPE_CAPACITY >= PAGE_SIZE as usize);
    assert!(MAX_USER_IMAGE >= 64 * 1024);
    assert!(MAX_USER_VM_PAGES >= 64 && MAX_USER_VM_PAGES <= 65_536);
    // ramfs limits: positive, self-consistent and small enough that a full
    // /tmp cannot exhaust the kernel heap.
    assert!(RAMFS_TOTAL_BYTES >= 64 * 1024 && RAMFS_TOTAL_BYTES <= 16 * 1024 * 1024);
    assert!(RAMFS_MAX_FILE_BYTES > 0 && RAMFS_MAX_FILE_BYTES <= RAMFS_TOTAL_BYTES);
    assert!(RAMFS_MAX_FILES >= 8 && RAMFS_MAX_FILES <= 1024);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_are_ordered_and_disjoint() {
        assert!(USER_BASE < USER_BRK_LIMIT);
        assert!(USER_MMAP_BASE >= USER_BRK_LIMIT);
        assert!(USER_MMAP_TOP <= USER_STACK_GUARD_BASE);
        assert!(USER_STACK_GUARD_BASE < USER_STACK_BASE);
        assert!(USER_STACK_BASE < USER_STACK_TOP);
        assert!(USER_STACK_TOP <= USER_LIMIT);
    }

    #[test]
    fn stack_geometry_is_page_aligned() {
        assert_eq!(USER_STACK_TOP - USER_STACK_BASE, USER_STACK_SIZE);
        assert_eq!(USER_STACK_BASE - USER_STACK_GUARD_BASE, PAGE_SIZE);
        assert_eq!(USER_STACK_SIZE / PAGE_SIZE, 16);
        assert_eq!(USER_STACK_TOP % PAGE_SIZE, 0);
        assert_eq!(USER_STACK_ALIGN, 16);
    }

    #[test]
    fn user_space_fits_in_pml4_entry_zero() {
        assert!(USER_LIMIT <= 0x0000_0080_0000_0000);
        assert_eq!(USER_BASE, 0x40_0000);
    }

    /// Frozen ABI values: changing any constant is an ABI break. Locks the
    /// exact stack/guard addresses so the module diagram cannot drift again.
    #[test]
    fn layout_values_are_frozen() {
        assert_eq!(
            (PAGE_SIZE, USER_BASE, USER_BRK_LIMIT),
            (4096, 0x40_0000, 0x1000_0000)
        );
        assert_eq!(
            (USER_MMAP_BASE, USER_MMAP_TOP, USER_LIMIT),
            (0x1000_0000, 0x4000_0000, 0x8000_0000)
        );
        assert_eq!(
            (USER_STACK_TOP, USER_STACK_SIZE, USER_STACK_GUARD),
            (0x7FFF_F000, 64 * 1024, 4096)
        );
        assert_eq!(
            (USER_STACK_BASE, USER_STACK_GUARD_BASE, USER_STACK_ALIGN),
            (0x7FFE_F000, 0x7FFE_E000, 16)
        );
        assert_eq!(
            (AT_NULL, AT_PAGESZ, AT_ENTRY, AT_ABI_VERSION),
            (0, 6, 9, 0x534E_0001)
        );
        assert_eq!(ABI_NOTE_NAME, *b"SnakeOS\0");
        assert_eq!(ABI_NOTE_TYPE, 1);
        assert_eq!(
            (MAX_PATH, MAX_ARGS, MAX_ARG_BYTES, MAX_FDS, MAX_PROCS),
            (1024, 16, 4096, 32, 32)
        );
        assert_eq!((PIPE_CAPACITY, MAX_USER_IMAGE), (4096, 16 * 1024 * 1024));
        assert_eq!(MAX_USER_VM_PAGES, 2048);
        assert_eq!(
            (RAMFS_TOTAL_BYTES, RAMFS_MAX_FILE_BYTES, RAMFS_MAX_FILES),
            (2 * 1024 * 1024, 512 * 1024, 64)
        );
    }
}
