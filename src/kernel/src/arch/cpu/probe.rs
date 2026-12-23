//! Recoverable fault probes for the page-protection self-test.

use core::arch::global_asm;

use crate::arch::sync::IrqLock;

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
#[cfg(feature = "selftest")]
extern "C" {
    #[cfg(feature = "selftest")]
    fn probe_write_asm(addr: u64) -> u64;
    #[cfg(feature = "selftest")]
    fn probe_write_recover();
    #[cfg(feature = "selftest")]
    fn probe_exec_asm(addr: u64) -> u64;
    #[cfg(feature = "selftest")]
    fn probe_exec_recover();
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

/// Recoverable-fault probe state: armed before the faulting access, read and
/// updated by the exception handler, inspected after the fault returns.
static PROBE: IrqLock<ProbeState> = IrqLock::new(ProbeState {
    active: false,
    recovery: 0,
    caught: false,
    error_code: 0,
    cr2: 0,
});

#[cfg(feature = "selftest")]
unsafe fn probe_arm(recovery: u64) {
    let mut s = PROBE.lock();
    s.active = true;
    s.recovery = recovery;
    s.caught = false;
    s.error_code = 0;
    s.cr2 = 0;
}

#[cfg(feature = "selftest")]
unsafe fn probe_finish(ret: u64) -> ProbeOutcome {
    let mut s = PROBE.lock();
    let outcome = ProbeOutcome {
        caught: ret != 0 && s.caught,
        error_code: s.error_code,
        cr2: s.cr2,
    };
    s.active = false;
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
pub(super) unsafe fn probe_handle(cr2: u64, error_code: u64) -> Option<u64> {
    let mut s = PROBE.lock();
    if !s.active {
        return None;
    }
    s.caught = true;
    s.error_code = error_code;
    s.cr2 = cr2;
    Some(s.recovery)
}
