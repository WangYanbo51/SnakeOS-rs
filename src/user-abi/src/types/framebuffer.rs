//! /dev/fb0 accepts tightly packed or strided XRGB8888 rectangles.
//! No physical addresses or native firmware stride cross the ABI.
use crate::{
    errno::{EFAULT, EINVAL},
    Errno,
};
use core::mem::{align_of, size_of};

pub const IOCTL_FB_GETINFO: u32 = 0x4600;
pub const IOCTL_FB_ACQUIRE: u32 = 0x4601;
pub const IOCTL_FB_PRESENT: u32 = 0x4602;
pub const FB_XRGB8888: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FbInfo {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub bytes_per_pixel: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FbPresent {
    pub pixels: u64,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub reserved: u32,
}

impl FbPresent {
    /// Width and stride are measured in pixels. Row padding is not read.
    pub fn validate(&self, screen: FbInfo) -> Result<(), Errno> {
        if self.reserved != 0
            || self.width == 0
            || self.height == 0
            || self.stride < self.width
            || self
                .x
                .checked_add(self.width)
                .is_none_or(|v| v > screen.width)
            || self
                .y
                .checked_add(self.height)
                .is_none_or(|v| v > screen.height)
        {
            return Err(EINVAL);
        }
        let span = u64::from(self.height - 1) * u64::from(self.stride) + u64::from(self.width);
        self.pixels
            .checked_add(span.checked_mul(4).ok_or(EFAULT)?)
            .ok_or(EFAULT)?;
        Ok(())
    }
}

const _: () = {
    assert!(size_of::<FbInfo>() == 16);
    assert!(align_of::<FbInfo>() == 4);
    assert!(size_of::<FbPresent>() == 32);
    assert!(align_of::<FbPresent>() == 8);
};

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::offset_of;
    #[test]
    fn layout() {
        assert_eq!(offset_of!(FbInfo, width), 0);
        assert_eq!(offset_of!(FbInfo, height), 4);
        assert_eq!(offset_of!(FbInfo, format), 8);
        assert_eq!(offset_of!(FbInfo, bytes_per_pixel), 12);
        assert_eq!(offset_of!(FbPresent, pixels), 0);
        assert_eq!(offset_of!(FbPresent, x), 8);
        assert_eq!(offset_of!(FbPresent, y), 12);
        assert_eq!(offset_of!(FbPresent, width), 16);
        assert_eq!(offset_of!(FbPresent, height), 20);
        assert_eq!(offset_of!(FbPresent, stride), 24);
        assert_eq!(offset_of!(FbPresent, reserved), 28);
    }
    #[test]
    fn bounds() {
        let info = FbInfo {
            width: 800,
            height: 600,
            format: FB_XRGB8888,
            bytes_per_pixel: 4,
        };
        let r = FbPresent {
            pixels: 4096,
            x: 795,
            y: 598,
            width: 5,
            height: 2,
            stride: 20,
            reserved: 0,
        };
        assert_eq!(r.validate(info), Ok(()));
        for invalid in [
            FbPresent { x: u32::MAX, ..r },
            FbPresent { height: 3, ..r },
            FbPresent { stride: 4, ..r },
            FbPresent { reserved: 1, ..r },
            FbPresent { width: 0, ..r },
        ] {
            assert_eq!(invalid.validate(info), Err(EINVAL));
        }
        assert_eq!(
            FbPresent {
                pixels: u64::MAX - 99,
                ..r
            }
            .validate(info),
            Err(EFAULT)
        );
    }
}
