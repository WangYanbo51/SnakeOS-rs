//! User address-space layout and hard resource limits.
//!
//! The user address space lives in the lower half, entirely inside PML4 entry
//! 0 (the first 512 GiB). The kernel keeps its higher-half mapping in PML4
//! entries 256..511 with supervisor-only permissions; a per-process address
//! space is a fresh PML4 with the kernel entries copied and PML4[0] owned by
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
//! 0x0000_0000_7FFE_F000  USER_STACK_GUARD_PAGE  (one non-present page)
//! 0x0000_0000_7FFF_0000  USER_STACK_BASE
//!   ...                  64 KiB stack (grows down)
//! 0x0000_0000_7FFF_F000  USER_STACK_TOP
//!   ...                  (unmapped)
//! 0x0000_0000_8000_0000  USER_LIMIT         end of user space (2 GiB)
//! ```
//!
//! Nothing here is a mapping by itself: `7a` builds `AddressSpace` on top of
//! these constants, and the ELF loader (`7d`) rejects images that would leave
//! the `[USER_BASE, USER_BRK_LIMIT)` window.

/// Architectural page size (4 KiB, global prerequisite G2).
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
pub const USER_STACK_BASE: u64 = USER_STACK_TOP - USER_STACK_SIZE;

/// Lowest address of the stack guard page (`USER_STACK_BASE - USER_STACK_GUARD`).
pub const USER_STACK_GUARD_BASE: u64 = USER_STACK_BASE - USER_STACK_GUARD;

/// End of the user address space (exclusive). Everything below this lies in
/// PML4 entry 0; the kernel never maps user-accessible pages at or above it.
pub const USER_LIMIT: u64 = 0x0000_0000_8000_0000;

/// Alignment of the user stack pointer at process entry (System V-like:
/// `rsp % 16 == 0` right before the entry point executes).
pub const USER_STACK_ALIGN: u64 = 16;

/// Maximum path length in bytes, excluding the NUL terminator.
pub const MAX_PATH: usize = 256;

/// Maximum `argv` entries (including the trailing NULL slot the kernel adds).
pub const MAX_ARGS: usize = 16;

/// Maximum open file descriptors per process (0, 1, 2 are console/pipe ends).
pub const MAX_FDS: usize = 32;

/// Maximum live processes (kernel threads are not counted).
pub const MAX_PROCS: usize = 32;

/// Capacity of one anonymous pipe in bytes.
pub const PIPE_CAPACITY: usize = 4096;

/// Largest user image (sum of `PT_LOAD` file sizes) the loader accepts.
pub const MAX_USER_IMAGE: u64 = 16 * 1024 * 1024;

const _: () = {
    assert!(PAGE_SIZE == 4096);
    assert!(USER_BASE.is_multiple_of(PAGE_SIZE));
    assert!(USER_BASE < USER_BRK_LIMIT);
    assert!(USER_BRK_LIMIT == USER_MMAP_BASE);
    assert!(USER_MMAP_BASE < USER_MMAP_TOP);
    assert!(USER_MMAP_TOP < USER_STACK_GUARD_BASE);
    assert!(USER_STACK_GUARD_BASE.is_multiple_of(PAGE_SIZE));
    assert!(USER_STACK_BASE == USER_STACK_GUARD_BASE + USER_STACK_GUARD);
    assert!(USER_STACK_SIZE.is_multiple_of(PAGE_SIZE));
    assert!(USER_STACK_TOP.is_multiple_of(PAGE_SIZE));
    assert!(USER_STACK_TOP < USER_LIMIT);
    // The whole user space must stay inside PML4 entry 0 (512 GiB).
    assert!(USER_LIMIT <= 0x0000_0080_0000_0000);
    // Limits must be usable and bounded.
    assert!(MAX_PATH >= 64 && MAX_PATH <= 4096);
    assert!(MAX_ARGS >= 4);
    assert!(MAX_FDS >= 8);
    assert!(MAX_PROCS >= 8);
    assert!(PIPE_CAPACITY >= PAGE_SIZE as usize);
    assert!(MAX_USER_IMAGE >= 64 * 1024);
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
}
