//! Resident PID 1 for the initramfs root: supervises `/BIN/SH.ELF` and reaps
//! adopted orphans. With `argv[1] == "verify"` it also checks orphan reaping
//! and exactly two shell lifecycles, then exits 0 so the kernel can power off.
#![no_std]
#![no_main]

use snake_user_libc::{errno::ECHILD, exec, exit, fork, getpid, sleep_ms, status, wait, write};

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

fn spawn_shell() -> i64 {
    match fork() {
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

extern "C" fn main(initial_stack: *const u8) -> ! {
    assert_eq!(getpid(), Ok(1));
    let verify = wants_verify(initial_stack);
    let helper_pid = if verify { spawn_orphan_helper() } else { -1 };
    let mut helper_reaped = false;
    let mut orphan_reaped = false;
    let mut shell_pid: i64 = 0;
    let mut shells_exited = 0u32;

    loop {
        // In resident mode the shell is kept alive forever; in verify mode at
        // most two shells are spawned and the second one is not replaced.
        if shell_pid == 0 && (!verify || shells_exited < 2) {
            shell_pid = spawn_shell();
            if shell_pid < 0 {
                let _ = sleep_ms(500);
            }
        }

        let mut raw = 0i32;
        match wait(-1, Some(&mut raw)) {
            Ok(pid) => {
                if pid == helper_pid {
                    helper_reaped = true;
                }
                if verify && raw == status::exited(42) {
                    orphan_reaped = true;
                }
                if pid == shell_pid {
                    shell_pid = 0;
                    shells_exited += 1;
                    if !verify || shells_exited < 2 {
                        say(b"init: respawning shell\n");
                    }
                }
            }
            Err(ECHILD) => {
                // No live or zombie children exist, so no shell can be running.
                shell_pid = 0;
                if !verify || !helper_reaped || !orphan_reaped {
                    let _ = sleep_ms(20);
                }
            }
            Err(_) => {
                let _ = sleep_ms(10);
            }
        }

        if verify && helper_reaped && orphan_reaped && shells_exited >= 2 && shell_pid == 0 {
            say(b"init: resident verify ok\n");
            exit(0);
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
