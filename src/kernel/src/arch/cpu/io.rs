//! x86-64 port I/O, control registers/MSRs/CPUID, TLB and interrupt flag
//! control, FPU setup and the halt loop.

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

#[inline]
pub unsafe fn outw(port: u16, value: u16) {
    core::arch::asm!("out dx, ax", in("dx") port, in("ax") value,
        options(nomem, nostack, preserves_flags));
}

#[inline]
pub unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    core::arch::asm!("in eax, dx", in("dx") port, out("eax") value,
        options(nomem, nostack, preserves_flags));
    value
}

#[inline]
pub unsafe fn outl(port: u16, value: u32) {
    core::arch::asm!("out dx, eax", in("dx") port, in("eax") value,
        options(nomem, nostack, preserves_flags));
}
// ---------------------------------------------------------------------------
// Control registers / MSRs / TLB
// ---------------------------------------------------------------------------

const MSR_IA32_EFER: u32 = 0xC000_0080;
pub(super) const MSR_IA32_PAT: u32 = 0x277;
const EFER_NXE: u64 = 1 << 11;
const CR0_MP: u64 = 1 << 1;
const CR0_EM: u64 = 1 << 2;
const CR0_TS: u64 = 1 << 3;
pub(super) const CR0_WP: u64 = 1 << 16;
pub(super) const CR4_PGE: u64 = 1 << 7;
const CR4_OSFXSR: u64 = 1 << 9;
const CR4_OSXMMEXCPT: u64 = 1 << 10;
pub(super) const CR4_PCIDE: u64 = 1 << 17;
pub(super) const CR4_SMEP: u64 = 1 << 20;
pub(super) const CR4_SMAP: u64 = 1 << 21;


pub fn read_cr0() -> u64 {
    let value: u64;
    // SAFETY: CR0 is readable in ring 0.
    unsafe {
        core::arch::asm!("mov {}, cr0", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub(super) fn write_cr0(value: u64) {
    // SAFETY: called from ring 0 with interrupts disabled during kernel init.
    unsafe {
        core::arch::asm!("mov cr0, {}", in(reg) value, options(nostack, preserves_flags));
    }
}

pub fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: CR3 is readable in ring 0.
    unsafe {
        core::arch::asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

fn write_cr3(value: u64) {
    // SAFETY: `value` is a physical address of a fully populated PML4 page.
    unsafe {
        core::arch::asm!("mov cr3, {}", in(reg) value, options(nostack, preserves_flags));
    }
}

pub(super) fn read_cr4() -> u64 {
    let value: u64;
    // SAFETY: CR4 is readable in ring 0.
    unsafe {
        core::arch::asm!("mov {}, cr4", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub(super) fn write_cr4(value: u64) {
    // SAFETY: called from ring 0 with interrupts disabled during kernel init.
    unsafe {
        core::arch::asm!("mov cr4, {}", in(reg) value, options(nostack, preserves_flags));
    }
}

pub fn read_cr2() -> u64 {
    let value: u64;
    // SAFETY: CR2 is readable in ring 0.
    unsafe {
        core::arch::asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub unsafe fn rdmsr(msr: u32) -> u64 {
    let lo: u32;
    let hi: u32;
    core::arch::asm!(
        "rdmsr",
        in("ecx") msr,
        out("eax") lo,
        out("edx") hi,
        options(nomem, nostack, preserves_flags)
    );
    ((hi as u64) << 32) | lo as u64
}

pub unsafe fn wrmsr(msr: u32, value: u64) {
    core::arch::asm!(
        "wrmsr",
        in("ecx") msr,
        in("eax") value as u32,
        in("edx") (value >> 32) as u32,
        options(nostack, preserves_flags)
    );
}

/// Execute `CPUID` and return `(eax, ebx, ecx, edx)`. `rbx` is saved and
/// restored around the instruction because LLVM reserves it as a register.
pub fn cpuid(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    let eax: u32;
    let ebx: u32;
    let ecx: u32;
    let edx: u32;
    // SAFETY: cpuid is available on every x86-64 CPU.
    unsafe {
        core::arch::asm!(
            "mov {tmp:r}, rbx",
            "cpuid",
            "xchg {tmp:r}, rbx",
            tmp = out(reg) ebx,
            inout("eax") leaf => eax,
            inout("ecx") subleaf => ecx,
            out("edx") edx,
            options(nostack, preserves_flags),
        );
    }
    (eax, ebx, ecx, edx)
}

/// CPUID.01H:EDX[9] — a local APIC is present on this CPU.
pub fn apic_supported() -> bool {
    cpuid(1, 0).3 & (1 << 9) != 0
}

/// CPUID.01H:ECX[21] — x2APIC mode (MSR-based APIC access) is supported.
pub fn x2apic_supported() -> bool {
    cpuid(1, 0).2 & (1 << 21) != 0
}

/// Invalidate one 4 KiB translation.
pub fn invlpg(vaddr: u64) {
    // SAFETY: privileged instruction; only called with interrupts off.
    unsafe {
        core::arch::asm!("invlpg [{}]", in(reg) vaddr, options(nostack, preserves_flags));
    }
}

/// Enable `IA32_EFER.NXE` and `CR0.WP` so NX bits and read-only pages are
/// enforced even in ring 0. Must run before loading a page table that uses NX.
pub fn enable_nx_and_wp() {
    // SAFETY: EFER/CR0 writes are ring-0 only; interrupts are off and CR0.PG /
    // EFER.LME already active from the boot hand-off.
    unsafe {
        let efer = rdmsr(MSR_IA32_EFER);
        if efer & EFER_NXE == 0 {
            wrmsr(MSR_IA32_EFER, efer | EFER_NXE);
        }
        let cr0 = read_cr0();
        if cr0 & CR0_WP == 0 {
            write_cr0(cr0 | CR0_WP);
        }
    }
}

pub fn nx_enabled() -> bool {
    // SAFETY: rdmsr is ring-0 only.
    unsafe { rdmsr(MSR_IA32_EFER) & EFER_NXE != 0 }
}

pub fn wp_enabled() -> bool {
    read_cr0() & CR0_WP != 0
}

/// Load a fresh address space. Clearing CR4.PGE before writing CR3 makes the
/// CR3 load flush *all* TLB entries, including firmware mappings that may
/// have been marked global. PGE stays disabled until later milestones.
pub fn switch_cr3(root: u64) {
    // SAFETY: `root` is the physical PML4 of our fully built page table tree.
    let cr4 = read_cr4();
    if cr4 & CR4_PGE != 0 {
        write_cr4(cr4 & !CR4_PGE);
    }
    write_cr3(root);
}

// ---------------------------------------------------------------------------
// Interrupt flag control
// ---------------------------------------------------------------------------

/// Enable maskable interrupts. Only call once all IF=0-only init is done.
#[inline]
pub fn sti() {
    // SAFETY: ring-0 instruction; no `nomem` so the compiler treats it as a
    // barrier and does not move memory accesses across the enable.
    unsafe {
        core::arch::asm!("sti", options(nostack));
    }
}

#[inline]
#[allow(dead_code)]
pub fn interrupts_enabled() -> bool {
    let flags: u64;
    // SAFETY: pushfq/popfq are unprivileged and net-zero on the stack.
    unsafe {
        core::arch::asm!("pushfq", "pop {}", out(reg) flags, options(nostack));
    }
    flags & (1 << 9) != 0
}

/// Disable interrupts and report whether they were enabled beforehand.
/// Kept in a single asm block so no compiler-generated code can run between
/// reading RFLAGS and clearing IF.
#[inline]
pub fn irq_save() -> bool {
    let flags: u64;
    // SAFETY: as above; `cli` is ring-0.
    unsafe {
        core::arch::asm!("pushfq", "pop {}", "cli", out(reg) flags, options(nostack));
    }
    flags & (1 << 9) != 0
}

/// Re-enable interrupts if `irq_save` found them enabled.
#[inline]
pub fn irq_restore(was_enabled: bool) {
    if was_enabled {
        sti();
    }
}

/// Make sure the FPU/SSE state is usable by `fxsave`/`fxrstor` in the IRQ
/// stubs: CR0.EM=0, CR0.MP=1, CR0.TS=0, CR4.OSFXSR=1, CR4.OSXMMEXCPT=1.
pub(super) fn init_fpu() {
    // SAFETY: ring-0 CR0/CR4 writes during early single-threaded init.
    let cr0 = read_cr0();
    let want0 = (cr0 & !(CR0_EM | CR0_TS)) | CR0_MP;
    if want0 != cr0 {
        write_cr0(want0);
    }
    let cr4 = read_cr4();
    let want4 = cr4 | CR4_OSFXSR | CR4_OSXMMEXCPT;
    if want4 != cr4 {
        write_cr4(want4);
    }
}

// ---------------------------------------------------------------------------
// Halt loop
// ---------------------------------------------------------------------------

/// Stop the CPU with interrupts disabled (useful for post-crash inspection in
/// QEMU).
pub fn halt_loop() -> ! {
    loop {
        // SAFETY: cli + hlt are always valid in ring 0.
        unsafe {
            core::arch::asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}
