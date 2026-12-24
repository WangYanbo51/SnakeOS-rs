//! Single-CPU, interrupts-off runner for trusted Ring 3 boot fixtures.
//! The exception stub saves the register prefix on IST1 (#PF) or RSP0
//! (#UD/#GP). Switch back to the original stack before calling any Rust.
use super::{interrupts_enabled, read_cr3, switch_cr3, ExceptionFrame};
use core::mem::{offset_of, size_of};

#[repr(C, align(16))]
pub struct Context {
    pub frame: ExceptionFrame,
    pub rsp: u64,
    pub ss: u64,
    fx: [u8; 512],
    pub cr2: u64,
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
        }
    }

    /// # Safety
    /// The root must map the kernel high half and only trusted test code
    /// may run. No IRQ scheduling, nested entry or external user contexts.
    pub unsafe fn run(&mut self, root: u64) {
        assert!(!interrupts_enabled());
        assert_eq!((self.frame.cs, self.ss), (0x23, 0x1b));
        assert_eq!(self.frame.rflags & 0x3200, 0);
        let kernel = read_cr3();
        switch_cr3(root);
        snake_user_enter(self);
        switch_cr3(kernel);
    }
}

extern "C" {
    fn snake_user_enter(context: *mut Context);
}

core::arch::global_asm!(r#"
    .section .bss
    .balign 8
    .global snake_runner_rsp
snake_runner_rsp:
    .quad 0
    .section .text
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
"#,fx=const offset_of!(Context,fx),words=const offset_of!(Context,fx)/8,cr2=const offset_of!(Context,cr2));
