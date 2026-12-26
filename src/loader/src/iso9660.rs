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
use boot_abi::INITRD_MAX_SIZE;
use snake_logic::iso9660::{
    is_initrd_ident, is_kernel_ident, next_record, parse_pvd, ISO_BLOCK, MAX_DIR_BYTES,
    MAX_KERNEL_BYTES, PVD_LBA,
};
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams, SearchType};
use uefi::proto::media::block::BlockIO;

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
            Self::NotFound => "requested file was not found on the ISO-9660 volume",
            Self::TooLarge => "requested file has an unreasonable size",
        }
    }
}

// Match only the loaded image device or its physical parent. Firmware
// appends media nodes for the El Torito image or GPT ESP partition.
fn boot_medium(handle: uefi::Handle, device: uefi::Handle) -> bool {
    use uefi::proto::device_path::{DevicePath, DeviceType};
    if handle == device {
        return true;
    }
    let path = |h| {
        // SAFETY: GetProtocol only borrows the firmware-owned device path
        // while boot services remain active. No protocol is uninstalled.
        unsafe {
            boot::open_protocol::<DevicePath>(
                OpenProtocolParams {
                    handle: h,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        }
    };
    let (Ok(candidate), Ok(source)) = (path(handle), path(device)) else {
        return false;
    };
    let mut nodes = source.node_iter();
    candidate.node_iter().next().is_some()
        && candidate.node_iter().all(|node| Some(node) == nodes.next())
        && nodes.all(|node| node.device_type() == DeviceType::MEDIA)
}

pub(super) fn read_boot_files() -> Result<super::BootFiles, IsoError> {
    let device = boot::open_protocol_exclusive::<uefi::proto::loaded_image::LoadedImage>(
        boot::image_handle(),
    )
    .map_err(|_| IsoError::NoBlockDevice)?
    .device()
    .ok_or(IsoError::NoBlockDevice)?;
    let handles = boot::locate_handle_buffer(SearchType::from_proto::<BlockIO>())
        .map_err(|_| IsoError::NoBlockDevice)?;

    let mut saw_iso = false;
    for &handle in handles.iter() {
        if !boot_medium(handle, device) {
            continue;
        }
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

        let mut pvd_raw = vec![0u8; ISO_BLOCK];
        if bio
            .read_blocks(media_id, PVD_LBA * unit, &mut pvd_raw)
            .is_err()
        {
            continue;
        }
        let pvd = match parse_pvd(&pvd_raw) {
            Ok(pvd) => pvd,
            Err(_) => continue,
        };
        saw_iso = true;

        let mut read = |spec| {
            find_file(
                &mut bio,
                media_id,
                unit,
                pvd.root_extent,
                pvd.root_size,
                spec,
            )
        };
        if let Some(kernel) = read((is_kernel_ident as fn(&[u8]) -> bool, MAX_KERNEL_BYTES))? {
            let initrd = read((is_initrd_ident, INITRD_MAX_SIZE as usize))
                .inspect_err(|e| {
                    uefi::println!("[loader] ISO initrd unavailable: {}", e.describe())
                })
                .ok()
                .flatten();
            return Ok(super::BootFiles { kernel, initrd });
        }
    }

    if saw_iso {
        Err(IsoError::NotFound)
    } else {
        Err(IsoError::NotIso9660)
    }
}

fn find_file(
    bio: &mut BlockIO,
    media_id: u32,
    unit: u64,
    dir_extent: u64,
    dir_size: usize,
    spec: (fn(&[u8]) -> bool, usize),
) -> Result<Option<Vec<u8>>, IsoError> {
    let (ident_match, max_bytes) = spec;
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
            let (rec, next) = match next_record(&buf, off) {
                Ok(Some(v)) => v,
                Ok(None) => break, // zero padding at the end of the directory block
                Err(_) => return Err(IsoError::BadStructure),
            };
            if !rec.is_dir {
                if let Some(ident) = rec.ident {
                    if ident_match(ident) {
                        if rec.size == 0 || rec.size > max_bytes {
                            return Err(IsoError::TooLarge);
                        }
                        return read_file(bio, media_id, unit, rec.extent, rec.size).map(Some);
                    }
                }
            }
            off = next;
        }
    }
    Ok(None)
}

fn read_file(
    bio: &mut BlockIO,
    media_id: u32,
    unit: u64,
    extent: u64,
    size: usize,
) -> Result<Vec<u8>, IsoError> {
    let blocks = (size + ISO_BLOCK - 1) / ISO_BLOCK;
    let mut data = Vec::new();
    data.try_reserve_exact(blocks * ISO_BLOCK)
        .map_err(|_| IsoError::TooLarge)?;
    data.resize(blocks * ISO_BLOCK, 0);
    let mut done = 0usize;
    while done < blocks {
        let n = (blocks - done).min(READ_CHUNK_BLOCKS);
        let start = done * ISO_BLOCK;
        let end = start + n * ISO_BLOCK;
        bio.read_blocks(
            media_id,
            (extent + done as u64) * unit,
            &mut data[start..end],
        )
        .map_err(|_| IsoError::Io)?;
        done += n;
    }
    data.truncate(size);
    Ok(data)
}
