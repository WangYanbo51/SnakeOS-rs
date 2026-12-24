//! Process exit status encoding shared by `SYS_EXIT` / `SYS_WAIT`.
//!
//! `SYS_WAIT(pid, *mut i32)` writes an `i32` status. SnakeOS does not mimic
//! POSIX `WIFEXITED` bit packing; the encoding is:
//!
//! | value           | meaning                                         |
//! |-----------------|-------------------------------------------------|
//! | `0x00..=0xFF`   | normal exit, code = value (`SYS_EXIT(code)`)    |
//! | `0x100`         | terminated by `SYS_KILL`                        |
//! | `0x200..=0x21F` | terminated by a CPU exception, vector = low byte (0..=31) |
//!
//! `SYS_EXIT` uses the low 8 bits of its argument. A process terminated by a
//! ring-3 fault is reported as faulted with the x86-64 exception vector
//! (e.g. 0 = #DE, 6 = #UD, 13 = #GP, 14 = #PF). The helpers are `const fn` so
//! the kernel and user programs share one interpretation.
//!
//! Use [`decode`] for exhaustive classification ([`ExitStatus::Other`] covers
//! every value outside the three ranges above, including negatives); the
//! `is_*` predicates are exact aliases of `decode` so they never overlap.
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

/// Maximum exception vector encoded by [`faulted`] (x86-64 vectors 0..=31).
const MAX_FAULT_VECTOR: u8 = 31;

/// Status for a process terminated by exception `vector` (0..=31).
///
/// Panics if `vector > 31` (so no value outside `0x200..=0x21F` is ever
/// produced by this constructor).
pub const fn faulted(vector: u8) -> i32 {
    assert!(vector <= MAX_FAULT_VECTOR);
    EXIT_FAULTED | (vector as i32)
}

/// Exhaustive classification of an exit status (see `docs/abi/structs.md`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExitStatus {
    /// Normal exit with the given 8-bit code.
    Exited(u8),
    /// Terminated by `SYS_KILL`.
    Killed,
    /// Terminated by exception vector (0..=31).
    Faulted(u8),
    /// Any other (non-standard) raw status value.
    Other(i32),
}

/// Decode an exit status without overlap between categories.
pub const fn decode(status: i32) -> ExitStatus {
    match status {
        0x00..=0xFF => ExitStatus::Exited(status as u8),
        EXIT_KILLED => ExitStatus::Killed,
        0x200..=0x21F => ExitStatus::Faulted((status & EXIT_CODE_MASK) as u8),
        _ => ExitStatus::Other(status),
    }
}

/// True when the status is a normal exit (`SYS_EXIT`, `0x00..=0xFF`).
pub const fn is_exited(status: i32) -> bool {
    matches!(decode(status), ExitStatus::Exited(_))
}

/// Exit code of a normal exit, `None` for killed/faulted/other statuses.
pub const fn exit_code(status: i32) -> Option<i32> {
    match decode(status) {
        ExitStatus::Exited(code) => Some(code as i32),
        _ => None,
    }
}

/// True when the process was terminated by `SYS_KILL` (`0x100` only).
pub const fn is_killed(status: i32) -> bool {
    matches!(decode(status), ExitStatus::Killed)
}

/// True when the process was terminated by an exception (`0x200..=0x21F`).
pub const fn is_faulted(status: i32) -> bool {
    matches!(decode(status), ExitStatus::Faulted(_))
}

/// Exception vector (0..=31) of a faulted status, `None` otherwise.
pub const fn fault_vector(status: i32) -> Option<u8> {
    match decode(status) {
        ExitStatus::Faulted(v) => Some(v),
        _ => None,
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

    #[test]
    fn decode_is_exhaustive_and_non_overlapping() {
        assert_eq!(decode(0x00), ExitStatus::Exited(0));
        assert_eq!(decode(0xFF), ExitStatus::Exited(255));
        assert_eq!(decode(0x100), ExitStatus::Killed);
        assert_eq!(decode(0x101), ExitStatus::Other(0x101));
        assert!(!is_killed(0x101));
        assert!(!is_exited(0x101));
        assert!(!is_faulted(0x101));
        assert_eq!(decode(0x21F), ExitStatus::Faulted(31));
        assert_eq!(decode(0x220), ExitStatus::Other(0x220));
        assert!(!is_faulted(0x220));
        assert_eq!(decode(0x300), ExitStatus::Other(0x300));
        assert_eq!(decode(-1), ExitStatus::Other(-1));
        assert!(!is_exited(-1));
    }

    #[test]
    #[should_panic]
    fn faulted_rejects_vector_above_31() {
        let _ = faulted(32);
    }
}
