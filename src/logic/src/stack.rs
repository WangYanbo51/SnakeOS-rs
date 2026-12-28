//! Initial x86-64 user stack. The writer targets a private, unpublished image.
use snake_user_abi::{
    errno::{E2BIG, EINVAL},
    layout::*,
    Errno, USER_ABI_VERSION,
};

/// Arguments exclude their trailing NUL. Legacy exec supplies an empty environment.
/// Validate all input before writing. Discard the image on a writer error.
pub fn write_initial(
    entry: u64,
    args: &[&[u8]],
    env: &[&[u8]],
    mut write: impl FnMut(u64, &[u8]) -> Result<(), Errno>,
) -> Result<u64, Errno> {
    if args.len() >= MAX_ARGS || env.len() >= MAX_ARGS {
        return Err(E2BIG);
    }
    let mut total = 0;
    for list in [args, env] {
        let mut remaining = MAX_ARG_BYTES;
        for arg in list {
            if arg.len() >= remaining {
                return Err(E2BIG);
            }
            if arg.contains(&0) {
                return Err(EINVAL);
            }
            remaining -= arg.len() + 1;
        }

        total += MAX_ARG_BYTES - remaining;
    }
    // argc, argv and envp (both NULL-terminated), then auxv.
    let auxv = [
        AT_PAGESZ,
        PAGE_SIZE,
        AT_ENTRY,
        entry,
        AT_ABI_VERSION,
        USER_ABI_VERSION as u64,
        AT_NULL,
        0,
    ];
    let mut string = USER_STACK_TOP - total as u64;
    let header = (3 + args.len() + env.len() + auxv.len()) as u64 * 8;
    let rsp = (string - header) & !(USER_STACK_ALIGN - 1);
    if rsp < USER_STACK_BASE {
        return Err(E2BIG);
    }
    write(rsp, &(args.len() as u64).to_le_bytes())?;
    let mut slot = rsp + 8;
    for list in [args, env] {
        for arg in list {
            write(slot, &string.to_le_bytes())?;
            slot += 8;
            write(string, arg)?;
            string += arg.len() as u64;
            write(string, &[0])?;
            string += 1;
        }
        write(slot, &0u64.to_le_bytes())?;
        slot += 8;
    }
    for word in auxv {
        write(slot, &word.to_le_bytes())?;
        slot += 8;
    }
    Ok(rsp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use snake_user_abi::errno::ENOMEM;

    #[test]
    fn layout_and_limits() {
        let full = [0xff; MAX_ARG_BYTES - 1];
        for args in [
            &[][..],
            &[b"prog".as_slice(), b"", b"a b"],
            &[&full[..]],
            &[b"".as_slice(); MAX_ARGS - 1],
        ] {
            let mut stack = vec![0xcc; USER_STACK_SIZE as usize];
            let rsp = write_initial(123, args, &[], |addr, bytes| {
                let offset = (addr - USER_STACK_BASE) as usize;
                stack[offset..offset + bytes.len()].copy_from_slice(bytes);
                Ok(())
            })
            .unwrap();
            assert_eq!(rsp % USER_STACK_ALIGN, 0);
            let frame = &stack[(rsp - USER_STACK_BASE) as usize..];
            let word = |i: usize| u64::from_le_bytes(frame[i * 8..i * 8 + 8].try_into().unwrap());
            assert_eq!(word(0), args.len() as u64);
            for (i, arg) in args.iter().enumerate() {
                let start = (word(i + 1) - rsp) as usize;
                assert!(start >= (11 + args.len()) * 8);
                assert_eq!(&frame[start..start + arg.len()], *arg);
                assert_eq!(frame[start + arg.len()], 0);
            }
            for (i, value) in [
                0,
                0,
                AT_PAGESZ,
                PAGE_SIZE,
                AT_ENTRY,
                123,
                AT_ABI_VERSION,
                USER_ABI_VERSION as u64,
                AT_NULL,
                0,
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(word(args.len() + 1 + i), value);
            }
        }
    }

    #[test]
    fn reject_before_writing() {
        let check = |args: &[&[u8]]| write_initial(0, args, &[], |_, _| panic!("unexpected write"));
        assert_eq!(check(&[b"".as_slice(); MAX_ARGS]), Err(E2BIG));
        assert_eq!(check(&[&[1; MAX_ARG_BYTES - 1], b""]), Err(E2BIG));
        assert_eq!(check(&[b"ok", b"a\0b"]), Err(EINVAL));
        assert_eq!(write_initial(0, &[], &[], |_, _| Err(ENOMEM)), Err(ENOMEM));
    }
}
