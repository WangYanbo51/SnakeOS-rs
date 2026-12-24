//! Process operations on a stopped user context. The caller must switch
//! away from the faulting root before dropping returned resources.
use crate::mm::address_space::AddressSpace;
use snake_logic::process::ProcessTable;
use snake_user_abi::{status, Errno};

pub enum FaultAction {
    Retry,
    Exited(AddressSpace),
}

/// Called only for a confirmed user-mode #PF. PID 1 shutdown belongs to
/// the scheduler, which must handle it separately if exit returns EPERM.
pub fn page_fault(
    table: &mut ProcessTable<AddressSpace>,
    pid: i64,
    addr: u64,
    code: u64,
) -> Result<FaultAction, Errno> {
    match table.live_mut(pid)?.user_fault(addr, code) {
        Ok(()) => Ok(FaultAction::Retry),
        Err(_) => table
            .exit(pid, status::faulted(14))
            .map(FaultAction::Exited),
    }
}

/// Dispatch synchronous traps after the kernel stack and CR3 are restored.
/// Only exceptions captured by the Ring 3 runner may reach this path.
#[cfg(feature = "selftest")]
fn dispatch(
    table: &mut ProcessTable<AddressSpace>,
    pid: i64,
    ctx: &crate::arch::cpu::user::Context,
) -> Result<FaultAction, Errno> {
    match ctx.frame.vector {
        14 => page_fault(table, pid, ctx.cr2, ctx.frame.error_code),
        6 | 13 => table
            .exit(pid, status::faulted(ctx.frame.vector as u8))
            .map(FaultAction::Exited),
        _ => unreachable!("unexpected fixture exception"),
    }
}

#[cfg(feature = "selftest")]
fn exercise() -> Result<(), Errno> {
    use snake_user_abi::{
        errno::{ECHILD, EFAULT},
        layout::{PAGE_SIZE, USER_STACK_BASE, USER_STACK_TOP},
    };
    let mut table = ProcessTable::new(AddressSpace::new()?)?;
    let child = table.spawn(1, AddressSpace::new)?;
    assert!(matches!(
        page_fault(&mut table, child, USER_STACK_BASE, 0x06)?,
        FaultAction::Retry
    ));
    assert_eq!(table.try_wait(1, child, |_, _| unreachable!())?, None);
    table.live_mut(child)?.fail_next_frame = true;
    let FaultAction::Exited(resources) =
        page_fault(&mut table, child, USER_STACK_BASE + PAGE_SIZE, 0x04)?
    else {
        return Err(EFAULT);
    };
    drop(resources);

    // An invalid second page must preserve both the prefix and the zombie.
    let bad = USER_STACK_TOP - 2;
    table.live_mut(1)?.write_record(bad, &[7, 8])?;
    assert_eq!(
        table.try_wait(1, child, |parent, raw| parent
            .write_record(bad, &raw.to_le_bytes())),
        Err(EFAULT)
    );
    let mut prefix = [0; 2];
    assert_eq!(table.live_mut(1)?.copy_from_user(bad, &mut prefix)?, 2);
    assert_eq!(prefix, [7, 8]);

    let good = USER_STACK_BASE + PAGE_SIZE - 2;
    let pid = table.try_wait(1, -1, |parent, raw| {
        parent.write_record(good, &raw.to_le_bytes())
    })?;
    assert_eq!(pid, Some(child));
    let mut buf = [0; 4];
    assert_eq!(table.live_mut(1)?.copy_from_user(good, &mut buf)?, 4);
    assert_eq!(i32::from_le_bytes(buf), status::faulted(14));
    assert_eq!(table.try_wait(1, child, |_, _| unreachable!()), Err(ECHILD));
    Ok(())
}

#[cfg(feature = "selftest")]
pub fn selftest() -> crate::error::Result<()> {
    let free = || crate::mm::heap::with_phys(|p| p.stats().free_pages).unwrap();
    let before = free();
    exercise().map_err(|_| crate::error::Error::corrupt("process table exercise"))?;
    assert_eq!(free(), before);
    crate::report!("proc.table", "ok");
    ring3().map_err(|_| crate::error::Error::corrupt("ring3 fixture"))?;
    assert_eq!(free(), before);
    crate::report!("user.ring3", "ok");
    Ok(())
}

#[cfg(feature = "selftest")]
fn ring3() -> Result<(), Errno> {
    use crate::arch::cpu::{read_cr3, user::Context};
    use snake_user_abi::layout::{USER_MMAP_BASE as CODE, USER_STACK_TOP as TOP};
    // mov eax,42; movd xmm1,eax; push rax; pop rbx; movd ecx,xmm1; ud2
    const STACK: &[u8] = &[
        0xb8, 42, 0, 0, 0, 0x66, 0x0f, 0x6e, 0xc8, 0x50, 0x5b, 0x66, 0x0f, 0x7e, 0xc9, 0x0f, 0x0b,
    ];
    // mov byte ptr [rip],0; ud2. Write to RX must fault before UD2.
    const READ_ONLY: &[u8] = &[0xc6, 0x05, 0, 0, 0, 0, 0, 0x0f, 0x0b];
    let kernel = read_cr3();
    let mut table = ProcessTable::new(AddressSpace::new()?)?;
    let pid = table.spawn(1, AddressSpace::new)?;
    let mut ctx = Context::new(CODE, TOP);
    let space = table.live_mut(pid)?;
    space.install_fixture(STACK)?;
    // SAFETY: only these fixed straight-line instructions run with IF=0.
    unsafe {
        space.run_fixture(&mut ctx);
    }
    assert_eq!(read_cr3(), kernel);
    assert_eq!((ctx.frame.cs, ctx.ss, ctx.rsp), (0x23, 0x1b, TOP));
    assert_eq!(
        (ctx.frame.vector, ctx.frame.error_code, ctx.cr2),
        (14, 6, TOP - 8)
    );
    assert_eq!(ctx.frame.rip, CODE + 9);
    assert!(matches!(
        dispatch(&mut table, pid, &ctx)?,
        FaultAction::Retry
    ));
    let space = table.live_mut(pid)?;
    // SAFETY: retry the verified PUSH in the same fixture.
    unsafe {
        space.run_fixture(&mut ctx);
    }
    assert_eq!(read_cr3(), kernel);
    assert_eq!(
        (ctx.frame.vector, ctx.frame.rip, ctx.rsp),
        (6, CODE + 15, TOP)
    );
    assert_eq!((ctx.frame.rbx, ctx.frame.rcx), (42, 42));
    let mut word = [0; 8];
    assert_eq!(space.copy_from_user(TOP - 8, &mut word)?, 8);
    assert_eq!(u64::from_le_bytes(word), 42);
    finish(&mut table, pid, &ctx, 6)?;

    // STD; CLI; UD2. CLI must raise #GP at CPL3, and the entry stub
    // must clear DF before copying the saved register frame.
    const PRIVILEGED: &[u8] = &[0xfd, 0xfa, 0x0f, 0x0b];
    for (code, vector) in [(READ_ONLY, 14), (PRIVILEGED, 13), (STACK, 14)] {
        let pid = table.spawn(1, AddressSpace::new)?;
        let space = table.live_mut(pid)?;
        space.install_fixture(code)?;
        let mut ctx = Context::new(CODE, TOP);
        // SAFETY: all three fixtures are bounded and end in a synchronous trap.
        unsafe {
            space.run_fixture(&mut ctx);
        }
        assert_eq!(read_cr3(), kernel);
        assert_eq!(ctx.frame.vector, vector);
        if code == READ_ONLY {
            assert_eq!((ctx.frame.error_code, ctx.cr2), (7, CODE + 7));
        } else if code == PRIVILEGED {
            assert_eq!((ctx.frame.error_code, ctx.frame.rip), (0, CODE + 1));
            assert_ne!(ctx.frame.rflags & (1 << 10), 0);
        } else {
            assert_eq!((ctx.frame.error_code, ctx.cr2), (6, TOP - 8));
            space.fail_next_frame = true;
        }
        finish(&mut table, pid, &ctx, vector as u8)?;
    }
    Ok(())
}

#[cfg(feature = "selftest")]
fn finish(
    table: &mut ProcessTable<AddressSpace>,
    pid: i64,
    ctx: &crate::arch::cpu::user::Context,
    vector: u8,
) -> Result<(), Errno> {
    assert!(matches!(dispatch(table, pid, ctx)?, FaultAction::Exited(_)));
    assert_eq!(
        table.try_wait(1, pid, |_, raw| {
            assert_eq!(raw, status::faulted(vector));
            Ok(())
        })?,
        Some(pid)
    );
    Ok(())
}
