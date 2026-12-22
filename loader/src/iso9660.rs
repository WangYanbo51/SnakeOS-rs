//! Minimal read-only ISO-9660 reader for the UEFI loader.
//!
//! On an ISO-9660 boot the kernel is stored once, at `/KERNEL.ELF` in the ISO
//! tree (the standard Linux live-ISO layout); the FAT ESP image only carries
//! `\EFI\BOOT\BOOTX64.EFI`. Firmware file protocols only understand FAT, so
//! this module locates the ISO-9660 volume through EFI_BLOCK_IO_PROTOCOL,
//! checks the primary volume descriptor at ISO block 16, walks the root
//! directory and returns the file contents.
//!
//! Both boot media are supported: a CD-ROM reports 2048-byte blocks, while
//! the same hybrid ISO written to a USB stick or a hard disk is a 512-byte
//! block device (the ISO-9660 logical block is then four device blocks). One
//! unit is `2048 / block_size` device blocks; every ISO block number is
//! multiplied by it when calling `read_blocks`.

use alloc::vec;
use alloc::vec::Vec;
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams, SearchType};
use uefi::proto::media::block::BlockIO;

const ISO_BLOCK: usize = 2048;
const PVD_LBA: u64 = 16;
const MAX_DIR_BYTES: usize = 1024 * 1024;
const MAX_KERNEL_BYTES: usize = 64 * 1024 * 1024;
const READ_CHUNK_BLOCKS: usize = 32;

pub enum IsoError {
    NoBlockDevice,
    Io,
    NotIso9660,
    BadStructure,
    NotFound,
    TooLarge,
}

impl IsoError {
    pub fn describe(&self) -> &'static str {
        match self {
            Self::NoBlockDevice => "no block device supports EFI_BLOCK_IO_PROTOCOL",
            Self::Io => "block device read failed",
            Self::NotIso9660 => "no ISO-9660 volume with a usable PVD was found",
            Self::BadStructure => "malformed ISO-9660 directory record",
            Self::NotFound => "/KERNEL.ELF was not found on the ISO-9660 volume",
            Self::TooLarge => "/KERNEL.ELF has an unreasonable size",
        }
    }
}

fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Read `/KERNEL.ELF` from the first ISO-9660 block device that has it.
pub fn read_kernel_from_iso() -> Result<Vec<u8>, IsoError> {
    let handles = boot::locate_handle_buffer(SearchType::from_proto::<BlockIO>())
        .map_err(|_| IsoError::NoBlockDevice)?;

    let mut saw_iso = false;
    for &handle in handles.iter() {
        // SAFETY: the handle and its BlockIO interface stay valid for the
        // lifetime of the ScopedProtocol below (boot services are still
        // active), and GetProtocol does not disturb the firmware's drivers.
        let mut bio = match unsafe {
            boot::open_protocol::<BlockIO>(
                OpenProtocolParams {
                    handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            Ok(proto) => proto,
            Err(_) => continue,
        };

        let (media_id, block_size, present) = {
            let media = bio.media();
            (
                media.media_id(),
                media.block_size(),
                media.is_media_present(),
            )
        };
        if !present || (block_size != 512 && block_size != ISO_BLOCK as u32) {
            continue;
        }
        let unit = (ISO_BLOCK / block_size as usize) as u64;

        let mut pvd = vec![0u8; ISO_BLOCK];
        if bio.read_blocks(media_id, PVD_LBA * unit, &mut pvd).is_err() {
            continue;
        }
        if pvd[0] != 1 || &pvd[1..6] != b"CD001" || pvd[6] != 1 {
            continue;
        }
        if u16::from_le_bytes([pvd[128], pvd[129]]) != ISO_BLOCK as u16 {
            continue;
        }
        saw_iso = true;

        // Root directory record: 34 bytes at offset 156 in the PVD.
        let root_len = pvd[156] as usize;
        if root_len < 34 {
            continue;
        }
        let root_extent = u64::from(le32(&pvd[158..162]));
        let root_size = le32(&pvd[166..170]) as usize;

        match find_kernel(&mut bio, media_id, unit, root_extent, root_size)? {
            Some(data) => return Ok(data),
            None => continue,
        }
    }

    if saw_iso {
        Err(IsoError::NotFound)
    } else {
        Err(IsoError::NotIso9660)
    }
}

fn find_kernel(
    bio: &mut BlockIO,
    media_id: u32,
    unit: u64,
    dir_extent: u64,
    dir_size: usize,
) -> Result<Option<Vec<u8>>, IsoError> {
    if dir_size == 0 || dir_size > MAX_DIR_BYTES {
        return Err(IsoError::BadStructure);
    }
    let blocks = (dir_size + ISO_BLOCK - 1) / ISO_BLOCK;
    for block in 0..blocks {
        let mut buf = vec![0u8; ISO_BLOCK];
        bio.read_blocks(media_id, (dir_extent + block as u64) * unit, &mut buf)
            .map_err(|_| IsoError::Io)?;

        let mut off = 0usize;
        while off < ISO_BLOCK {
            let len = buf[off] as usize;
            if len == 0 {
                // Zero padding at the end of the directory block.
                break;
            }
            if len < 34 || off + len > ISO_BLOCK {
                return Err(IsoError::BadStructure);
            }
            let rec = &buf[off..off + len];
            let ident_len = rec[32] as usize;
            if 33 + ident_len <= len
                && (rec[25] & 0x02) == 0 // not a directory
                && is_kernel_ident(&rec[33..33 + ident_len])
            {
                let extent = u64::from(le32(&rec[2..6]));
                let size = le32(&rec[10..14]) as usize;
                if size == 0 || size > MAX_KERNEL_BYTES {
                    return Err(IsoError::TooLarge);
                }
                return read_file(bio, media_id, unit, extent, size).map(Some);
            }
            off += len;
        }
    }
    Ok(None)
}

/// ISO-9660 identifiers are uppercase and carry a `;1` version suffix.
fn is_kernel_ident(ident: &[u8]) -> bool {
    let name = match ident.iter().position(|&b| b == b';') {
        Some(pos) => &ident[..pos],
        None => ident,
    };
    name.len() == 10 && name.eq_ignore_ascii_case(b"KERNEL.ELF")
}

fn read_file(
    bio: &mut BlockIO,
    media_id: u32,
    unit: u64,
    extent: u64,
    size: usize,
) -> Result<Vec<u8>, IsoError> {
    let blocks = (size + ISO_BLOCK - 1) / ISO_BLOCK;
    let mut data = vec![0u8; blocks * ISO_BLOCK];
    let mut done = 0usize;
    while done < blocks {
        let n = (blocks - done).min(READ_CHUNK_BLOCKS);
        let start = done * ISO_BLOCK;
        let end = start + n * ISO_BLOCK;
        bio.read_blocks(media_id, (extent + done as u64) * unit, &mut data[start..end])
            .map_err(|_| IsoError::Io)?;
        done += n;
    }
    data.truncate(size);
    Ok(data)
}
