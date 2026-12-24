//! Strict subset emitted by src/user/user.ld for the embedded programs.
//! Static ELF64, page-aligned disjoint segments and a single ABI note.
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

pub struct Image<'a> {
    pub entry: u64,
    pub loads: Vec<Load<'a>>,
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
        if kind == 4 {
            if note
                || file.len() != 24
                || u32_at(file, 0) != Some(8)
                || u32_at(file, 4) != Some(4)
                || u32_at(file, 8) != Some(ABI_NOTE_TYPE)
                || file[12..20] != ABI_NOTE_NAME
                || u32_at(file, 20) != Some(USER_ABI_VERSION)
            {
                return Err(ENOEXEC);
            }
            note = true;
            continue;
        }
        if kind != PT_LOAD {
            return Err(ENOEXEC);
        }
        let start = at(16)?;
        let memsz = at(40)?;
        if at(48)? != PAGE_SIZE
            || !(off as u64 | start).is_multiple_of(PAGE_SIZE)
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
            .checked_sub(memsz.div_ceil(PAGE_SIZE))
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
    Ok(Image { entry, loads })
}
