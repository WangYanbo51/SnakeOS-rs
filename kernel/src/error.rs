//! Typed kernel errors.
//!
//! Every fallible kernel API returns [`Result<T>`] (`Result<T, Error>`).
//! Callers that need to branch on the *reason* an operation failed match on
//! [`Error::kind`]; the detail text is diagnostic context for logs and must
//! not be parsed or compared by control flow.
//!
//! Kinds are deliberately coarse and stable: "is it missing, corrupt, or
//! unsupported?" is answerable by type, while the exact detail stays free to
//! be reworded.

use core::fmt;

/// Coarse failure reason a caller may branch on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A required object is absent: table, device, capability, mapping,
    /// allocator, calibration clock, thread id.
    Missing,
    /// Something exists but is malformed, inconsistent or failed a check.
    Corrupt,
    /// Valid input or hardware that this kernel/device does not support.
    Unsupported,
    /// Invalid argument or API misuse (zero length, unaligned, self-join...).
    Invalid,
    /// A pool, allocator, vector space or address window is exhausted.
    Exhausted,
    /// An operation exceeded its time budget or made no progress.
    Timeout,
    /// Conflicting state: already registered, already detached, busy, wrong
    /// ownership or lifecycle state.
    Conflict,
    /// Hardware did not behave as the contract requires (bad ID, no ticks,
    /// failed readback/restore, unexpected interrupt count).
    Hardware,
    /// An internal invariant was violated.
    Internal,
}

/// Structured kernel error: a typed [`Kind`] plus human-readable detail.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Error {
    kind: Kind,
    detail: &'static str,
}

impl Error {
    /// Build an error from an explicit kind and diagnostic text.
    pub const fn new(kind: Kind, detail: &'static str) -> Self {
        Self { kind, detail }
    }

    /// Required object is absent.
    pub const fn missing(detail: &'static str) -> Self {
        Self::new(Kind::Missing, detail)
    }

    /// Object is present but malformed or failed a consistency check.
    pub const fn corrupt(detail: &'static str) -> Self {
        Self::new(Kind::Corrupt, detail)
    }

    /// Valid input/hardware is not supported.
    pub const fn unsupported(detail: &'static str) -> Self {
        Self::new(Kind::Unsupported, detail)
    }

    /// Invalid argument or API misuse.
    pub const fn invalid(detail: &'static str) -> Self {
        Self::new(Kind::Invalid, detail)
    }

    /// Pool, allocator or address space exhausted.
    pub const fn exhausted(detail: &'static str) -> Self {
        Self::new(Kind::Exhausted, detail)
    }

    /// Operation timed out or made no progress.
    pub const fn timeout(detail: &'static str) -> Self {
        Self::new(Kind::Timeout, detail)
    }

    /// Conflicting state (duplicate, already done, busy).
    pub const fn conflict(detail: &'static str) -> Self {
        Self::new(Kind::Conflict, detail)
    }

    /// Hardware did not behave as required.
    pub const fn hardware(detail: &'static str) -> Self {
        Self::new(Kind::Hardware, detail)
    }

    /// Internal invariant violated.
    pub const fn internal(detail: &'static str) -> Self {
        Self::new(Kind::Internal, detail)
    }

    /// The coarse reason callers are allowed to branch on.
    pub const fn kind(self) -> Kind {
        self.kind
    }

    /// Human-readable diagnostic text (for logs, not control flow).
    pub const fn detail(self) -> &'static str {
        self.detail
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.detail())
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}({:?})", self.kind, self.detail)
    }
}

/// Kernel result alias: `Result<T>` means `Result<T, Error>`.
pub type Result<T> = core::result::Result<T, Error>;
