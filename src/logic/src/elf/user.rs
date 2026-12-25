//! Shared host/kernel policy for static SnakeOS user images.
use super::{header, u32_at, u64_at, PHDR_SIZE, PT_LOAD};
use alloc::vec::Vec;
use snake_user_abi::{
    errno::{ENOEXEC, ENOMEM},
    layout::{
        ABI_NOTE_NAME, ABI_NOTE_TYPE, MAX_USER_IMAGE, MAX_USER_VM_PAGES, PAGE_SIZE, USER_BASE,
        USER_BRK_LIMIT,
    },
    types::{PROT_EXEC, PROT_READ, PROT_WRITE},
    Errno, USER_ABI_VERSION,
};

pub struct Load<'a> {
    pub start: u64,
    pub data: &'a [u8],
    pub memsz: u64,
    pub prot: u32,
}

pub struct Page {
    pub start: u64,
    pub prot: u32,
}

pub struct Image<'a> {
    pub entry: u64,
    pub loads: Vec<Load<'a>>,
    pub pages: Vec<Page>,
}

// Each record is padded separately after its name and descriptor.
fn notes(mut bytes: &[u8], found: &mut bool) -> Result<(), Errno> {
    if bytes.is_empty() {
        return Err(ENOEXEC);
    }
    while !bytes.is_empty() {
        let name_len = u32_at(bytes, 0).ok_or(ENOEXEC)? as usize;
        let desc_len = u32_at(bytes, 4).ok_or(ENOEXEC)? as usize;
        let kind = u32_at(bytes, 8).ok_or(ENOEXEC)?;
        let name_end = 12usize.checked_add(name_len).ok_or(ENOEXEC)?;
        let desc_start = name_end.checked_next_multiple_of(4).ok_or(ENOEXEC)?;
        let desc_end = desc_start.checked_add(desc_len).ok_or(ENOEXEC)?;
        let next = desc_end.checked_next_multiple_of(4).ok_or(ENOEXEC)?;
        if next > bytes.len() {
            return Err(ENOEXEC);
        }
        if kind == ABI_NOTE_TYPE && bytes[12..name_end] == ABI_NOTE_NAME {
            if *found || bytes[desc_start..desc_end] != USER_ABI_VERSION.to_le_bytes() {
                return Err(ENOEXEC);
            }
            *found = true;
        }
        bytes = &bytes[next..];
    }
    Ok(())
}

pub fn parse(data: &[u8]) -> Result<Image<'_>, Errno> {
    let (entry, offset, count) = header(data).map_err(|_| ENOEXEC)?;
    let mut loads = Vec::new();
    loads.try_reserve_exact(count).map_err(|_| ENOMEM)?;
    let mut note = false;
    let mut files_left = MAX_USER_IMAGE;
    let mut pages_left = MAX_USER_VM_PAGES;
    let mut executable = false;
    for i in 0..count {
        let ph = offset + i * PHDR_SIZE;
        let kind = u32_at(data, ph).ok_or(ENOEXEC)?;
        let flags = u32_at(data, ph + 4).ok_or(ENOEXEC)?;
        let at = |n| u64_at(data, ph + n).ok_or(ENOEXEC);
        let off = usize::try_from(at(8)?).map_err(|_| ENOEXEC)?;
        let filesz = at(32)?;
        let size = usize::try_from(filesz).map_err(|_| ENOEXEC)?;
        let file = data
            .get(off..off.checked_add(size).ok_or(ENOEXEC)?)
            .ok_or(ENOEXEC)?;
        match kind {
            PT_LOAD => (),
            4 => {
                if !matches!(at(48)?, 0 | 1 | 4 | 8) {
                    return Err(ENOEXEC);
                }
                notes(file, &mut note)?;
                continue;
            }
            // PT_NULL, PT_PHDR and descriptive GNU metadata.
            0 | 6 | 0x6474_e550 | 0x6474_e552 | 0x6474_e553 => continue,
            0x6474_e551 if flags & 1 == 0 => continue, // non-executable GNU_STACK
            _ => return Err(ENOEXEC),
        }
        let start = at(16)?;
        let memsz = at(40)?;
        if at(48)? != PAGE_SIZE
            || off as u64 % PAGE_SIZE != start % PAGE_SIZE
            || !(USER_BASE..USER_BRK_LIMIT).contains(&start)
            || memsz == 0
            || memsz > USER_BRK_LIMIT - start
            || filesz > memsz
        {
            return Err(ENOEXEC);
        }
        let prot = match flags {
            4 => PROT_READ,
            5 => PROT_READ | PROT_EXEC,
            6 => PROT_READ | PROT_WRITE,
            _ => return Err(ENOEXEC),
        };
        files_left = files_left.checked_sub(filesz).ok_or(ENOEXEC)?;
        pages_left = pages_left
            .checked_sub((start % PAGE_SIZE + memsz).div_ceil(PAGE_SIZE))
            .ok_or(ENOEXEC)?;
        executable |= prot & PROT_EXEC != 0 && (start..start + filesz).contains(&entry);
        loads.push(Load {
            start,
            data: file,
            memsz,
            prot,
        });
    }
    loads.sort_unstable_by_key(|s| s.start);
    if !note
        || !executable
        || loads
            .windows(2)
            .any(|w| w[0].start + w[0].memsz > w[1].start)
    {
        return Err(ENOEXEC);
    }
    let mut pages: Vec<Page> = Vec::new();
    pages
        .try_reserve_exact((MAX_USER_VM_PAGES - pages_left) as usize)
        .map_err(|_| ENOMEM)?;
    for load in &loads {
        let first = load.start & !(PAGE_SIZE - 1);
        for start in (first..load.start + load.memsz).step_by(PAGE_SIZE as usize) {
            if let Some(page) = pages.last_mut().filter(|p| p.start == start) {
                page.prot |= load.prot;
                if page.prot & PROT_WRITE != 0 && page.prot & PROT_EXEC != 0 {
                    return Err(ENOEXEC);
                }
            } else {
                pages.push(Page {
                    start,
                    prot: load.prot,
                });
            }
        }
    }
    Ok(Image {
        entry,
        loads,
        pages,
    })
}
