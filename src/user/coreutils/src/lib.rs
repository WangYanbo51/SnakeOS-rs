//! Common runtime for independently linked, fixed-command ELF programs.
#![no_std]
pub mod editor;
mod files;
pub mod messages;
pub use files::Path;
use snake_user_libc::{
    errno::{EINVAL, EIO, ENOENT},
    types::*,
    *,
};
use snake_user_liblocale::Locale;

pub const TOOLS: &[&[u8]] = &[
    b"LS.ELF",
    b"MKDIR.ELF",
    b"RM.ELF",
    b"TOUCH.ELF",
    b"CAT.ELF",
    b"ECHO.ELF",
    b"LN.ELF",
    b"MV.ELF",
    b"CP.ELF",
    b"WC.ELF",
    b"HEAD.ELF",
    b"STAT.ELF",
    b"UPTIME.ELF",
    b"PS.ELF",
    b"FREE.ELF",
    b"MOUNT.ELF",
    b"LSBLK.ELF",
    b"LSPCI.ELF",
    b"LSCPU.ELF",
    b"EDIT.ELF",
];
pub fn send(fd: i32, mut bytes: &[u8]) -> Result<(), Errno> {
    while !bytes.is_empty() {
        let n = write(fd, bytes)?;
        if n == 0 {
            return Err(EIO);
        }
        bytes = &bytes[n..];
    }
    Ok(())
}

fn cat(fd: i32) -> Result<(), Errno> {
    let mut buf = [0; 512];
    loop {
        let n = read(fd, &mut buf)?;
        if n == 0 {
            return Ok(());
        }
        send(1, &buf[..n])?;
    }
}

fn number(mut n: u64) -> Result<(), Errno> {
    let mut bytes = [0; 20];
    let mut i = bytes.len();
    loop {
        i -= 1;
        bytes[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return send(1, &bytes[i..]);
        }
    }
}
#[inline(always)]
pub fn run(cwd: &Path, cmd: &[u8], args: &[&[u8]], locale: Locale) -> Result<(), Errno> {
    match (cmd, args) {
        (b"echo", tail) => {
            for (i, arg) in tail.iter().enumerate() {
                if i > 0 {
                    send(1, b" ")?;
                }
                send(1, arg)?;
            }
            send(1, b"\n")
        }
        (b"ps" | b"free" | b"mount" | b"lsblk" | b"lspci" | b"lscpu", []) => {
            let path: &[u8] = match cmd {
                b"ps" => b"/proc/processes",
                b"free" => b"/proc/meminfo",
                b"mount" => b"/proc/mounts",
                b"lsblk" => b"/sys/block",
                b"lspci" => b"/sys/pci",
                _ => b"/sys/cpu",
            };
            cat(open(path, O_RDONLY)?)
        }
        (b"cat", []) => cat(0),
        (b"cat", [path]) => cat(open(cwd.resolve(path)?.bytes(), O_RDONLY)?),
        (b"ls" | b"mkdir" | b"rm" | b"touch", _) => cwd.files(cmd, args),
        (b"uptime", []) => {
            number(time_ms(CLOCK_MONOTONIC)? / 1000)?;
            send(1, locale.get(messages::SECONDS))
        }
        (b"stat", [name]) => {
            let info = statx(cwd.resolve(name)?.bytes())?;
            send(
                1,
                match info.kind {
                    FT_DIR => locale.get(messages::DIRECTORY),
                    FT_FILE => locale.get(messages::FILE),
                    _ => locale.get(messages::DEVICE),
                },
            )?;
            number(info.size)?;
            send(1, locale.get(messages::BYTES))?;
            send(1, b"mount=")?;
            number(info.mount_id.into())?;
            send(1, b" inode=")?;
            number(info.inode)?;
            send(1, b" uid=")?;
            number(info.uid.into())?;
            send(1, b" gid=")?;
            number(info.gid.into())?;
            send(1, b" mode=0")?;
            for shift in [6, 3, 0] {
                send(1, &[b'0' + ((info.mode >> shift) & 7) as u8])?;
            }
            send(1, b"\n")
        }
        (b"ln" | b"mv", [from, to]) => {
            let op = if cmd == b"ln" {
                snake_user_libc::link
            } else {
                snake_user_libc::rename
            };
            op(cwd.resolve(from)?.bytes(), cwd.resolve(to)?.bytes())
        }
        (b"cp", [from, to]) => {
            let src = cwd.resolve(from)?;
            let dst = cwd.resolve(to)?;
            let source = statx(src.bytes())?;
            if source.kind != FT_FILE {
                return Err(EINVAL);
            }
            match statx(dst.bytes()) {
                Ok(target) if source.same_file(&target) => return Err(EINVAL),
                Err(e) if e != ENOENT => return Err(e),
                _ => {}
            }
            let input = open(src.bytes(), O_RDONLY)?;
            let output = open(dst.bytes(), O_WRONLY | O_CREATE | O_TRUNC)?;
            let mut buf = [0; 512];
            loop {
                let n = read(input, &mut buf)?;
                if n == 0 {
                    break;
                }
                send(output, &buf[..n])?
            }
            fsync(output)
        }
        (b"wc" | b"head", [] | [_]) => {
            let fd = match args {
                [name] => open(cwd.resolve(name)?.bytes(), O_RDONLY)?,
                _ => 0,
            };
            let (mut lines, mut words, mut bytes, mut inside) = (0, 0, 0, false);
            let mut buf = [0; 512];
            loop {
                let n = read(fd, &mut buf)?;
                if n == 0 {
                    break;
                }
                for (i, c) in buf[..n].iter().enumerate() {
                    if *c == b'\n' {
                        lines += 1;
                        if cmd == b"head" && lines == 10 {
                            return send(1, &buf[..=i]);
                        }
                    }
                    if !inside && !c.is_ascii_whitespace() {
                        words += 1
                    }
                    inside = !c.is_ascii_whitespace();
                }
                bytes += n as u64;
                if cmd == b"head" {
                    send(1, &buf[..n])?
                }
            }
            if cmd == b"wc" {
                number(lines)?;
                send(1, b" ")?;
                number(words)?;
                send(1, b" ")?;
                number(bytes)?;
                send(1, b"\n")?
            }
            Ok(())
        }
        _ => Err(EINVAL),
    }
}

// Until process cwd/env inheritance (12.1), only bundled tools use this
// private argv[0]. Other programs receive their original argv unchanged.
const PREFIX: &[u8] = b"snake-sh:";
pub fn launch(path: &[u8], args: &[&[u8]], cwd: &Path, locale: Locale) -> Result<(), Errno> {
    let Some(file) = path.strip_prefix(b"/BIN/") else {
        return exec(path, args);
    };
    if !TOOLS.iter().any(|t| file.eq_ignore_ascii_case(t)) {
        return exec(path, args);
    }
    let mut ctx = [0; layout::MAX_PATH + 16];
    let mut n = 0;
    for part in [PREFIX, locale.name().as_bytes(), b":", cwd.bytes()] {
        ctx[n..n + part.len()].copy_from_slice(part);
        n += part.len()
    }
    let mut argv = [&b""[..]; layout::MAX_ARGS];
    argv[..args.len()].copy_from_slice(args);
    argv[0] = &ctx[..n];
    exec(path, &argv[..args.len()])
}

type Tool = fn(&Path, &[&[u8]], Locale) -> Result<(), Errno>;

/// # Safety
/// stack must be the unmodified ELF entry stack, valid for the entire call.
pub unsafe fn start(stack: *const u8, tool: Tool) -> ! {
    let mut args = [&b""[..]; layout::MAX_ARGS];
    let words = stack.cast::<usize>();
    // SAFETY: the kernel validates argc, pointers and NUL terminators.
    let count = unsafe { words.read() };
    if count >= args.len() {
        exit(2)
    }
    for (i, arg) in args[..count].iter_mut().enumerate() {
        *arg = unsafe { core::ffi::CStr::from_ptr(words.add(1 + i).read() as *const _) }.to_bytes()
    }
    let mut cwd = Path::root();
    let mut locale = Locale::default();
    if let Some(ctx) = args[0].strip_prefix(PREFIX) {
        if let Some(i) = ctx.iter().position(|&b| b == b':') {
            let (tag, path) = (&ctx[..i], &ctx[i + 1..]);
            locale = Locale::parse(tag).unwrap_or_default();
            cwd = cwd.resolve(path).unwrap_or_else(|_| exit(2))
        }
    }
    if let Err(e) = tool(&cwd, &args[1..count.max(1)], locale) {
        let _ = send(2, errno::errno_name(e).as_bytes());
        let _ = send(2, messages::error_suffix(locale, e));
        exit(1)
    }
    exit(0)
}

#[macro_export]
macro_rules! tool {
    () => {
        $crate::tool!(|cwd, args, locale| $crate::run(
            cwd,
            env!("CARGO_BIN_NAME").as_bytes(),
            args,
            locale
        ));
    };
    ($run:expr) => {
        snake_user_libc::entry!(main);
        extern "C" fn main(stack: *const u8) -> ! {
            // SAFETY: the entry trampoline forwards the kernel-provided stack.
            unsafe { $crate::start(stack, $run) }
        }
        #[panic_handler]
        fn panic(_: &core::panic::PanicInfo) -> ! {
            snake_user_libc::exit(101)
        }
    };
}
