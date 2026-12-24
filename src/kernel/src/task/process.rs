//! Exercise the process registry with real, inactive address spaces before
//! the scheduler starts. No user thread runs on these roots yet.
use crate::mm::{
    address_space::{Access, AddressSpace},
    heap::with_phys,
};
use snake_logic::process::ProcessTable;
use snake_user_abi::{
    errno::{ECHILD, EFAULT},
    layout::USER_STACK_BASE,
    status, Errno,
};

fn exercise() -> Result<(), Errno> {
    let mut table = ProcessTable::new(AddressSpace::new()?)?;
    let child = table.spawn(1, || {
        let mut space = AddressSpace::new()?;
        space.resolve(USER_STACK_BASE, Access::Write)?;
        Ok(space)
    })?;
    assert_eq!(table.try_wait(1, child, |_| unreachable!())?, None);
    drop(table.exit(child, status::exited(42))?);
    assert_eq!(table.try_wait(1, child, |_| Err(EFAULT)), Err(EFAULT));
    let pid = table.try_wait(1, -1, |raw| {
        assert_eq!(raw, status::exited(42));
        Ok(())
    })?;
    assert_eq!(pid, Some(child));
    assert_eq!(table.try_wait(1, child, |_| unreachable!()), Err(ECHILD));
    Ok(())
}

pub fn selftest() -> crate::error::Result<()> {
    let free = || with_phys(|p| p.stats().free_pages).unwrap();
    let before = free();
    exercise().map_err(|_| crate::error::Error::corrupt("process table exercise"))?;
    assert_eq!(free(), before);
    crate::report!("proc.table", "ok");
    Ok(())
}
