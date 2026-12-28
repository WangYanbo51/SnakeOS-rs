//! Image is a launch bundle only. A running thread borrows the process
//! address space for each transition and owns its saved CPU state.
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
    pub(crate) thread: UserThread,
}

pub(crate) struct UserThread {
    pub(crate) context: Context,
    suspended: Option<alloc::boxed::Box<Context>>,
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
            thread: UserThread::new(context),
        })
    }
}

impl UserThread {
    pub(crate) fn new(context: Context) -> Self {
        Self {
            context,
            suspended: None,
        }
    }

    pub(crate) fn fork(&self) -> Result<Self, Errno> {
        let mut context = self.context.clone();
        context.frame.rax = 0;
        let suspended = self
            .suspended
            .as_deref()
            .map(|c| crate::mm::heap::try_box(c.clone()).ok_or(snake_user_abi::errno::ENOMEM))
            .transpose()?;
        Ok(Self { context, suspended })
    }

    pub(crate) fn restore_handler(&mut self) -> Result<(), Errno> {
        self.context = *self.suspended.take().ok_or(snake_user_abi::errno::EINVAL)?;
        Ok(())
    }

    /// Enter a SysV non-returning trampoline. Keep the interrupted red
    /// zone untouched and never restore registers from user-controlled data.
    pub(crate) fn enter_handler(
        &mut self,
        space: &mut AddressSpace,
        d: super::process::Delivery,
    ) -> Result<(), Errno> {
        use crate::mm::address_space::Access;
        use snake_user_abi::errno::{EFAULT, ENOMEM};
        let rsp = (self.context.rsp.checked_sub(128).ok_or(EFAULT)? & !15)
            .checked_sub(8)
            .ok_or(EFAULT)?;
        space.resolve(d.entry, Access::Execute)?;
        space.resolve(d.callback, Access::Execute)?;
        space.write_record(rsp, &0u64.to_le_bytes())?;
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
    pub(crate) fn resume(&mut self, space: &mut AddressSpace) -> Trap {
        assert!(!cpu::interrupts_enabled());
        let kernel = cpu::read_cr3();
        loop {
            // SAFETY: exclusive image, interrupts off, no nested user entry.
            unsafe {
                space.run_user(&mut self.context);
            }
            assert_eq!(cpu::read_cr3(), kernel);
            assert!(!cpu::interrupts_enabled());
            match self.context.frame.vector {
                32..=63 => return Trap::Irq,
                14 if space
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
