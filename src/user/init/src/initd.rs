//! Resident PID 1 for the initramfs root: supervises `/BIN/SH.ELF` and reaps
//! adopted orphans. With `argv[1] == "verify"` it also checks orphan reaping
//! and exactly two shell lifecycles, then exits 0 so the kernel can power off.
#![no_std]
#![no_main]

use snake_user_libc::{
    exec, exit, fork, getpid, sleep_ms, status, tty_bind, types::TTY_COUNT, wait, write,
};

snake_user_libc::entry!(main);

fn say(bytes: &[u8]) {
    let _ = write(1, bytes);
}

fn wants_verify(initial_stack: *const u8) -> bool {
    if initial_stack.is_null() {
        return false;
    }
    // SAFETY: the kernel builds the initial user stack as argc, argv pointers
    // (NUL-terminated strings). Bounds are tiny fixed checks on trusted input.
    unsafe {
        let words = initial_stack.cast::<u64>();
        if words.read() < 2 {
            return false;
        }
        let arg1 = words.add(2).read() as *const u8;
        if arg1.is_null() {
            return false;
        }
        for (i, &want) in b"verify".iter().enumerate() {
            if arg1.add(i).read() != want {
                return false;
            }
        }
        arg1.add(6).read() == 0
    }
}

fn spawn_shell(terminal: usize) -> i64 {
    // Only PID 1 may change the binding. The forked child inherits it
    // independently of the parent's subsequent return to the boot terminal.
    if terminal != 0 && tty_bind(0, terminal + 1).is_err() {
        return -1;
    }
    let child = fork();
    if terminal != 0 && child != Ok(0) && tty_bind(0, 1).is_err() {
        exit(125)
    }
    if terminal != 0 && child == Ok(0) {
        say(b"SnakeOS tty2\n");
    }
    match child {
        Ok(0) => match exec(b"/BIN/SH.ELF", &[b"/BIN/SH.ELF"]) {
            Ok(()) => exit(126),
            Err(_) => {
                say(b"init: exec /BIN/SH.ELF failed\n");
                exit(126)
            }
        },
        Ok(pid) => pid,
        Err(_) => -1,
    }
}

fn spawn_orphan_helper() -> i64 {
    match fork() {
        Ok(0) => match fork() {
            // Grandchild becomes an orphan when this helper exits; PID 1 must
            // reap it with its exact exit status 42 whether live or zombie.
            Ok(0) => exit(42),
            Ok(_) => {
                let _ = sleep_ms(100);
                exit(0)
            }
            Err(_) => exit(103),
        },
        Ok(pid) => pid,
        Err(_) => -1,
    }
}

// The kernel resumes its recovery console when PID 1 exits. Never wait for
// unrelated adopted children after a failed fork: they may live indefinitely.
fn retry(failures: &mut u32) {
    *failures += 1;
    if *failures >= 5 {
        say(b"init: shell failure limit reached\n");
        exit(125)
    }
    let _ = sleep_ms(250_i64 << (*failures - 1));
}

extern "C" fn main(initial_stack: *const u8) -> ! {
    assert_eq!(getpid(), Ok(1));
    let verify = wants_verify(initial_stack);
    let helper = if verify { spawn_orphan_helper() } else { -1 };
    if verify && helper < 0 {
        exit(103)
    }
    let mut helper_reaped = false;
    let mut orphan_reaped = false;
    let mut completed = 0;
    let count = if verify { 1 } else { TTY_COUNT };
    let mut shells = [0; TTY_COUNT];
    let mut failures = [0; TTY_COUNT];
    'supervise: loop {
        for index in 0..count {
            if shells[index] != 0 || (verify && completed >= 2) {
                continue;
            }
            shells[index] = spawn_shell(index);
            if shells[index] < 0 {
                say(b"init: shell fork failed\n");
                shells[index] = 0;
                retry(&mut failures[index]);
                continue 'supervise;
            }
        }
        let mut raw = 0;
        let Ok(pid) = wait(-1, Some(&mut raw)) else {
            // At least the shell or the verification helper must still exist.
            say(b"init: wait failed\n");
            exit(104)
        };
        if let Some(index) = shells.iter().position(|&child| child == pid) {
            shells[index] = 0;
            if raw == status::exited(0) {
                failures[index] = 0;
                if verify {
                    completed += 1;
                }
            } else {
                say(b"init: abnormal shell exit\n");
                retry(&mut failures[index]);
            }
            if index == 0 && (!verify || completed < 2) {
                say(b"init: respawning shell\n");
            }
        } else if verify {
            if pid == helper {
                if raw != status::exited(0) {
                    exit(103)
                }
                helper_reaped = true;
            } else if raw == status::exited(42) {
                orphan_reaped = true;
            }
        }
        if verify && helper_reaped && orphan_reaped && completed == 2 {
            say(b"init: resident verify ok\n");
            exit(0);
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
