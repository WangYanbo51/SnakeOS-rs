//! Process exit status encoding shared by `SYS_EXIT` / `SYS_WAIT`.
//!
//! `SYS_WAIT(pid, *mut i32)` writes an `i32` status. SnakeOS does not mimic
//! POSIX `WIFEXITED` bit packing; the encoding is:
//!
//! | value           | meaning                                         |
//! |-----------------|-------------------------------------------------|
//! | `0x00..=0xFF`   | normal exit, code = value (`SYS_EXIT(code)`)    |
//! | `0x100`         | terminated by `SYS_KILL`                        |
//! | `0x200..=0x21F` | terminated by a CPU exception, low byte = vector |
//!
//! `SYS_EXIT` uses the low 8 bits of its argument. A process terminated by a
//! ring-3 fault is reported as faulted with the x86-64 exception vector
//! (e.g. 0 = #DE, 6 = #UD, 13 = #GP, 14 = #PF). The helpers are `const fn` so
//! the kernel and user programs share one interpretation.

/// Status written for a process terminated by `SYS_KILL`.
pub const EXIT_KILLED: i32 = 0x100;
/// Base status for a process terminated by a CPU exception.
pub const EXIT_FAULTED: i32 = 0x200;
/// Bits that select the status kind (normal / killed / faulted).
pub const EXIT_KIND_MASK: i32 = 0x300;
/// Low bits carrying the exit code or exception vector.
pub const EXIT_CODE_MASK: i32 = 0xFF;

/// Status for a normal exit with `code` (low 8 bits kept).
pub const fn exited(code: i32) -> i32 {
    code & EXIT_CODE_MASK
}

/// Status for a process terminated by `SYS_KILL`.
pub const fn killed() -> i32 {
    EXIT_KILLED
}

/// Status for a process terminated by exception `vector` (0..=31).
pub const fn faulted(vector: u8) -> i32 {
    EXIT_FAULTED | (vector as i32 & EXIT_CODE_MASK)
}

/// True when the status is a normal exit (`SYS_EXIT`).
pub const fn is_exited(status: i32) -> bool {
    (status & !EXIT_CODE_MASK) == 0
}

/// Exit code of a normal exit, `None` for killed/faulted statuses.
pub const fn exit_code(status: i32) -> Option<i32> {
    if is_exited(status) {
        Some(status & EXIT_CODE_MASK)
    } else {
        None
    }
}

/// True when the process was terminated by `SYS_KILL`.
pub const fn is_killed(status: i32) -> bool {
    (status & EXIT_KIND_MASK) == EXIT_KILLED
}

/// True when the process was terminated by a CPU exception.
pub const fn is_faulted(status: i32) -> bool {
    (status & EXIT_KIND_MASK) == EXIT_FAULTED
}

/// Exception vector of a faulted status, `None` for other statuses.
pub const fn fault_vector(status: i32) -> Option<u8> {
    if is_faulted(status) {
        Some((status & EXIT_CODE_MASK) as u8)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_exit_round_trip() {
        for code in [0, 1, 42, 127, 255] {
            let s = exited(code);
            assert!(is_exited(s));
            assert!(!is_killed(s));
            assert!(!is_faulted(s));
            assert_eq!(exit_code(s), Some(code));
            assert_eq!(fault_vector(s), None);
        }
        // SYS_EXIT keeps only the low 8 bits.
        assert_eq!(exited(0x1FF), 0xFF);
        assert_eq!(exit_code(exited(0x1FF)), Some(0xFF));
    }

    #[test]
    fn killed_and_faulted_are_distinct() {
        let k = killed();
        assert!(is_killed(k));
        assert!(!is_exited(k));
        assert!(!is_faulted(k));
        assert_eq!(exit_code(k), None);
        assert_eq!(fault_vector(k), None);

        for vector in [0u8, 6, 13, 14, 31] {
            let f = faulted(vector);
            assert!(is_faulted(f));
            assert!(!is_exited(f));
            assert!(!is_killed(f));
            assert_eq!(exit_code(f), None);
            assert_eq!(fault_vector(f), Some(vector));
        }
    }

    #[test]
    fn status_encoding_is_frozen() {
        assert_eq!(EXIT_KILLED, 0x100);
        assert_eq!(EXIT_FAULTED, 0x200);
        assert_eq!(EXIT_KIND_MASK, 0x300);
        assert_eq!(EXIT_CODE_MASK, 0xFF);
        assert_eq!(killed(), 0x100);
        assert_eq!(faulted(14), 0x20E);
        assert_eq!(faulted(0), 0x200);
    }
}
