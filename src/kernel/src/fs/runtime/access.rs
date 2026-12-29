//! All callers supply canonical absolute paths. Keep authorization and
//! the operation under the same mount mutex. Only tmp has mutable metadata.
use super::*;
use snake_user_abi::types::{UID_GUEST, UID_ROOT};

// The archive can also be mounted under /live or /initrd (disk ELF tests).
fn account_database(path: &str) -> bool {
    matches!(path, "/.accounts" | "/live/.accounts" | "/initrd/.accounts")
}

fn denied() -> Error {
    Error::new(Kind::Denied, "permission denied")
}

impl Permissions {
    fn require(self, uid: u32, bits: u32) -> Result<()> {
        // Each built-in account has a private primary group with the same ID.
        let shift = if uid == self.uid {
            6
        } else if uid == self.gid {
            3
        } else {
            0
        };
        if uid == UID_ROOT || (self.mode >> shift) & bits == bits {
            Ok(())
        } else {
            Err(denied())
        }
    }
}

impl Mounted {
    pub(super) fn attrs(&mut self, path: &str) -> Option<&mut Permissions> {
        let rel = path.strip_prefix("/tmp")?;
        if !rel.starts_with('/') {
            return None;
        }
        self.table.permissions(self.tmp, rel)
    }

    // Fixed mount roots and non-tmp directories are searchable by everyone.
    pub(super) fn search(&mut self, uid: u32, path: &str) -> Result<()> {
        if uid != UID_ROOT && account_database(path) {
            return Err(denied());
        }
        if uid != UID_ROOT && path.starts_with("/tmp/") {
            for (i, _) in path.match_indices('/').skip(2) {
                if let Some(p) = self.attrs(&path[..i]) {
                    p.require(uid, 1)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn parent_write(&mut self, uid: u32, path: &str) -> Result<()> {
        self.search(uid, path)?;
        if uid == UID_ROOT {
            return Ok(());
        }
        let (parent, _) = path.rsplit_once('/').ok_or_else(denied)?;
        self.attrs(parent).ok_or_else(denied)?.require(uid, 3)
    }

    pub(super) fn created(&mut self, uid: u32, path: &str) {
        if let Some(p) = self.attrs(path) {
            p.uid = uid;
            p.gid = uid;
        }
    }

    pub(super) fn check_open(&mut self, uid: u32, path: &str, flags: OpenFlags) -> Result<bool> {
        self.search(uid, path)?;
        if let Some(p) = self.attrs(path) {
            p.require(
                uid,
                (u32::from(flags.read) << 2) | (u32::from(flags.write || flags.truncate) << 1),
            )?;
            return Ok(false);
        }
        if flags.create {
            self.parent_write(uid, path)?;
        } else if uid != UID_ROOT && (flags.write || flags.truncate) {
            return Err(denied());
        }
        Ok(flags.create)
    }

    pub(super) fn directory(&mut self, uid: u32, path: &str, bits: u32) -> Result<()> {
        self.search(uid, path)?;
        if let Some(p) = self.attrs(path) {
            p.require(uid, bits)?;
        }
        Ok(())
    }

    pub(super) fn access_info(&mut self, path: &str, info: FileStat) -> Permissions {
        if let Some(p) = self.attrs(path) {
            return *p;
        }
        if account_database(path) {
            return Permissions::root(0o400);
        }
        let mut mode = match info.kind {
            FileKind::Directory => 0o755,
            FileKind::Device(_) => 0o600,
            FileKind::File if executable(path) => 0o755,
            FileKind::File => 0o644,
        };
        if info.readonly {
            mode &= !0o222;
        }
        Permissions::root(mode)
    }

    pub(super) fn execute(&mut self, uid: u32, path: &str) -> Result<()> {
        if let Some(p) = self.attrs(path) {
            if p.mode & 0o111 == 0 {
                return Err(denied());
            }
            p.require(uid, 1)
        } else if executable(path) {
            Ok(())
        } else {
            Err(denied())
        }
    }
}

fn executable(path: &str) -> bool {
    path == "/init"
        || path == "/live/init"
        || path
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("elf"))
}

pub(crate) enum Update {
    Mode(u32),
    Owner(u32, u32),
}

pub(crate) fn update(uid: u32, path: &str, change: Update) -> Result<()> {
    with_mounted(|m| {
        m.search(uid, path)?;
        let (id, _) = m.table.stat_with_mount(path)?;
        if id != m.tmp || path == "/tmp" {
            return Err(Error::new(Kind::ReadOnly, "fixed metadata"));
        }
        let p = m.attrs(path).ok_or_else(denied)?;
        match change {
            Update::Mode(mode) => {
                if uid != UID_ROOT && uid != p.uid {
                    return Err(denied());
                }
                if mode > 0o777 {
                    return Err(Error::invalid("permission bits"));
                }
                p.mode = mode;
            }
            Update::Owner(owner, group) => {
                if uid != UID_ROOT {
                    return Err(denied());
                }
                if !matches!(owner, UID_ROOT | UID_GUEST) || !matches!(group, UID_ROOT | UID_GUEST)
                {
                    return Err(Error::invalid("account"));
                }
                p.uid = owner;
                p.gid = group;
            }
        }
        Ok(())
    })
}
