//! The owning thread exclusively holds the image between traps. No process
//! table lock or firmware pointer is needed under a user page table.
use crate::{
    arch::cpu::{
        self,
        user::{Context, SYSCALL_TRAP},
    },
    mm::address_space::AddressSpace,
};
use snake_user_abi::Errno;

pub(crate) struct Image {
    pub(crate) space: AddressSpace,
    pub(crate) context: Context,
    pub(crate) suspended: Option<alloc::boxed::Box<Context>>,
}

pub(crate) enum Trap {
    Irq,
    Syscall,
    Fault(u8),
}

impl Image {
    pub(crate) fn load(bytes: &[u8], args: &[&[u8]]) -> Result<Self, Errno> {
        Self::load_env(bytes, args, &[])
    }
    pub(crate) fn load_env(bytes: &[u8], args: &[&[u8]], env: &[&[u8]]) -> Result<Self, Errno> {
        let (space, entry) = AddressSpace::from_elf(bytes)?;
        Self::with_stack(space, entry, args, env)
    }

    pub(crate) fn with_stack(
        mut space: AddressSpace,
        entry: u64,
        args: &[&[u8]],
        env: &[&[u8]],
    ) -> Result<Self, Errno> {
        let rsp = snake_logic::stack::write_initial(entry, args, env, |addr, bytes| {
            space.write_record(addr, bytes)
        })?;
        let mut context = Context::new(entry, rsp);
        context.frame.rflags = 0x202;
        Ok(Self {
            space,
            context,
            suspended: None,
        })
    }

    /// Enter a SysV non-returning trampoline. Keep the interrupted red
    /// zone untouched and never restore registers from user-controlled data.
    pub(crate) fn enter_handler(&mut self, d: super::process::Delivery) -> Result<(), Errno> {
        use crate::mm::address_space::Access;
        use snake_user_abi::errno::{EFAULT, ENOMEM};
        let rsp = (self.context.rsp.checked_sub(128).ok_or(EFAULT)? & !15)
            .checked_sub(8)
            .ok_or(EFAULT)?;
        self.space.resolve(d.entry, Access::Execute)?;
        self.space.resolve(d.callback, Access::Execute)?;
        self.space.write_record(rsp, &0u64.to_le_bytes())?;
        self.suspended = Some(crate::mm::heap::try_box(self.context.clone()).ok_or(ENOMEM)?);
        self.context.rsp = rsp;
        let f = &mut self.context.frame;
        f.rip = d.entry;
        f.rdi = d.sig as u64;
        f.rsi = d.callback;
        f.rflags = 0x202;
        Ok(())
    }

    /// Resume only a trusted image on its owning thread. The CPU entry
    /// stub returns on the original kernel stack with IF clear.
    pub(crate) fn resume(&mut self) -> Trap {
        assert!(!cpu::interrupts_enabled());
        let kernel = cpu::read_cr3();
        loop {
            // SAFETY: exclusive image, interrupts off, no nested user entry.
            unsafe {
                self.space.run_user(&mut self.context);
            }
            assert_eq!(cpu::read_cr3(), kernel);
            assert!(!cpu::interrupts_enabled());
            match self.context.frame.vector {
                32..=63 => return Trap::Irq,
                14 if self
                    .space
                    .user_fault(self.context.cr2, self.context.frame.error_code)
                    .is_ok() =>
                {
                    continue
                }
                SYSCALL_TRAP => {
                    return if self.context.prepare_sysret() {
                        Trap::Syscall
                    } else {
                        Trap::Fault(13)
                    }
                }
                vector @ 0..=31 => return Trap::Fault(vector as u8),
                other => panic!(
                    "unexpected user trap {} rip={:#x}",
                    other, self.context.frame.rip
                ),
            }
        }
    }
}
