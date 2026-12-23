//! Low-level x86-64 support: port I/O, control registers/MSRs, our own GDT
//! (with a 64-bit TSS + IST stacks), IDT, exception handlers, recoverable
//! fault probes, the IRQ entry stubs (vectors 32..63) and the halt loop.
//!
//! After `ExitBootServices` the firmware's GDT/IDT are still loaded but are
//! firmware data we are about to treat as free or repurpose. We replace both
//! before touching anything else, and install handlers for vectors 0..32 so a
//! kernel bug produces a readable serial log (#GP/#PF RIP + CR2) instead of a
//! silent reset. Vectors 8 (#DF) and 14 (#PF) run on IST1 so a stack overflow
//! or a fault while RSP is inside the unmapped stack guard is still reported.
//!
//! Vectors 32..47 are the legacy 8259 PIC IRQ lines and the shared LAPIC
//! timer/keyboard/spurious vectors; vectors 48..63 are the device/MSI pool
//! registered through `interrupts::register_vector` (see `interrupts.rs`).
//! Their stubs save the FPU/SSE state (`fxsave`) and every general-purpose
//! register before calling `irq_dispatch`, then restore both and `iretq`. The
//! kernel is also built with `-C no-redzone=y` (`.cargo/config.toml`), so the
//! CPU-pushed interrupt frame can never clobber live locals below RSP.

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::ptr;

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
const MSR_IA32_PAT: u32 = 0x277;
const EFER_NXE: u64 = 1 << 11;
const CR0_MP: u64 = 1 << 1;
const CR0_EM: u64 = 1 << 2;
const CR0_TS: u64 = 1 << 3;
const CR0_WP: u64 = 1 << 16;
const CR4_PGE: u64 = 1 << 7;
const CR4_OSFXSR: u64 = 1 << 9;
const CR4_OSXMMEXCPT: u64 = 1 << 10;
const CR4_PCIDE: u64 = 1 << 17;
const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;

/// IA32_PAT reset value: PA0=WB, PA1=WT, PA2=UC-, PA3=UC, PA4=WB, PA5=WT,
/// PA6=UC-, PA7=UC. We reprogram PA4 to WC (0x01) so PTE PAT=1/PCD=0/PWT=0
/// selects write-combining.
const PAT_DEFAULT_WB4: u64 = 0x0007_0406_0007_0406;
const PAT_WC4: u64 = 0x0007_0401_0007_0406;

pub fn read_cr0() -> u64 {
    let value: u64;
    // SAFETY: CR0 is readable in ring 0.
    unsafe {
        core::arch::asm!("mov {}, cr0", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

fn write_cr0(value: u64) {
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

fn read_cr4() -> u64 {
    let value: u64;
    // SAFETY: CR4 is readable in ring 0.
    unsafe {
        core::arch::asm!("mov {}, cr4", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

fn write_cr4(value: u64) {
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
fn init_fpu() {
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
// CPU features: PAT, PCID, SMEP, SMAP (CPUID-detected, individually toggled)
// ---------------------------------------------------------------------------

/// CPUID.01H:EDX[16] — Page Attribute Table.
pub fn pat_supported() -> bool {
    cpuid(1, 0).3 & (1 << 16) != 0
}

/// CPUID.01H:ECX[17] — Process-Context Identifiers.
pub fn pcid_supported() -> bool {
    cpuid(1, 0).2 & (1 << 17) != 0
}

fn leaf7_ebx() -> u32 {
    if cpuid(0, 0).0 < 7 {
        return 0;
    }
    cpuid(7, 0).1
}

/// CPUID.07H:EBX[7] — Supervisor Mode Execution Prevention.
pub fn smep_supported() -> bool {
    leaf7_ebx() & (1 << 7) != 0
}

/// CPUID.07H:EBX[20] — Supervisor Mode Access Prevention.
pub fn smap_supported() -> bool {
    leaf7_ebx() & (1 << 20) != 0
}

/// True when IA32_PAT has entry 4 programmed to WC (0x01).
pub fn pat_wc_enabled() -> bool {
    if !pat_supported() {
        return false;
    }
    // SAFETY: rdmsr is ring-0 only; PAT is present on every x86-64 CPU.
    unsafe { (rdmsr(MSR_IA32_PAT) >> 32) & 0xFF == 0x01 }
}

/// Enable/disable write-combining in PAT entry 4. Returns true when the
/// requested state is active afterwards (false if PAT is unsupported).
pub fn set_pat_wc(on: bool) -> bool {
    if !pat_supported() {
        return false;
    }
    let value = if on { PAT_WC4 } else { PAT_DEFAULT_WB4 };
    // SAFETY: ring-0 MSR write during init or self-test; IF=0.
    unsafe {
        wrmsr(MSR_IA32_PAT, value);
    }
    let readback = unsafe { rdmsr(MSR_IA32_PAT) };
    let want = if on { 0x01u64 } else { 0x06u64 };
    (readback >> 32) & 0xFF == want
}

pub fn smep_enabled() -> bool {
    read_cr4() & CR4_SMEP != 0
}

/// Toggle SMEP if supported. Returns the resulting state (false when the CPU
/// lacks SMEP).
pub fn set_smep(on: bool) -> bool {
    if !smep_supported() {
        return false;
    }
    let cr4 = read_cr4();
    let want = if on { cr4 | CR4_SMEP } else { cr4 & !CR4_SMEP };
    if want != cr4 {
        write_cr4(want);
    }
    smep_enabled() == on
}

pub fn smap_enabled() -> bool {
    read_cr4() & CR4_SMAP != 0
}

/// Toggle SMAP if supported. Returns the resulting state (false when the CPU
/// lacks SMAP).
pub fn set_smap(on: bool) -> bool {
    if !smap_supported() {
        return false;
    }
    let cr4 = read_cr4();
    let want = if on { cr4 | CR4_SMAP } else { cr4 & !CR4_SMAP };
    if want != cr4 {
        write_cr4(want);
    }
    smap_enabled() == on
}

pub fn pcid_enabled() -> bool {
    read_cr4() & CR4_PCIDE != 0
}

/// Enable PCID after the final CR3 has been loaded (requires CR4.PGE first;
/// PCID is tagged into CR3[11:0], currently 0 for the single kernel space).
/// Returns true when PCID is active afterwards.
pub fn enable_pcid() -> bool {
    if !pcid_supported() {
        return false;
    }
    let cr4 = read_cr4();
    if cr4 & CR4_PGE == 0 {
        write_cr4(cr4 | CR4_PGE);
    }
    let cr4 = read_cr4();
    if cr4 & CR4_PCIDE == 0 {
        write_cr4(cr4 | CR4_PCIDE);
    }
    pcid_enabled()
}

/// Detect and enable PAT (WC entry), SMEP and SMAP where the CPU supports
/// them. PCID is enabled separately after CR3 is switched to the kernel's own
/// page tables (`enable_pcid`).
pub fn init_features() {
    if pat_supported() {
        let _ = set_pat_wc(true);
    }
    if smep_supported() {
        let _ = set_smep(true);
    }
    if smap_supported() {
        let _ = set_smap(true);
    }
}

/// Set AC (Alignment Check) in RFLAGS so supervisor data accesses to
/// user-accessible pages are allowed while SMAP is enabled.
#[inline]
#[cfg(feature = "selftest")]
pub fn stac() {
    // SAFETY: privileged only when SMAP is present; callers guard on it.
    unsafe {
        core::arch::asm!("stac", options(nostack));
    }
}

/// Clear AC in RFLAGS (default: SMAP blocks supervisor access to user pages).
#[inline]
#[cfg(feature = "selftest")]
pub fn clac() {
    // SAFETY: see `stac`.
    unsafe {
        core::arch::asm!("clac", options(nostack));
    }
}

#[derive(Clone, Copy)]
pub struct FeatureSet {
    pub pat_supported: bool,
    pub pat_enabled: bool,
    pub pcid_supported: bool,
    pub pcid_enabled: bool,
    pub smep_supported: bool,
    pub smep_enabled: bool,
    pub smap_supported: bool,
    pub smap_enabled: bool,
}

pub fn features() -> FeatureSet {
    FeatureSet {
        pat_supported: pat_supported(),
        pat_enabled: pat_wc_enabled(),
        pcid_supported: pcid_supported(),
        pcid_enabled: pcid_enabled(),
        smep_supported: smep_supported(),
        smep_enabled: smep_enabled(),
        smap_supported: smap_supported(),
        smap_enabled: smap_enabled(),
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

// ---------------------------------------------------------------------------
// GDT: kernel code (0x08), kernel data (0x10) and a 64-bit TSS (0x18)
// ---------------------------------------------------------------------------

#[repr(C, packed)]
struct DescriptorTablePointer {
    limit: u16,
    base: u64,
}

const GDT_LEN: usize = 5;

struct GdtCell(UnsafeCell<[u64; GDT_LEN]>);
// SAFETY: only written during single-threaded early init with interrupts off.
unsafe impl Sync for GdtCell {}

static GDT: GdtCell = GdtCell(UnsafeCell::new([
    0,
    // base=0 limit=0xFFFFF, access=0x9A (present, ring0, code, readable),
    // flags=0xA (granularity=4K, long mode)
    0x00AF_9A00_0000_FFFF,
    // access=0x92 (present, ring0, data, writable), flags=0xC (4K, 32-bit)
    0x00CF_9200_0000_FFFF,
    0,
    0,
]));

// 64-bit TSS layout (104 bytes):
//   0x00 reserved (4)
//   0x04 RSP0, 0x0C RSP1, 0x14 RSP2
//   0x1C reserved (8)
//   0x24 IST1 .. IST7 (7 * 8)
//   0x5C reserved (8), 0x64 reserved (2), 0x66 I/O map base (2)
const TSS_SIZE: usize = 104;
const TSS_IST1_OFFSET: usize = 0x24;
const TSS_IOMAP_OFFSET: usize = 0x66;

struct TssCell(UnsafeCell<[u8; TSS_SIZE]>);
// SAFETY: single-threaded early init only.
unsafe impl Sync for TssCell {}

static TSS: TssCell = TssCell(UnsafeCell::new([0u8; TSS_SIZE]));

#[repr(C, align(16))]
struct IstStack([u8; 8192]);

struct IstCell(UnsafeCell<IstStack>);
// SAFETY: only accessed by the CPU on #DF/#PF and early init.
unsafe impl Sync for IstCell {}

static IST1_STACK: IstCell = IstCell(UnsafeCell::new(IstStack([0; 8192])));

unsafe fn init_tss() {
    let tss = TSS.0.get().cast::<u8>();
    ptr::write_bytes(tss, 0, TSS_SIZE);
    let ist1_top = (IST1_STACK.0.get().cast::<u8>() as u64 + 8192) & !0xF;
    ptr::write_unaligned(tss.add(TSS_IST1_OFFSET).cast::<u64>(), ist1_top);
    // Point the I/O permission bitmap past the TSS end: no bitmap present.
    ptr::write_unaligned(tss.add(TSS_IOMAP_OFFSET).cast::<u16>(), TSS_SIZE as u16);
}

fn init_gdt() {
    let tss_base = TSS.0.get().cast::<u8>() as u64;
    let limit = (TSS_SIZE - 1) as u64;
    // Available 64-bit TSS system descriptor: access 0x89, L=0, G=0.
    let tss_low = (limit & 0xFFFF)
        | ((tss_base & 0x00FF_FFFF) << 16)
        | (0x89u64 << 40)
        | (((limit >> 16) & 0xF) << 48)
        | (((tss_base >> 24) & 0xFF) << 56);
    let tss_high = (tss_base >> 32) & 0xFFFF_FFFF;

    let gdt = GDT.0.get().cast::<u64>();
    // SAFETY: GDT is ours; TSS descriptor occupies slots 3+4 (16 bytes).
    unsafe {
        ptr::write(gdt.add(3), tss_low);
        ptr::write(gdt.add(4), tss_high);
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
            "mov eax, 0x18",
            "ltr ax",
            out("eax") _,
            options(preserves_flags),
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
    "#
);

// IRQ stubs for the external interrupts: vectors 32..63. Each stub pushes a
// dummy error code plus its vector number so the stack layout matches
// `ExceptionFrame`, then `irq_common` saves the FPU/SSE state and all
// general-purpose registers, calls `irq_dispatch(frame)` and restores
// everything before `iretq`. Interrupt gates clear IF, so handlers never nest.
//
// FPU/SSE state is saved per thread: the stubs read `CURRENT_FX_PTR` (kept in
// sync with the running thread by the scheduler in `thread.rs`) at entry and
// again at exit. A thread preempted inside `irq_dispatch` therefore gets its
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
    "#
);

// Tiny fault-probe stubs used by the paging self-test. The recover labels are
// entered via the exception handler redirecting the saved RIP, so the stack
// and all other registers are exactly as they were before the faulting
// instruction.
global_asm!(
    r#"
    .section .text
    .global probe_write_asm
    probe_write_asm:
        mov byte ptr [rdi], 0
        xor eax, eax
        ret

    .global probe_write_recover
    probe_write_recover:
        mov eax, 1
        ret

    .global probe_exec_asm
    probe_exec_asm:
        call rdi
        xor eax, eax
        ret

    .global probe_exec_recover
    probe_exec_recover:
        add rsp, 8
        mov eax, 1
        ret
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

#[cfg(feature = "selftest")]
    fn probe_write_asm(addr: u64) -> u64;
#[cfg(feature = "selftest")]
    fn probe_write_recover();
#[cfg(feature = "selftest")]
    fn probe_exec_asm(addr: u64) -> u64;
#[cfg(feature = "selftest")]
    fn probe_exec_recover();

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
    irq32, irq33, irq34, irq35, irq36, irq37, irq38, irq39, irq40, irq41, irq42, irq43, irq44, irq45,
    irq46, irq47, irq48, irq49, irq50, irq51, irq52, irq53, irq54, irq55, irq56, irq57, irq58, irq59,
    irq60, irq61, irq62, irq63,
];

static ISR_STUBS: [unsafe extern "C" fn(); 32] = [
    isr0, isr1, isr2, isr3, isr4, isr5, isr6, isr7, isr8, isr9, isr10, isr11, isr12, isr13, isr14,
    isr15, isr16, isr17, isr18, isr19, isr20, isr21, isr22, isr23, isr24, isr25, isr26, isr27, isr28,
    isr29, isr30, isr31,
];

/// Saved register state + CPU exception frame as laid out by `isr_common`.
/// Push order: rax, rcx, rdx, rbx, rbp, rsi, rdi, r8..r15 (so r15 is at the
/// lowest address), then the stub-pushed vector/error_code, then the
/// CPU-pushed RIP/CS/RFLAGS.
#[repr(C)]
#[allow(dead_code)]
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

// ---------------------------------------------------------------------------
// Recoverable fault probes (for the page-protection self-test)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
#[cfg(feature = "selftest")]
pub struct ProbeOutcome {
    pub caught: bool,
    pub error_code: u64,
    pub cr2: u64,
}

struct ProbeState {
    active: bool,
    recovery: u64,
    caught: bool,
    error_code: u64,
    cr2: u64,
}

struct ProbeCell(UnsafeCell<ProbeState>);
// SAFETY: single-threaded, interrupts stay disabled; only the exception
// handler touches it while a probe is armed.
unsafe impl Sync for ProbeCell {}

static PROBE: ProbeCell = ProbeCell(UnsafeCell::new(ProbeState {
    active: false,
    recovery: 0,
    caught: false,
    error_code: 0,
    cr2: 0,
}));

#[cfg(feature = "selftest")]
unsafe fn probe_arm(recovery: u64) {
    let s = PROBE.0.get();
    (*s).active = true;
    (*s).recovery = recovery;
    (*s).caught = false;
    (*s).error_code = 0;
    (*s).cr2 = 0;
}

#[cfg(feature = "selftest")]
unsafe fn probe_finish(ret: u64) -> ProbeOutcome {
    let s = PROBE.0.get();
    let outcome = ProbeOutcome {
        caught: ret != 0 && (*s).caught,
        error_code: (*s).error_code,
        cr2: (*s).cr2,
    };
    (*s).active = false;
    outcome
}

/// Write one byte to `addr`; if it causes #PF, catch it and return normally.
#[cfg(feature = "selftest")]
pub fn probe_write_byte(addr: u64) -> ProbeOutcome {
    let recover: unsafe extern "C" fn() = probe_write_recover;
    unsafe {
        probe_arm(recover as usize as u64);
        let ret = probe_write_asm(addr);
        probe_finish(ret)
    }
}

/// Call `addr`; if instruction fetch faults (NX / non-present), catch it.
#[cfg(feature = "selftest")]
pub fn probe_exec(addr: u64) -> ProbeOutcome {
    let recover: unsafe extern "C" fn() = probe_exec_recover;
    unsafe {
        probe_arm(recover as usize as u64);
        let ret = probe_exec_asm(addr);
        probe_finish(ret)
    }
}

/// If a probe is armed, record the fault and return the recovery RIP.
unsafe fn probe_handle(cr2: u64, error_code: u64) -> Option<u64> {
    let s = PROBE.0.get();
    if !(*s).active {
        return None;
    }
    (*s).caught = true;
    (*s).error_code = error_code;
    (*s).cr2 = cr2;
    Some((*s).recovery)
}

// ---------------------------------------------------------------------------
// Crash output (raw COM1, independent of the logging subsystem)
// ---------------------------------------------------------------------------
//
// Exception handlers must not go through `log`/console/heap: the fault may
// have happened while those were mid-update (or with the framebuffer busy).
// These helpers write plain bytes straight to COM1, which `serial::init`
// already programmed before the IDT is loaded, and never allocate.

const CRASH_COM1: u16 = 0x3F8;

fn crash_putc(b: u8) {
    let mut spins = 0u32;
    // Bounded wait for the transmitter holding register; a broken/absent UART
    // must not hang the crash path forever.
    while spins < 100_000 {
        // SAFETY: ring-0 port I/O on the legacy COM1 LSR.
        if unsafe { inb(CRASH_COM1 + 5) } & 0x20 != 0 {
            break;
        }
        spins += 1;
    }
    // SAFETY: ring-0 port I/O on the legacy COM1 data register.
    unsafe { outb(CRASH_COM1, b) };
}

fn crash_str(s: &str) {
    for &b in s.as_bytes() {
        crash_putc(b);
    }
}

fn crash_hex(mut v: u64) {
    crash_str("0x");
    let mut buf = [0u8; 16];
    let mut len = 0usize;
    if v == 0 {
        crash_putc(b'0');
        return;
    }
    while v != 0 {
        let d = (v & 0xF) as u8;
        buf[len] = if d < 10 { b'0' + d } else { b'a' + d - 10 };
        len += 1;
        v >>= 4;
    }
    while len > 0 {
        len -= 1;
        crash_putc(buf[len]);
    }
}

fn crash_dec(mut v: u64) {
    let mut buf = [0u8; 20];
    let mut len = 0usize;
    if v == 0 {
        crash_putc(b'0');
        return;
    }
    while v != 0 {
        buf[len] = b'0' + (v % 10) as u8;
        len += 1;
        v /= 10;
    }
    while len > 0 {
        len -= 1;
        crash_putc(buf[len]);
    }
}

#[no_mangle]
pub extern "C" fn exception_handler(frame: *mut ExceptionFrame) {
    // SAFETY: `frame` points at our own stack layout built in `isr_common`.
    let f = unsafe { &mut *frame };
    let cr2 = read_cr2();

    if f.vector == 14 {
        if let Some(recovery) = unsafe { probe_handle(cr2, f.error_code) } {
            f.rip = recovery;
            return;
        }
        let err = f.error_code;
        let p = err & 1 != 0;
        let w = err & 2 != 0;
        let u = err & 4 != 0;
        let rsvd = err & 8 != 0;
        let fetch = err & 0x10 != 0;
        let access = if fetch {
            "instruction fetch"
        } else if w {
            "write"
        } else {
            "read"
        };
        crash_str("\n[kernel] !!! PAGE FAULT !!!\n[kernel] #PF ");
        crash_str(access);
        crash_str(" at cr2=");
        crash_hex(cr2);
        crash_str(" (");
        crash_str(if p { "protection violation" } else { "non-present page" });
        crash_str(") rip=");
        crash_hex(f.rip);
        crash_str(" err=");
        crash_hex(err);
        crash_str(" [P=");
        crash_dec(u64::from(p));
        crash_str(" W=");
        crash_dec(u64::from(w));
        crash_str(" U=");
        crash_dec(u64::from(u));
        crash_str(" RSVD=");
        crash_dec(u64::from(rsvd));
        crash_str(" I/D=");
        crash_dec(u64::from(fetch));
        crash_str("] cs=");
        crash_hex(f.cs);
        crash_str(" rflags=");
        crash_hex(f.rflags);
        crash_str("\n");
        halt_loop();
    }

    crash_str("\n[kernel] !!! CPU EXCEPTION !!!\n[kernel] vector=");
    crash_dec(f.vector);
    crash_str(" error=");
    crash_hex(f.error_code);
    crash_str(" rip=");
    crash_hex(f.rip);
    crash_str(" cs=");
    crash_hex(f.cs);
    crash_str(" rflags=");
    crash_hex(f.rflags);
    crash_str(" cr2=");
    crash_hex(cr2);
    crash_str("\n");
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

struct IdtCell(UnsafeCell<Idt>);
// SAFETY: single-threaded kernel, interrupts remain disabled while we install it.
unsafe impl Sync for IdtCell {}

static IDT: IdtCell = IdtCell(UnsafeCell::new(Idt([IdtEntry::NULL; 256])));

fn init_idt() {
    let base = IDT.0.get().cast::<IdtEntry>();
    // SAFETY: whole table is owned by us and interrupts are disabled.
    unsafe {
        ptr::write_bytes(base.cast::<u8>(), 0, 256 * size_of::<IdtEntry>());
        for (i, stub) in ISR_STUBS.iter().enumerate() {
            // #DF and #PF get their own IST stack so stack faults are still
            // reported instead of escalating to a triple fault.
            let ist = if i == 8 || i == 14 { 1 } else { 0 };
            ptr::write(base.add(i), IdtEntry::interrupt_gate(*stub as u64, ist));
        }
        // Vectors 32..63: 32..47 are the legacy PIC lines / LAPIC timer,
        // keyboard and spurious vectors; 48..63 are the device/MSI pool.
        // Interrupt gates (0x8E: present, DPL 0, clears IF), IST 0.
        for (i, stub) in IRQ_STUBS.iter().enumerate() {
            ptr::write(base.add(32 + i), IdtEntry::interrupt_gate(*stub as u64, 0));
        }
        let idtr = DescriptorTablePointer {
            limit: (256 * size_of::<IdtEntry>() - 1) as u16,
            base: base as u64,
        };
        core::arch::asm!("lidt [{}]", in(reg) &idtr, options(nostack, preserves_flags));
    }
}

/// Install our GDT (with TSS) and IDT. Call once, early, with interrupts off.
pub fn init() {
    init_fpu();
    unsafe {
        init_tss();
    }
    init_gdt();
    init_idt();
    init_features();
}
