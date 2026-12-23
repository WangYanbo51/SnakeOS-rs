//! x86-64 architecture and platform support: CPU features, interrupts,
//! paging/virtual memory, and ACPI/APIC/HPET platform tables.

pub mod acpi;
pub mod apic;
pub mod cpu;
pub mod hpet;
pub mod interrupts;
pub mod paging;
pub mod rtc;
pub mod sync;
pub mod vmem;
