//! CPU feature detection and toggling: PAT write-combining, PCID, SMEP, SMAP.

use super::io::{
    cpuid, rdmsr, read_cr4, write_cr4, wrmsr, CR4_PCIDE, CR4_PGE, CR4_SMAP, CR4_SMEP, MSR_IA32_PAT,
};

/// IA32_PAT reset value: PA0=WB, PA1=WT, PA2=UC-, PA3=UC, PA4=WB, PA5=WT,
/// PA6=UC-, PA7=UC. We reprogram PA4 to WC (0x01) so PTE PAT=1/PCD=0/PWT=0
/// selects write-combining.
const PAT_DEFAULT_WB4: u64 = 0x0007_0406_0007_0406;
const PAT_WC4: u64 = 0x0007_0401_0007_0406;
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
    // Best effort: when a feature cannot be enabled the kernel keeps its
    // existing behaviour (UC fallback for PAT, no SMEP/SMAP protection) and
    // the probe results reported at boot show what is active.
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

/// None means unsupported. A transient failure never publishes a partial block.
pub(crate) fn hardware_random(bytes: &mut [u8]) -> Option<bool> {
    if cpuid(1, 0).2 & (1 << 30) == 0 {
        return None;
    }
    for chunk in bytes.chunks_mut(8) {
        let mut value = 0;
        // SAFETY: CPUID above established RDRAND support on this CPU.
        if !(0..10).any(|_| unsafe { core::arch::x86_64::_rdrand64_step(&mut value) } == 1) {
            return Some(false);
        }
        chunk.copy_from_slice(&value.to_le_bytes()[..chunk.len()]);
    }
    Some(true)
}
