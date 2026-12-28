use snake_user_libc::{
    errno::{self, EACCES, EBADF, EINVAL, EPERM},
    layout::*,
    thread,
    types::*,
    *,
};

pub(super) fn limits() {
    assert_eq!(getrlimit(RLIMIT_NOFILE), Ok(MAX_FDS));
    assert_eq!(getrlimit(RLIMIT_THREADS), Ok(MAX_THREADS));
    assert_eq!(getrlimit(0), Err(errno::EINVAL));
    assert_eq!(setrlimit(RLIMIT_NOFILE, MAX_FDS + 1), Err(errno::EINVAL));
    assert_eq!(setrlimit(RLIMIT_THREADS, 0), Err(errno::EINVAL));
    setrlimit(RLIMIT_NOFILE, 3).unwrap();
    assert_eq!(open(b"/dev/null", O_RDONLY), Err(errno::EMFILE));
    assert_eq!(pipe(0), Err(errno::EMFILE));
    let path = b"/tmp/thread.bin";
    assert_eq!(open(path, O_CREATE | O_RDWR), Err(errno::EMFILE));
    assert_eq!(dup2(1, 3), Err(errno::EBADF));
    assert_eq!(fcntl(4, F_GETFD, 0), Ok(0));
    setrlimit(RLIMIT_NOFILE, MAX_FDS).unwrap();
    assert_eq!(open(path, O_RDONLY), Err(errno::ENOENT));
    setrlimit(RLIMIT_THREADS, 2).unwrap();
    let worker = thread::spawn(|_| 7, 0).unwrap();
    assert!(matches!(thread::spawn(|_| 0, 0), Err(errno::EAGAIN)));
    assert_eq!(worker.join(), Ok(7));
    setrlimit(RLIMIT_THREADS, MAX_THREADS).unwrap();
    super::say(1, b"resource limits ok\n");
}

pub(super) fn random() {
    let mut bytes = [0; MAX_RANDOM_BYTES + 1];
    assert_eq!(getrandom(&mut []), Ok(0));
    assert_eq!(getrandom(&mut bytes), Err(errno::EINVAL));
    match getrandom(&mut bytes[..MAX_RANDOM_BYTES]) {
        Ok(MAX_RANDOM_BYTES) => {
            let mut other = [0; 17];
            assert_eq!(getrandom(&mut other), Ok(other.len()));
            assert_ne!(other, bytes[..17]);
            assert_eq!(bytes[MAX_RANDOM_BYTES], 0);
            super::say(1, b"rdrand ok\n");
        }
        Err(errno::ENOSYS) => super::say(1, b"rdrand unsupported\n"),
        Err(errno::EAGAIN) => super::say(1, b"rdrand unavailable\n"),
        _ => panic!("unexpected getrandom result"),
    }
}

const WORKERS: usize = 4;
const ROUNDS: u8 = 64;

fn writer(arg: usize) -> u32 {
    let fd = (arg / WORKERS) as i32;
    let id = (arg % WORKERS) as u8;
    for seq in 0..ROUNDS {
        assert_eq!(write(fd, &[id, seq, !id, !seq]), Ok(4));
    }
    ROUNDS as u32
}

pub(super) fn shared_file() {
    let path = b"/tmp/thread.bin";
    let fd = open(path, O_CREATE | O_EXCL | O_RDWR).unwrap();
    let workers: [_; WORKERS] =
        core::array::from_fn(|id| thread::spawn(writer, fd as usize * WORKERS + id).unwrap());
    for worker in workers {
        assert_eq!(worker.join(), Ok(ROUNDS as u32));
    }
    assert_eq!(
        lseek(fd, 0, SEEK_CUR),
        Ok((WORKERS * ROUNDS as usize * 4) as i64)
    );
    assert_eq!(lseek(fd, 0, SEEK_SET), Ok(0));
    let mut data = [0; WORKERS * ROUNDS as usize * 4];
    let mut n = 0;
    while n < data.len() {
        let got = read(fd, &mut data[n..]).unwrap();
        assert!(got > 0);
        n += got;
    }
    let mut next = [0; WORKERS];
    for &record in data.as_chunks::<4>().0 {
        let id = record[0];
        let seq = &mut next[id as usize];
        assert_eq!(record, [id, *seq, !id, !*seq]);
        *seq += 1;
    }
    assert_eq!(next, [ROUNDS; WORKERS]);
    assert_eq!(read(fd, &mut data), Ok(0));
    close(fd).unwrap();
    unlink(path).unwrap();
    super::say(1, b"thread file stress ok\n");
}

pub(super) fn credentials() {
    assert_eq!(getuid(), Ok(UID_ROOT));
    assert_eq!(getgid(), Ok(UID_ROOT));
    assert_eq!(setuid(99), Err(EINVAL));
    let parent = getpid().unwrap() as i64;
    let log = open(b"/dev/kmsg", O_RDONLY).unwrap();
    let path = b"/tmp/cred";
    let file = open(path, O_CREATE | O_EXCL | O_RDWR).unwrap();
    let child = fork().unwrap();
    if child == 0 {
        dup2(log, 19).unwrap();
        setuid(UID_GUEST).unwrap();
        assert_eq!(getuid(), Ok(UID_GUEST));
        assert_eq!(getgid(), Ok(UID_GUEST));
        assert_eq!(setuid(UID_ROOT), Err(EPERM));
        assert_eq!(kill(parent), Err(EPERM));
        for fd in [log, 19, file] {
            assert_eq!(fcntl(fd, F_GETFL, 0), Err(EBADF));
        }
        assert_eq!(open(b"/dev/kmsg", O_RDONLY), Err(EACCES));
        assert_eq!(open(b"/dev/input", O_RDONLY), Err(EACCES));
        assert_eq!(open(path, O_RDWR | O_TRUNC), Err(EACCES));
        assert_eq!(open(b"/tmp/blocked", O_CREATE | O_RDONLY), Err(EACCES));
        assert_eq!(mkdir(b"/tmp/blocked"), Err(EACCES));
        assert_eq!(link(path, b"/tmp/link"), Err(EACCES));
        assert_eq!(rename(path, b"/tmp/link"), Err(EACCES));
        assert_eq!(unlink(path), Err(EACCES));
        close(open(path, O_RDONLY).unwrap()).unwrap();
        let nested = fork().unwrap();
        if nested == 0 {
            assert_eq!(getuid(), Ok(UID_GUEST));
            assert_eq!(setuid(UID_ROOT), Err(EPERM));
            exit(0)
        }
        let mut raw = -1;
        wait(nested, Some(&mut raw)).unwrap();
        assert_eq!(raw, status::exited(0));
        exit(0)
    }
    let mut raw = -1;
    wait(child, Some(&mut raw)).unwrap();
    assert_eq!(raw, status::exited(0));
    assert_eq!(getuid(), Ok(UID_ROOT));
    assert_eq!(write(file, b"root"), Ok(4));
    close(file).unwrap();
    close(log).unwrap();
    unlink(path).unwrap();
    super::say(1, b"guest credentials ok\n");
}
