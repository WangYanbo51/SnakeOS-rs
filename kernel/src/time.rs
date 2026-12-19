//! TSC-based busy waiting. Before we have a timer interrupt this is enough to
//! pace the render loop; the delay is in TSC cycles, so it is wall-clock only
//! if TSC is invariant (true on any modern x86-64 and on QEMU).

#[inline]
pub fn rdtsc() -> u64 {
    // SAFETY: rdtsc is unconditionally available on x86-64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Spin until at least `cycles` TSC ticks have elapsed.
pub fn delay_cycles(cycles: u64) {
    let start = rdtsc();
    while rdtsc().wrapping_sub(start) < cycles {
        core::hint::spin_loop();
    }
}
