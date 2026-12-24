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
    Ok(())
}
