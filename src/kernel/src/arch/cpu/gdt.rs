//! GDT, 64-bit TSS and the IST1 stack.

use core::mem::size_of;
use core::ptr;

use crate::arch::sync::IrqLock;

// ---------------------------------------------------------------------------
// GDT: kernel code (0x08), kernel data (0x10), user SS/CS and TSS (0x28)
// ---------------------------------------------------------------------------

#[repr(C, packed)]
pub(super) struct DescriptorTablePointer {
    pub(super) limit: u16,
    pub(super) base: u64,
}

const GDT_LEN: usize = 7;

/// Kernel GDT, written once during early init (IF=0) and read by the CPU.
static GDT: IrqLock<[u64; GDT_LEN]> = IrqLock::new([
    0,
    // base=0 limit=0xFFFFF, access=0x9A (present, ring0, code, readable),
    // flags=0xA (granularity=4K, long mode)
    0x00AF_9A00_0000_FFFF,
    // access=0x92 (present, ring0, data, writable), flags=0xC (4K, 32-bit)
    0x00CF_9200_0000_FFFF,
    // STAR high half 0x10 gives SYSRET SS=0x1b and CS=0x23.
    0x00CF_F200_0000_FFFF,
    0x00AF_FA00_0000_FFFF,
    0,
    0,
]);

// 64-bit TSS layout (104 bytes):
//   0x00 reserved (4)
//   0x04 RSP0, 0x0C RSP1, 0x14 RSP2
//   0x1C reserved (8)
//   0x24 IST1 .. IST7 (7 * 8)
//   0x5C reserved (8), 0x64 reserved (2), 0x66 I/O map base (2)
const TSS_SIZE: usize = 104;
const TSS_IST1_OFFSET: usize = 0x24;
const TSS_IOMAP_OFFSET: usize = 0x66;

static TSS: IrqLock<[u8; TSS_SIZE]> = IrqLock::new([0u8; TSS_SIZE]);

#[repr(C, align(16))]
struct IstStack([u8; 8192]);

static IST1_STACK: IrqLock<IstStack> = IrqLock::new(IstStack([0; 8192]));

// Separate from IST1 so ordinary CPL changes never reuse the #PF stack.
#[cfg(feature = "selftest")]
static RING0_STACK: IrqLock<IstStack> = IrqLock::new(IstStack([0; 8192]));

pub(super) unsafe fn init_tss() {
    let mut tss = TSS.lock();
    let tss = tss.as_mut_ptr();
    ptr::write_bytes(tss, 0, TSS_SIZE);
    let ist1_top = {
        let mut ist = IST1_STACK.lock();
        (ist.0.as_mut_ptr() as u64 + 8192) & !0xF
    };
    ptr::write_unaligned(tss.add(TSS_IST1_OFFSET).cast::<u64>(), ist1_top);
    #[cfg(feature = "selftest")]
    {
        let mut stack = RING0_STACK.lock();
        let top = stack.0.as_mut_ptr().add(stack.0.len()) as u64;
        ptr::write_unaligned(tss.add(4).cast::<u64>(), top);
    }
    // Point the I/O permission bitmap past the TSS end: no bitmap present.
    ptr::write_unaligned(tss.add(TSS_IOMAP_OFFSET).cast::<u16>(), TSS_SIZE as u16);
}

pub(super) fn init_gdt() {
    let tss_base = TSS.lock().as_ptr() as u64;
    let limit = (TSS_SIZE - 1) as u64;
    // Available 64-bit TSS system descriptor: access 0x89, L=0, G=0.
    let tss_low = (limit & 0xFFFF)
        | ((tss_base & 0x00FF_FFFF) << 16)
        | (0x89u64 << 40)
        | (((limit >> 16) & 0xF) << 48)
        | (((tss_base >> 24) & 0xFF) << 56);
    let tss_high = (tss_base >> 32) & 0xFFFF_FFFF;

    let mut gdt_guard = GDT.lock();
    let gdt = gdt_guard.as_mut_ptr();
    // SAFETY: GDT is ours; TSS descriptor occupies slots 5+6 (16 bytes).
    unsafe {
        ptr::write(gdt.add(5), tss_low);
        ptr::write(gdt.add(6), tss_high);
    }

    let gdtr = DescriptorTablePointer {
        limit: (GDT_LEN * size_of::<u64>() - 1) as u16,
        base: gdt as usize as u64,
    };
    // SAFETY: gdtr points at the static GDT above; selectors match its layout;
    // the far return reloads CS with selector 0x08; ltr loads the TSS.
    unsafe {
        core::arch::asm!(
            "lgdt [{gdtr}]",
            "mov ax, 0x10",
            "mov ds, ax",
            "mov es, ax",
            "mov fs, ax",
            "mov gs, ax",
            "mov ss, ax",
            "push 0x08",
            "lea rax, [rip + 2f]",
            "push rax",
            "retfq",
            "2:",
            gdtr = in(reg) &gdtr,
            out("rax") _,
        );
        core::arch::asm!(
            "mov eax, 0x28",
            "ltr ax",
            out("eax") _,
            options(preserves_flags),
        );
    }
}
