//! One display owner. A lease belongs to the acquiring descriptor table,
//! never to a child that merely inherited a reference to the same file.
use super::fd::IoError;
use crate::{arch::sync::IrqLock, mm::address_space::AddressSpace};
use core::sync::atomic::{AtomicBool, Ordering};
use snake_user_abi::{
    errno::{EBUSY, EFAULT, ENOTSUP},
    types::*,
    Errno,
};

#[derive(Clone, Copy)]
pub(crate) struct Backend {
    pub info: FbInfo,
    pub view: fn(snake_logic::console::viewport::View),
    pub enter: fn(),
    pub leave: fn(),
    pub stage: fn(usize, usize, &[[u8; 4]]),
    pub present: fn(usize, usize, usize, usize),
}

static DISPLAY: IrqLock<Option<Backend>> = IrqLock::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);

pub(crate) fn install(backend: Backend) {
    *DISPLAY.lock() = Some(backend);
}

pub(super) fn view(action: snake_logic::console::viewport::View) -> bool {
    let Some(backend) = *DISPLAY.lock() else {
        return false;
    };
    if BUSY.load(Ordering::Acquire) {
        return false;
    }
    (backend.view)(action);
    true
}

pub(super) fn info(space: &mut AddressSpace, arg: u64) -> Result<i64, IoError> {
    let screen = DISPLAY.lock().ok_or(ENOTSUP)?.info;
    let mut record = [0; 16];
    for (out, v) in record.as_chunks_mut::<4>().0.iter_mut().zip([
        screen.width,
        screen.height,
        screen.format,
        screen.bytes_per_pixel,
    ]) {
        *out = v.to_le_bytes();
    }
    space
        .write_record(arg, &record)
        .map_err(IoError::UserCopy)?;
    Ok(0)
}

pub(super) struct Lease(Backend);
impl Lease {
    pub(super) fn acquire() -> Result<Self, Errno> {
        let backend = DISPLAY.lock().ok_or(ENOTSUP)?;
        BUSY.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| EBUSY)?;
        (backend.enter)();
        Ok(Self(backend))
    }

    pub(super) fn present(&self, space: &mut AddressSpace, arg: u64) -> Result<i64, IoError> {
        let mut record = [0; 32];
        exact(space, arg, &mut record)?;
        let [lo, hi, x, y, width, height, stride, reserved] = record
            .as_chunks::<4>()
            .0
            .first_chunk::<8>()
            .unwrap()
            .map(u32::from_le_bytes);
        let pixels = u64::from(lo) | (u64::from(hi) << 32);
        let rect = FbPresent {
            pixels,
            x,
            y,
            width,
            height,
            stride,
            reserved,
        };
        rect.validate(self.0.info)?;
        // Stage only into the back buffer. A short copy cannot expose a
        // partial frame, even on the next successful (different) rectangle.
        let mut chunk = [0; 1024];
        for row in 0..height {
            let src = pixels + u64::from(row) * u64::from(stride) * 4;
            let mut col = 0;
            while col < width {
                let count = (width - col).min((chunk.len() / 4) as u32);
                let bytes = &mut chunk[..count as usize * 4];
                exact(space, src + u64::from(col) * 4, bytes)?;
                (self.0.stage)(
                    (x + col) as usize,
                    (y + row) as usize,
                    bytes.as_chunks::<4>().0,
                );
                col += count;
            }
        }
        (self.0.present)(x as usize, y as usize, width as usize, height as usize);
        Ok(0)
    }
}

fn exact(space: &mut AddressSpace, addr: u64, out: &mut [u8]) -> Result<(), IoError> {
    if space.copy_from_user(addr, out).map_err(IoError::UserCopy)? != out.len() {
        return Err(EFAULT.into());
    }
    Ok(())
}

impl Drop for Lease {
    fn drop(&mut self) {
        (self.0.leave)();
        BUSY.store(false, Ordering::Release);
    }
}
