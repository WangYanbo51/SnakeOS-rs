//! Optional /src disk: immutable indexed tree plus a write-ahead log.
//! Only the dedicated whole-device format emitted by tools/mksource.py is accepted.
use super::*;
use crate::block::{self, DeviceId};
use snake_logic::partition::crc32;

pub(super) const LIMIT: usize = 300_000;
pub(super) const CHUNK: usize = 2048;
const RECORD: usize = 4096;
const STEP: u64 = 8;
pub(super) enum Edit<'a> {
    File(&'a str),
    Dir(&'a str),
    Truncate(&'a str),
    Unlink(&'a str),
    Link(&'a str, &'a str),
    Rename(&'a str, &'a str),
    Write(&'a str, u64, &'a [u8]),
}

pub(super) struct Source {
    id: DeviceId,
    next: u64,
    end: u64,
    replay: bool,
    failed: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Extent {
    id: DeviceId,
    start: u64,
    pub(super) size: usize,
}

impl Extent {
    pub(super) fn read(self, mut pos: usize, out: &mut [u8]) -> Result<usize> {
        let len = out.len().min(self.size.saturating_sub(pos));
        let mut buf = &mut out[..len];
        while !buf.is_empty() {
            let lba = self.start + (pos / 512) as u64;
            let skip = pos % 512;
            let n = if skip == 0 && buf.len() >= 512 {
                let n = (buf.len() / 512).min(8) * 512;
                block::read_blocks(self.id, lba, &mut buf[..n])?;
                n
            } else {
                let mut sector = [0; 512];
                block::read_blocks(self.id, lba, &mut sector)?;
                let n = buf.len().min(512 - skip);
                buf[..n].copy_from_slice(&sector[skip..skip + n]);
                n
            };
            buf = &mut buf[n..];
            pos += n;
        }
        Ok(len)
    }
}

fn bad() -> Error {
    Error::corrupt("source volume")
}
fn word(b: &[u8], p: usize) -> u64 {
    u64::from_le_bytes(b[p..p + 8].try_into().unwrap())
}
fn dword(b: &[u8], p: usize) -> u32 {
    u32::from_le_bytes(b[p..p + 4].try_into().unwrap())
}
fn short(b: &[u8], p: usize) -> usize {
    u16::from_le_bytes(b[p..p + 2].try_into().unwrap()) as usize
}
fn path(bytes: &[u8]) -> Result<&str> {
    let p = core::str::from_utf8(bytes).map_err(|_| bad())?;
    if p.len() > 1020 || p == "/" || normalize_path(p)? != p {
        return Err(bad());
    }
    Ok(p)
}

impl RamFs {
    pub(in crate::fs) fn source_disk() -> Option<Self> {
        for id in (0..block::count()).filter_map(block::id_at) {
            let Some((_, 512, end)) = block::info(id) else {
                continue;
            };
            let mut h = [0; 512];
            if block::read_blocks(id, 0, &mut h).is_err() || &h[..8] != b"SNAKESRC" {
                continue;
            }
            match Self::load(id, end, &h) {
                Ok(fs) => return Some(fs),
                Err(_) => crate::report!("fs.source", "invalid"),
            }
        }
        None
    }

    fn load(id: DeviceId, end: u64, h: &[u8]) -> Result<Self> {
        let (start, bytes, next) = (word(h, 8), word(h, 16), word(h, 24));
        let count = dword(h, 40) as usize;
        if crc32(&h[..48]) != dword(h, 48)
            || h[52..].iter().any(|&x| x != 0)
            || end != word(h, 32)
            || start == 0
            || bytes > 32 << 20
            || count > LIMIT
            || start.checked_add(bytes.div_ceil(512)) != Some(next)
            || next >= end
            || !(end - next).is_multiple_of(STEP)
        {
            return Err(bad());
        }
        let mut index = Vec::new();
        index.try_reserve_exact(bytes as usize).map_err(oom)?;
        index.resize(bytes as usize, 0);
        Extent {
            id,
            start,
            size: index.len(),
        }
        .read(0, &mut index)?;
        if crc32(&index) != dword(h, 44) {
            return Err(bad());
        }
        let mut fs = Self {
            source: Some(Source {
                id,
                next,
                end,
                replay: true,
                failed: false,
            }),
            ..Self::default()
        };
        fs.nodes.try_reserve_exact(count).map_err(oom)?;
        fs.names.try_reserve_exact(count).map_err(oom)?;
        let mut entries = index.as_slice();
        for i in 0..count {
            let head = entries.get(..24).ok_or_else(bad)?;
            let n = short(head, 2);
            let name = path(entries.get(24..24 + n).ok_or_else(bad)?)?;
            entries = &entries[24 + n..];
            if fs.names.last().is_some_and(|x| x.0.as_str() >= name) {
                return Err(bad());
            }
            // Sorted input guarantees the parent and all its ancestors have
            // already been validated. One lookup suffices even in deep trees.
            let (parent, _) = split_parent(name)?;
            if parent != "/" {
                let dir = fs.find(parent).ok_or_else(bad)?;
                if fs.nodes[dir].as_ref().unwrap().kind != FileKind::Directory {
                    return Err(bad());
                }
            }
            let (lba, size) = (word(head, 8), word(head, 16));
            let node = match short(head, 0) {
                2 if lba < i as u64 && size == 0 => {
                    let idx = fs.names[lba as usize].1;
                    if fs.nodes[idx].as_ref().unwrap().kind != FileKind::File {
                        return Err(bad());
                    }
                    idx
                }
                kind @ (0 | 1 | 3) => {
                    let (kind, base) = if kind == 1 {
                        if size != 0 || lba != 0 {
                            return Err(bad());
                        }
                        (FileKind::Directory, None)
                    } else {
                        if lba == 0 || lba > start || size.div_ceil(512) > start - lba {
                            return Err(bad());
                        }
                        (
                            FileKind::File,
                            Some(Extent {
                                id,
                                start: lba,
                                size: size as usize,
                            }),
                        )
                    };
                    fs.nodes.push(Some(Node {
                        kind,
                        base,
                        inode: i as u64 + 2,
                        data: Vec::new(),
                    }));
                    fs.nodes.len() - 1
                }
                _ => return Err(bad()),
            };
            fs.names.push((owned(name)?, node));
        }
        if !entries.is_empty() {
            return Err(bad());
        }
        drop(index);
        fs.next_inode = count as u64 + 1;
        let mut pos = next;
        let mut record = [0; RECORD];
        while pos < end {
            block::read_blocks(id, pos, &mut record)?;
            if record[..512].iter().all(|&x| x == 0) {
                break;
            }
            if &record[..4] != b"EDIT"
                || dword(&record, 4) != crc32(&record[8..])
                || word(&record, 8) != pos
            {
                return Err(bad());
            }
            fs.apply(&record)?;
            pos += STEP;
        }
        let source = fs.source.as_mut().unwrap();
        source.next = pos;
        source.replay = false;
        Ok(fs)
    }

    fn apply(&mut self, b: &[u8]) -> Result<()> {
        let (n, m) = (short(b, 18), short(b, 20));
        let p = path(b.get(32..32 + n).ok_or_else(bad)?)?;
        let payload = b.get(32 + n..32 + n + m).ok_or_else(bad)?;
        match b[16] {
            1 => self.create(p, FileKind::File).map(|_| ()),
            2 => self.mkdir(p),
            3 | 7 => {
                let h = self.open(
                    p,
                    OpenFlags {
                        read: false,
                        write: true,
                        create: false,
                        truncate: b[16] == 3,
                    },
                )?;
                if b[16] == 7 && self.write(h, word(b, 24), payload)? != m {
                    return Err(bad());
                }
                self.close(h)
            }
            4 => self.unlink(p),
            5 => self.link(p, path(payload)?),
            6 => self.rename(p, path(payload)?),
            _ => Err(bad()),
        }
    }

    pub(super) fn log(&mut self, edit: Edit<'_>) -> Result<()> {
        if let Some(source) = &mut self.source {
            source.append(edit)?
        }
        Ok(())
    }
}

impl Source {
    pub(super) fn append(&mut self, edit: Edit<'_>) -> Result<()> {
        if self.replay {
            return Ok(());
        }
        if !cfg!(feature = "source-write") {
            return Err(Error::new(Kind::ReadOnly, "source disk"));
        }
        if self.failed {
            return Err(Error::corrupt("source journal needs remount"));
        }
        if self.next >= self.end {
            return Err(Error::new(Kind::NoSpace, "source journal full"));
        }
        let empty = &[][..];
        let (op, p, payload, offset) = match edit {
            Edit::File(p) => (1, p, empty, 0),
            Edit::Dir(p) => (2, p, empty, 0),
            Edit::Truncate(p) => (3, p, empty, 0),
            Edit::Unlink(p) => (4, p, empty, 0),
            Edit::Link(p, q) => (5, p, q.as_bytes(), 0),
            Edit::Rename(p, q) => (6, p, q.as_bytes(), 0),
            Edit::Write(p, o, b) => (7, p, b, o),
        };
        let mut b = [0; RECORD];
        let n = p.len();
        if n > 1020 || payload.len() > CHUNK {
            return Err(Error::invalid("source edit"));
        }
        b[..4].copy_from_slice(b"EDIT");
        b[8..16].copy_from_slice(&self.next.to_le_bytes());
        b[16] = op;
        b[18..20].copy_from_slice(&(n as u16).to_le_bytes());
        b[20..22].copy_from_slice(&(payload.len() as u16).to_le_bytes());
        b[24..32].copy_from_slice(&offset.to_le_bytes());
        b[32..32 + n].copy_from_slice(p.as_bytes());
        b[32 + n..32 + n + payload.len()].copy_from_slice(payload);
        let sum = crc32(&b[8..]);
        b[4..8].copy_from_slice(&sum.to_le_bytes());
        // Publish the commit sector last. An uncertain I/O result fences later edits.
        self.failed = true;
        block::write_blocks(self.id, self.next + 1, &b[512..])?;
        block::flush(self.id)?;
        block::write_blocks(self.id, self.next, &b[..512])?;
        block::flush(self.id)?;
        self.next += STEP;
        self.failed = false;
        Ok(())
    }
}
