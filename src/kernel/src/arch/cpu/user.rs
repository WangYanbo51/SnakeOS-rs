//! Single-CPU runner for trusted Ring 3 programs. User IRQs suspend the
//! program and return to the kernel before invoking the scheduler.
//! The exception stub saves the register prefix on IST1 (#PF) or RSP0
//! (#UD/#GP). Switch back to the original stack before calling any Rust.
use super::{gdt, interrupts_enabled, rdmsr, read_cr3, switch_cr3, wrmsr, ExceptionFrame};
use snake_user_abi::layout::{USER_BASE, USER_LIMIT};

pub const SYSCALL_TRAP: u64 = 0x100;

const EFER: u32 = 0xc0000080;
const STAR: u32 = 0xc0000081;
const LSTAR: u32 = 0xc0000082;
const FMASK: u32 = 0xc0000084;

// STAR[63:48] base for 64-bit SYSRET: CS = base + 16 = 0x23, SS = base + 8 = 0x1b.
// AMD hardware (and AMD64 APM) loads SS.sel = STAR[63:48] + 8 verbatim WITHOUT
// forcing the RPL bits to 3, while Intel forces RPL=3 (`(base + 8) | 3`). With
// base = 0x13 (instead of descriptor-aligned 0x10) both vendors produce exactly
// CS=0x23, SS=0x1b. Using 0x10 left SS=0x18 on AMD CPUs after the first SYSRET,
// so the next interrupt from ring 3 pushed ss=0x18 and tripped Context::run.
const STAR_SYSRET_BASE: u64 = 0x13;
const _: () = assert!(STAR_SYSRET_BASE + 8 == 0x1b && STAR_SYSRET_BASE + 16 == 0x23);

/// Install once per CPU after GDT/TSS setup. The user trap stub clears
/// its landing pointer before the kernel can schedule another process.
///
/// # Safety
/// Run at boot with IF clear. Only trusted programs may enter CPL3 via
/// the single-CPU runner, which supplies the active kernel landing stack.
pub(crate) unsafe fn install_syscall_gate() {
    assert!(!interrupts_enabled());
    wrmsr(STAR, (STAR_SYSRET_BASE << 48) | (0x08 << 32));
    wrmsr(LSTAR, snake_syscall_entry as *const () as u64);
    // Mask TF, IF, DF, IOPL, NT and AC before touching the kernel stack.
    wrmsr(FMASK, 0x47700);
    wrmsr(EFER, rdmsr(EFER) | 1);
}

use core::mem::{offset_of, size_of};

#[repr(C, align(16))]
#[derive(Clone)]
pub struct Context {
    pub frame: ExceptionFrame,
    pub rsp: u64,
    pub ss: u64,
    fx: [u8; 512],
    pub cr2: u64,
    pub(crate) fs_base: u64,
}

const _: () = assert!(offset_of!(Context, fx) == 22 * 8 && size_of::<ExceptionFrame>() == 20 * 8);

impl Context {
    pub fn new(rip: u64, rsp: u64) -> Self {
        let mut fx = [0; 512];
        fx[..2].copy_from_slice(&0x037fu16.to_le_bytes());
        fx[24..28].copy_from_slice(&0x1f80u32.to_le_bytes());
        Self {
            frame: ExceptionFrame {
                rip,
                cs: 0x23,
                rflags: 2,
                ..Default::default()
            },
            rsp,
            ss: 0x1b,
            fx,
            cr2: 0,
            fs_base: 0,
        }
    }

    /// SYSRET with an invalid RCX can fault at CPL0. Only return to the
    /// low user window. Preserve arithmetic flags, clear DF and force IF.
    pub fn prepare_sysret(&mut self) -> bool {
        if self.frame.vector != SYSCALL_TRAP
            || !(USER_BASE..USER_LIMIT).contains(&self.frame.rip)
            || !(USER_BASE..USER_LIMIT).contains(&self.rsp)
            || (self.frame.cs, self.ss) != (0x23, 0x1b)
        {
            return false;
        }
        self.frame.rflags = (self.frame.rflags & 0x8d5) | 0x202;
        true
    }

    /// # Safety
    /// The root must map the kernel high half and only trusted code
    /// may run. No nested entry. Dispatch IRQs only after returning.
    pub unsafe fn run(&mut self, root: u64) {
        assert!(!interrupts_enabled());
        assert_eq!((self.frame.cs, self.ss), (0x23, 0x1b));
        assert_eq!(self.frame.rflags & 0x3000, 0);
        if self.frame.vector == SYSCALL_TRAP {
            // Only a sanitized frame may take the fast return path.
            assert_eq!(self.frame.rflags & !0x8d5, 0x202);
            assert!((USER_BASE..USER_LIMIT).contains(&self.frame.rip));
            assert!((USER_BASE..USER_LIMIT).contains(&self.rsp));
        }
        // Reserve space in this thread's own kernel stack for the CPU frame
        // and register pushes. The trap stub switches stacks before Rust.
        let mut landing = [0u128; 32];
        gdt::set_rsp0(landing.as_mut_ptr().add(landing.len()) as u64);
        let kernel = read_cr3();
        const IA32_FS_BASE: u32 = 0xc0000100;
        let saved_fs = rdmsr(IA32_FS_BASE);
        debug_assert!(self.fs_base < USER_LIMIT);
        wrmsr(IA32_FS_BASE, self.fs_base);
        switch_cr3(root);
        snake_user_enter(self);
        switch_cr3(kernel);
        wrmsr(IA32_FS_BASE, saved_fs);
        gdt::set_rsp0(0);
    }
}

extern "C" {
    fn snake_syscall_entry();
    fn snake_user_enter(context: *mut Context);
}

core::arch::global_asm!(r#"
    .section .bss
    .balign 8
    .global snake_runner_rsp
snake_runner_rsp:
    .quad 0
snake_user_rsp:
    .quad 0
    .section .text
    .global snake_syscall_entry
snake_syscall_entry:
    # SYSCALL does not switch stacks. FMASK cleared IF before entry.
    mov [rip + snake_user_rsp], rsp
    mov rsp, [rip + snake_runner_rsp]
    push 0x1b
    push qword ptr [rip + snake_user_rsp]
    push r11
    push 0x23
    push rcx
    push 0
    push {syscall}
    jmp isr_common

    .global snake_user_enter
snake_user_enter:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    push rdi
    sub rsp, 512
    fxsave64 [rsp]
    mov [rip + snake_runner_rsp], rsp
    fxrstor64 [rdi + {fx}]

    # Build the same stack layout as isr_common, leaving Context intact.
    mov rsi, rdi
    sub rsp, {fx}
    mov rdi, rsp
    mov ecx, {words}
    cld
    rep movsq
    mov ax, 0x1b
    mov ds, ax
    mov es, ax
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
    cmp qword ptr [rsp], {syscall}
    jne 2f
    mov rcx, [rsp + 16]
    mov r11, [rsp + 32]
    mov rsp, [rsp + 40]
    sysretq
2:
    add rsp, 16
    iretq

    .global snake_user_trap
snake_user_trap:
    mov rsi, rsp
    mov rsp, [rip + snake_runner_rsp]
    mov qword ptr [rip + snake_runner_rsp], 0
    mov ax, 0x10
    mov ss, ax
    mov fs, ax
    mov gs, ax
    mov ds, ax
    mov es, ax
    mov rdi, [rsp + 512]
    mov rax, cr2
    mov [rdi + {cr2}], rax
    fxsave64 [rdi + {fx}]
    mov ecx, {words}
    rep movsq
    fxrstor64 [rsp]
    add rsp, 520
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
"#,syscall=const SYSCALL_TRAP,fx=const offset_of!(Context,fx),words=const offset_of!(Context,fx)/8,cr2=const offset_of!(Context,cr2));
