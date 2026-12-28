//! A process-owned, bounded environment. Entries include a trailing NUL.
use crate::{
    errno::{E2BIG, EINVAL},
    layout::{MAX_ARGS, MAX_ARG_BYTES},
    Errno,
};

pub struct Environment {
    bytes: [u8; MAX_ARG_BYTES],
    len: usize,
}
impl Environment {
    pub const EMPTY: Self = Self {
        bytes: [0; MAX_ARG_BYTES],
        len: 0,
    };

    /// # Safety
    /// Pass the original ELF entry stack, before its contents are modified.
    pub unsafe fn from_stack(stack: *const u8) -> Result<Self, Errno> {
        let mut env = Self::EMPTY;
        let words = stack.cast::<usize>();
        // SAFETY: argc, argv, NULL, envp and NULL are guaranteed by the loader.
        let mut slot = unsafe { words.add(words.read() + 2) };
        while unsafe { slot.read() } != 0 {
            let entry = unsafe { core::ffi::CStr::from_ptr(slot.read() as *const _) }.to_bytes();
            env.assign(entry)?;
            slot = unsafe { slot.add(1) };
        }
        Ok(env)
    }
    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        self.bytes[..self.len]
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
    }
    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        self.iter()
            .find_map(|e| e.strip_prefix(key)?.strip_prefix(b"="))
    }
    pub fn assign(&mut self, entry: &[u8]) -> Result<(), Errno> {
        let i = entry.iter().position(|&b| b == b'=').ok_or(EINVAL)?;
        self.set(&entry[..i], &entry[i + 1..])
    }
    fn check(key: &[u8]) -> Result<(), Errno> {
        if key.is_empty() || key.contains(&0) || key.contains(&b'=') {
            Err(EINVAL)
        } else {
            Ok(())
        }
    }
    pub fn unset(&mut self, key: &[u8]) -> Result<(), Errno> {
        Self::check(key)?;
        let mut start = 0;
        for e in self.iter() {
            if e.strip_prefix(key).is_some_and(|s| s.starts_with(b"=")) {
                break;
            }
            start += e.len() + 1;
        }
        if start < self.len {
            let end = start
                + self.bytes[start..self.len]
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap()
                + 1;
            self.bytes.copy_within(end..self.len, start);
            self.len -= end - start;
        }
        Ok(())
    }
    pub fn set(&mut self, key: &[u8], value: &[u8]) -> Result<(), Errno> {
        Self::check(key)?;
        if value.contains(&0) {
            return Err(EINVAL);
        }
        let old = self.get(key);
        if old.is_none() && self.iter().count() >= MAX_ARGS - 1 {
            return Err(E2BIG);
        }
        let kept = self.len - old.map_or(0, |v| key.len() + v.len() + 2);
        if key.len() + value.len() + 2 > MAX_ARG_BYTES - kept {
            return Err(E2BIG);
        }
        self.unset(key)?;
        for s in [key, b"=", value, b"\0"] {
            self.bytes[self.len..self.len + s.len()].copy_from_slice(s);
            self.len += s.len();
        }
        Ok(())
    }
}
