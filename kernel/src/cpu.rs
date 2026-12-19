//! Low-level x86-64 support: port I/O, our own GDT and IDT, exception handlers
//! and the halt loop.
//!
//! After `ExitBootServices` the firmware's GDT/IDT are still loaded but are
//! firmware data we are about to treat as free or repurpose. We replace both
//! before touching anything else, and install handlers for vectors 0..32 so a
//! kernel bug produces a readable serial log (#GP/#PF RIP + CR2) instead of a
//! silent reset.

use core::arch::global_asm;
use core::mem::size_of;
use core::ptr;

use crate::kprintln;

// ---------------------------------------------------------------------------
// Port I/O
// ---------------------------------------------------------------------------

#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    core::arch::asm!("in al, dx", in("dx") port, out("al") value,
        options(nomem, nostack, preserves_flags));
    value
}

#[inline]
pub unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value,
        options(nomem, nostack, preserves_flags));
}

// ---------------------------------------------------------------------------
// Halt loop
// ---------------------------------------------------------------------------

/// Stop the CPU in a state that still services interrupts? No: interrupts stay
/// off and the machine is parked (useful for post-crash inspection in QEMU).
pub fn halt_loop() -> ! {
    loop {
        // SAFETY: cli + hlt are always valid in ring 0.
        unsafe {
            core::arch::asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}

// ---------------------------------------------------------------------------
// GDT: flat 64-bit kernel code (0x08) and data (0x10) segments
// ---------------------------------------------------------------------------

#[repr(C, packed)]
struct DescriptorTablePointer {
    limit: u16,
    base: u64,
}

static GDT: [u64; 3] = [
    0,
    // base=0 limit=0xFFFFF, access=0x9A (present, ring0, code, readable),
    // flags=0xA (granularity=4K, long mode)
    0x00AF_9A00_0000_FFFF,
    // access=0x92 (present, ring0, data, writable), flags=0xC (4K, 32-bit)
    0x00CF_9200_0000_FFFF,
];

fn init_gdt() {
    let gdtr = DescriptorTablePointer {
        limit: (size_of::<[u64; 3]>() - 1) as u16,
        base: GDT.as_ptr() as u64,
    };
    // SAFETY: gdtr points at the static GDT above; selectors match its layout;
    // the far return reloads CS with selector 0x08.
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
    }
}

// ---------------------------------------------------------------------------
// IDT + exception stubs (vectors 0..32)
// ---------------------------------------------------------------------------

global_asm!(
    r#"
    .section .text
    .macro ISR_NOERR n
    .global isr\n
    isr\n:
        push 0
        push \n
        jmp isr_common
    .endm
    .macro ISR_ERR n
    .global isr\n
    isr\n:
        push \n
        jmp isr_common
    .endm

    ISR_NOERR 0
    ISR_NOERR 1
    ISR_NOERR 2
    ISR_NOERR 3
    ISR_NOERR 4
    ISR_NOERR 5
    ISR_NOERR 6
    ISR_NOERR 7
    ISR_ERR   8
    ISR_NOERR 9
    ISR_ERR   10
    ISR_ERR   11
    ISR_ERR   12
    ISR_ERR   13
    ISR_ERR   14
    ISR_NOERR 15
    ISR_NOERR 16
    ISR_ERR   17
    ISR_NOERR 18
    ISR_NOERR 19
    ISR_NOERR 20
    ISR_ERR   21
    ISR_NOERR 22
    ISR_NOERR 23
    ISR_NOERR 24
    ISR_NOERR 25
    ISR_NOERR 26
    ISR_NOERR 27
    ISR_NOERR 28
    ISR_ERR   29
    ISR_ERR   30
    ISR_NOERR 31

isr_common:
    mov rdi, rsp
    and rsp, -16
    call exception_handler
9:
    cli
    hlt
    jmp 9b
    "#
);

extern "C" {
    fn isr0();
    fn isr1();
    fn isr2();
    fn isr3();
    fn isr4();
    fn isr5();
    fn isr6();
    fn isr7();
    fn isr8();
    fn isr9();
    fn isr10();
    fn isr11();
    fn isr12();
    fn isr13();
    fn isr14();
    fn isr15();
    fn isr16();
    fn isr17();
    fn isr18();
    fn isr19();
    fn isr20();
    fn isr21();
    fn isr22();
    fn isr23();
    fn isr24();
    fn isr25();
    fn isr26();
    fn isr27();
    fn isr28();
    fn isr29();
    fn isr30();
    fn isr31();
}

static ISR_STUBS: [unsafe extern "C" fn(); 32] = [
    isr0, isr1, isr2, isr3, isr4, isr5, isr6, isr7, isr8, isr9, isr10, isr11, isr12, isr13, isr14,
    isr15, isr16, isr17, isr18, isr19, isr20, isr21, isr22, isr23, isr24, isr25, isr26, isr27, isr28,
    isr29, isr30, isr31,
];

/// Stack layout built by `isr_common` on top of the CPU-pushed frame.
/// (CPU pushes RIP, CS, RFLAGS; the stub pushes the vector and an error code.)
#[repr(C)]
pub struct ExceptionFrame {
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
}

#[no_mangle]
pub extern "C" fn exception_handler(frame: *const ExceptionFrame) -> ! {
    let f = unsafe { &*frame };
    let cr2: u64;
    // SAFETY: CR2 is readable in ring 0; it is only meaningful for #PF but
    // harmless to read for every vector.
    unsafe {
        core::arch::asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack));
    }
    kprintln!();
    kprintln!("[kernel] !!! CPU EXCEPTION !!!");
    kprintln!(
        "[kernel] vector={} error={:#x} rip={:#x} cs={:#x} rflags={:#x} cr2={:#x}",
        f.vector,
        f.error_code,
        f.rip,
        f.cs,
        f.rflags,
        cr2
    );
    halt_loop();
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    zero: u32,
}

impl IdtEntry {
    const NULL: Self = Self {
        offset_low: 0,
        selector: 0,
        ist: 0,
        type_attr: 0,
        offset_mid: 0,
        offset_high: 0,
        zero: 0,
    };

    /// 64-bit interrupt gate, DPL 0, IST 0 (dedicated exception stack unused).
    fn interrupt_gate(handler: u64) -> Self {
        Self {
            offset_low: handler as u16,
            selector: 0x08,
            ist: 0,
            type_attr: 0x8E,
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            zero: 0,
        }
    }
}

#[repr(C, align(16))]
struct Idt([IdtEntry; 256]);

struct IdtCell(core::cell::UnsafeCell<Idt>);
// SAFETY: single-threaded kernel, interrupts remain disabled while we install it.
unsafe impl Sync for IdtCell {}

static IDT: IdtCell = IdtCell(core::cell::UnsafeCell::new(Idt([IdtEntry::NULL; 256])));

fn init_idt() {
    let base = IDT.0.get().cast::<IdtEntry>();
    // SAFETY: whole table is owned by us and interrupts are disabled.
    unsafe {
        ptr::write_bytes(base.cast::<u8>(), 0, 256 * size_of::<IdtEntry>());
        for (i, stub) in ISR_STUBS.iter().enumerate() {
            ptr::write(base.add(i), IdtEntry::interrupt_gate(*stub as u64));
        }
        let idtr = DescriptorTablePointer {
            limit: (256 * size_of::<IdtEntry>() - 1) as u16,
            base: base as u64,
        };
        core::arch::asm!("lidt [{}]", in(reg) &idtr, options(nomem, nostack, preserves_flags));
    }
}

/// Install our GDT and IDT. Call once, early, with interrupts disabled.
pub fn init() {
    init_gdt();
    init_idt();
}
