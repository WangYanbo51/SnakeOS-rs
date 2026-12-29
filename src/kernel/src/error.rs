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
//!
//! Besides the static [`detail`](Error::detail) text, an error can carry a
//! short dynamic context (device address, LBA, path, cluster, ...) in a small
//! inline buffer, so the failing call site does not have to allocate and the
//! error stays `Copy`. [`Error::context`] appends `format_args!` output to
//! that buffer (truncated at a UTF-8 boundary when full); the buffer is
//! printed after the static detail (`detail: context`).

use core::fmt::{self, Write};

/// Maximum bytes of dynamic context carried inline by an [`Error`].
pub const CONTEXT_CAPACITY: usize = 64;

/// Coarse failure reason a caller may branch on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A required object is absent: table, device, capability, mapping,
    /// allocator, calibration clock, thread id.
    Missing,
    /// An intermediate path component is a regular file.
    NotDirectory,
    IsDirectory,
    ReadOnly,
    Denied,
    NoSpace,
    FileTooLarge,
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

/// Structured kernel error: a typed [`Kind`], human-readable static detail
/// and an optional inline dynamic context string.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Error {
    kind: Kind,
    detail: &'static str,
    ctx_len: u8,
    ctx: [u8; CONTEXT_CAPACITY],
}

impl Error {
    /// Build an error from an explicit kind and diagnostic text.
    pub const fn new(kind: Kind, detail: &'static str) -> Self {
        Self {
            kind,
            detail,
            ctx_len: 0,
            ctx: [0; CONTEXT_CAPACITY],
        }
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

    /// Attach dynamic diagnostic context (device address, LBA, path, ...).
    ///
    /// Multiple calls append `"; "` between segments. Text that does not fit
    /// in [`CONTEXT_CAPACITY`] bytes is truncated on a character boundary.
    pub fn context(mut self, args: fmt::Arguments<'_>) -> Self {
        let mut len = self.ctx_len as usize;
        if len > 0 {
            len = self.push_str(len, "; ");
        }
        let mut writer = ContextWriter {
            buf: &mut self.ctx,
            len,
        };
        // Infallible: `ContextWriter::write_str` truncates and returns `Ok`.
        let _ = writer.write_fmt(args);
        self.ctx_len = writer.len as u8;
        self
    }

    /// Attach a static or borrowed string as dynamic context.
    pub fn context_str(mut self, text: &str) -> Self {
        let len = self.ctx_len as usize;
        let len = if len > 0 {
            self.push_str(len, "; ")
        } else {
            len
        };
        let len = self.push_str(len, text);
        self.ctx_len = len as u8;
        self
    }

    fn push_str(&mut self, mut len: usize, text: &str) -> usize {
        for ch in text.chars() {
            let mut tmp = [0u8; 4];
            let encoded = ch.encode_utf8(&mut tmp);
            if len + encoded.len() > CONTEXT_CAPACITY {
                break;
            }
            self.ctx[len..len + encoded.len()].copy_from_slice(encoded.as_bytes());
            len += encoded.len();
        }
        len
    }

    /// Dynamic context attached with [`Error::context`], or `""`.
    pub fn context_text(&self) -> &str {
        let len = self.ctx_len as usize;
        // Only whole UTF-8 characters are ever appended, so this is valid.
        core::str::from_utf8(&self.ctx[..len]).unwrap_or("")
    }
}

/// `fmt::Write` adapter that appends into the error's inline context buffer
/// and silently truncates once the buffer is full.
struct ContextWriter<'a> {
    buf: &'a mut [u8; CONTEXT_CAPACITY],
    len: usize,
}

impl fmt::Write for ContextWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for ch in s.chars() {
            let mut tmp = [0u8; 4];
            let encoded = ch.encode_utf8(&mut tmp);
            if self.len + encoded.len() > CONTEXT_CAPACITY {
                break;
            }
            self.buf[self.len..self.len + encoded.len()].copy_from_slice(encoded.as_bytes());
            self.len += encoded.len();
        }
        Ok(())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.detail())?;
        if self.ctx_len > 0 {
            write!(f, ": {}", self.context_text())?;
        }
        Ok(())
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ctx_len > 0 {
            write!(
                f,
                "{:?}({:?}, {:?})",
                self.kind,
                self.detail,
                self.context_text()
            )
        } else {
            write!(f, "{:?}({:?})", self.kind, self.detail)
        }
    }
}

/// Kernel result alias: `Result<T>` means `Result<T, Error>`.
pub type Result<T> = core::result::Result<T, Error>;

/// Mark a result as deliberately discarded on a best-effort path (cleanup,
/// rollback, optional diagnostics).
///
/// Unlike `let _ = ...`, calling `best_effort(...)` states that the failure
/// is understood and carries no actionable signal. Every other discarded
/// result should be handled or turned into an error with context.
#[inline]
pub fn best_effort<T>(_result: Result<T>) {}
