use snake_user_libc::{
    exec, execve, exit, fork, getpid, sleep_ms, status, tty_bind, types::TTY_COUNT, wait, write,
    Environment,
};

type Login = fn() -> Option<u32>;

fn say(bytes: &[u8]) {
    let _ = write(1, bytes);
}

fn spawn_shell(terminal: usize, verify: bool, login: Option<Login>) -> i64 {
    let argv: &[&[u8]] = if verify {
        &[b"/BIN/SH.ELF"]
    } else {
        &[b"/BIN/SH.ELF", b"--resident"]
    };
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
        Ok(0) => {
            if let Some(authenticate) = login {
                use snake_user_libc::{setuid, types::UID_ROOT};
                let Some(uid) = authenticate() else {
                    say(b"init: login unavailable\n");
                    exit(126)
                };
                let mut env = Environment::EMPTY;
                let name: &[u8] = if uid == UID_ROOT { b"root" } else { b"guest" };
                if env.set(b"USER", name).is_err() || setuid(uid).is_err() {
                    exit(126)
                }
                // Only the authenticated administrator receives the power interface.
                let args = if uid == UID_ROOT { argv } else { &argv[..1] };
                let _ = execve(b"/BIN/SH.ELF", args, &env);
            } else {
                let _ = exec(b"/BIN/SH.ELF", argv);
            }
            say(b"init: exec /BIN/SH.ELF failed\n");
            exit(126)
        }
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

pub(super) fn run(verify: bool, login: Option<Login>) -> ! {
    assert_eq!(getpid(), Ok(1));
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
            shells[index] = spawn_shell(index, verify, login);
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
            // Only a supervised shell, never an adopted child, can request power.
            if !verify {
                if let Some(request) = status::PowerRequest::from_status(raw) {
                    exit(request as u8)
                }
            }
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
