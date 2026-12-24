//! IDT, exception/IRQ assembly stubs and the saved-frame layout.

use core::arch::global_asm;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::arch::sync::IrqLock;

use super::gdt::DescriptorTablePointer;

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

    .global isr_common
isr_common:
    fxsave [rip + isr_fx_area]
    push rax
    push rcx
    push rdx
    push rbx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    cld
    .if {ring3_probe}
    # User IRQs are dispatched after recovering the kernel root and stack.
    cmp word ptr [rsp + {cs}], 0x23
    jne 1f
    cmp qword ptr [rip + snake_runner_rsp], 0
    je 1f
    cmp qword ptr [rsp + {vector}], 32
    jae snake_user_trap
    cmp qword ptr [rsp + {vector}], 14
    je snake_user_trap
    cmp qword ptr [rsp + {vector}], 6
    je snake_user_trap
    cmp qword ptr [rsp + {vector}], 13
    je snake_user_trap
1:
    .endif
    mov rdi, rsp
    mov r15, rsp
    and rsp, -16
    call exception_handler
    mov rsp, r15
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax
    fxrstor [rip + isr_fx_area]
    add rsp, 16
    iretq

    .section .bss
    .balign 16
isr_fx_area:
    .space 512
    "#,
    ring3_probe = const cfg!(feature="selftest") as usize,
    cs = const core::mem::offset_of!(ExceptionFrame, cs),
    vector = const core::mem::offset_of!(ExceptionFrame, vector),
);

// IRQ stubs for the external interrupts: vectors 32..63. Each stub pushes a
// dummy error code plus its vector number so the stack layout matches
// `ExceptionFrame`, then `irq_common` saves the FPU/SSE state and all
// general-purpose registers, calls `irq_dispatch(frame)` and restores
// everything before `iretq`. Interrupt gates clear IF, so handlers never nest.
//
// Pointer to the running thread's FPU/SSE save area, read by the IRQ stubs
// below. Owned by `arch` (not `task`) so the interrupt entry code has no
// link-time symbol dependency on upper layers; the scheduler updates it via
// `set_current_fx_ptr` before switching `rsp`/`cr3`.
#[no_mangle]
static CURRENT_FX_PTR: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());

/// Set the FPU/SSE save area pointer used by the IRQ stubs (`fxsave` on IRQ
/// entry, `fxrstor` on IRQ exit). `p` must be 16-byte aligned and point to at
/// least 512 bytes; call with interrupts disabled when changing `current`.
pub fn set_current_fx_ptr(p: *mut u8) {
    CURRENT_FX_PTR.store(p, Ordering::Relaxed);
}

// FPU/SSE state is saved per thread: the stubs read `CURRENT_FX_PTR` (kept in
// sync with the running thread by the scheduler through `set_current_fx_ptr`)
// at entry and again at exit. A thread preempted inside `irq_dispatch` therefore gets its
// own area restored when it is resumed later, no matter which thread ran in
// between. `fxsave` needs a register-indirect memory operand, so the entry
// pushes rax, uses it as scratch and pops it again before the normal frame
// build; the exit path restores XMM state right before popping the saved rax.
global_asm!(
    r#"
    .section .text
    .macro IRQ n
    .global irq\n
    irq\n:
        push 0
        push \n
        jmp irq_common
    .endm

    IRQ 32
    IRQ 33
    IRQ 34
    IRQ 35
    IRQ 36
    IRQ 37
    IRQ 38
    IRQ 39
    IRQ 40
    IRQ 41
    IRQ 42
    IRQ 43
    IRQ 44
    IRQ 45
    IRQ 46
    IRQ 47
    IRQ 48
    IRQ 49
    IRQ 50
    IRQ 51
    IRQ 52
    IRQ 53
    IRQ 54
    IRQ 55
    IRQ 56
    IRQ 57
    IRQ 58
    IRQ 59
    IRQ 60
    IRQ 61
    IRQ 62
    IRQ 63

irq_common:
    .if {ring3_probe}
    # vector, error, RIP, CS. Avoid overwriting the thread's kernel FX area.
    cmp word ptr [rsp + 24], 0x23
    je isr_common
    .endif
    push rax
    mov rax, [rip + CURRENT_FX_PTR]
    fxsave [rax]
    pop rax
    push rax
    push rcx
    push rdx
    push rbx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rdi, rsp
    mov r15, rsp
    and rsp, -16
    call irq_dispatch
    mov rsp, r15
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    mov rax, [rip + CURRENT_FX_PTR]
    fxrstor [rax]
    pop rax
    add rsp, 16
    iretq
    "#,
    ring3_probe = const cfg!(feature="selftest") as usize,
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

    fn irq32();
    fn irq33();
    fn irq34();
    fn irq35();
    fn irq36();
    fn irq37();
    fn irq38();
    fn irq39();
    fn irq40();
    fn irq41();
    fn irq42();
    fn irq43();
    fn irq44();
    fn irq45();
    fn irq46();
    fn irq47();
    fn irq48();
    fn irq49();
    fn irq50();
    fn irq51();
    fn irq52();
    fn irq53();
    fn irq54();
    fn irq55();
    fn irq56();
    fn irq57();
    fn irq58();
    fn irq59();
    fn irq60();
    fn irq61();
    fn irq62();
    fn irq63();
}

/// IRQ stub table indexed by `vector - 32`: 32..47 are the PIC/LAPIC
/// timer/keyboard lines, 48..63 the device/MSI pool.
static IRQ_STUBS: [unsafe extern "C" fn(); 32] = [
    irq32, irq33, irq34, irq35, irq36, irq37, irq38, irq39, irq40, irq41, irq42, irq43, irq44,
    irq45, irq46, irq47, irq48, irq49, irq50, irq51, irq52, irq53, irq54, irq55, irq56, irq57,
    irq58, irq59, irq60, irq61, irq62, irq63,
];

static ISR_STUBS: [unsafe extern "C" fn(); 32] = [
    isr0, isr1, isr2, isr3, isr4, isr5, isr6, isr7, isr8, isr9, isr10, isr11, isr12, isr13, isr14,
    isr15, isr16, isr17, isr18, isr19, isr20, isr21, isr22, isr23, isr24, isr25, isr26, isr27,
    isr28, isr29, isr30, isr31,
];

/// Saved register state + CPU exception frame as laid out by `isr_common`.
/// Push order: rax, rcx, rdx, rbx, rbp, rsi, rdi, r8..r15 (so r15 is at the
/// lowest address), then the stub-pushed vector/error_code, then the
/// CPU-pushed RIP/CS/RFLAGS.
#[repr(C)]
// Layout pushed by the exception stubs; fields are consumed by assembly
// and the crash dump, not all by Rust code.
#[allow(dead_code)]
#[derive(Default)]
pub struct ExceptionFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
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

    /// 64-bit interrupt gate, DPL 0, optional IST index (0 = none, 1 = IST1).
    fn interrupt_gate(handler: u64, ist: u8) -> Self {
        Self {
            offset_low: handler as u16,
            selector: 0x08,
            ist: ist & 0x7,
            type_attr: 0x8E,
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            zero: 0,
        }
    }
}

#[repr(C, align(16))]
struct Idt([IdtEntry; 256]);

/// Interrupt descriptor table, filled once during early init (IF=0).
static IDT: IrqLock<Idt> = IrqLock::new(Idt([IdtEntry::NULL; 256]));

pub(super) fn init_idt() {
    let mut idt = IDT.lock();
    let base = idt.0.as_mut_ptr();
    // SAFETY: whole table is owned by us and interrupts are disabled.
    unsafe {
        ptr::write_bytes(base.cast::<u8>(), 0, 256 * size_of::<IdtEntry>());
        for (i, stub) in ISR_STUBS.iter().enumerate() {
            // #DF and #PF get their own IST stack so stack faults are still
            // reported instead of escalating to a triple fault.
            let ist = if i == 8 || i == 14 { 1 } else { 0 };
            ptr::write(
                base.add(i),
                IdtEntry::interrupt_gate(*stub as usize as u64, ist),
            );
        }
        // Vectors 32..63: 32..47 are the legacy PIC lines / LAPIC timer,
        // keyboard and spurious vectors; 48..63 are the device/MSI pool.
        // Interrupt gates (0x8E: present, DPL 0, clears IF), IST 0.
        for (i, stub) in IRQ_STUBS.iter().enumerate() {
            ptr::write(
                base.add(32 + i),
                IdtEntry::interrupt_gate(*stub as usize as u64, 0),
            );
        }
        let idtr = DescriptorTablePointer {
            limit: (256 * size_of::<IdtEntry>() - 1) as u16,
            base: base as u64,
        };
        core::arch::asm!("lidt [{}]", in(reg) &idtr, options(nostack, preserves_flags));
    }
}
