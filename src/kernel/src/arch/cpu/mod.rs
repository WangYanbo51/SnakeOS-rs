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
//!
//! Layout: `io` holds port I/O, control registers/MSRs/CPUID, TLB and
//! interrupt-flag control, FPU setup and the halt loop; `features` holds
//! PAT/PCID/SMEP/SMAP detection and toggling; `gdt` owns the GDT, TSS and
//! IST1 stack; `idt` owns the IDT and the exception/IRQ assembly stubs;
//! `probe` holds the recoverable fault probes (self-test builds); `crash`
//! writes raw COM1 crash output and implements `exception_handler`. Every
//! public item is re-exported here so `arch::cpu::*` stays the single entry
//! point.

mod crash;
mod features;
pub(crate) use features::hardware_random;
mod gdt;
mod idt;
mod io;
mod probe;
pub mod user;

#[allow(unused_imports)]
pub use crash::exception_handler;
#[cfg(feature = "selftest")]
#[allow(unused_imports)]
pub use features::{clac, stac};
#[allow(unused_imports)]
pub use features::{
    enable_pcid, features, init_features, pat_supported, pat_wc_enabled, pcid_enabled,
    pcid_supported, set_pat_wc, set_smap, set_smep, smap_enabled, smap_supported, smep_enabled,
    smep_supported, FeatureSet,
};
pub use idt::set_current_fx_ptr;
#[allow(unused_imports)]
pub use idt::ExceptionFrame;
#[allow(unused_imports)]
pub use io::{
    apic_supported, cpuid, enable_nx_and_wp, halt_loop, inb, inl, interrupts_enabled, invlpg,
    irq_restore, irq_save, nx_enabled, outb, outl, outw, rdmsr, read_cr0, read_cr2, read_cr3, sti,
    switch_cr3, wp_enabled, wrmsr, x2apic_supported,
};
#[cfg(feature = "selftest")]
#[allow(unused_imports)]
pub use probe::{probe_exec, probe_write_byte, ProbeOutcome};

/// Install our GDT (with TSS) and IDT. Call once, early, with interrupts off.
pub fn init() {
    io::init_fpu();
    // SAFETY: single-threaded early init with IF=0 and a valid boot stack.
    unsafe {
        gdt::init_tss();
    }
    gdt::init_gdt();
    idt::init_idt();
    features::init_features();
}
