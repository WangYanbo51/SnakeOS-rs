use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
use snake_user_libc::{errno::*, layout::*, types::*, *};
use snake_user_libipc::{receive_packet, send_packet, LIMIT};

pub(super) fn check() {
    let [a, b] = channel(O_NONBLOCK).unwrap();
    assert_eq!(send_fd(a, a), Err(EPERM));
    assert_eq!(send_fd(a, 1), Err(EPERM));
    assert_eq!(send_fd(a, -1), Err(EBADF));
    assert_eq!(recv_fd(b), Err(EAGAIN));
    assert_eq!(shm_create(0), Err(EINVAL));
    assert_eq!(shm_create(1), Err(EINVAL));
    assert_eq!(shm_create(SHM_MAX_BYTES + PAGE_SIZE), Err(EINVAL));
    let mem = shm_create(PAGE_SIZE).unwrap();
    assert_eq!(fstat(mem).unwrap().size, PAGE_SIZE);
    assert_eq!(mmap_file(mem, PAGE_SIZE, PAGE_SIZE, PROT_READ), Err(EINVAL));
    assert_eq!(mmap_file(mem, 0, PAGE_SIZE, PROT_EXEC), Err(EINVAL));
    write(a, b"d").unwrap();
    assert_eq!(recv_fd(b), Err(EINVAL));
    assert_eq!(read(b, &mut [0]), Ok(1));
    for _ in 0..CHANNEL_DEPTH {
        send_fd(a, mem).unwrap();
    }
    assert_eq!(send_fd(a, mem), Err(EAGAIN));
    close(mem).unwrap();
    assert_eq!(read(b, &mut [0]), Err(EINVAL));
    setrlimit(RLIMIT_NOFILE, 1).unwrap();
    assert_eq!(recv_fd(b), Err(EMFILE));
    setrlimit(RLIMIT_NOFILE, MAX_FDS).unwrap();
    let received = recv_fd(b).unwrap();
    assert_eq!(fcntl(received, F_GETFD, 0), Ok(O_CLOEXEC));
    let rw = mmap_file(received, 0, PAGE_SIZE, PROT_READ | PROT_WRITE).unwrap();
    let ro = mmap_file(received, 0, PAGE_SIZE, PROT_READ).unwrap();
    close(received).unwrap();
    close(b).unwrap(); // release all unclaimed references
                       // SAFETY: fresh aligned mappings of one page. Materialize the page
                       // after the last handle closes and retain only the read-only alias.
    unsafe {
        let write_word = &*(rw as *const AtomicU64);
        assert_eq!(write_word.load(SeqCst), 0);
        write_word.store(77, SeqCst);
        munmap(rw, PAGE_SIZE).unwrap();
        assert_eq!((*(ro as *const AtomicU64)).load(SeqCst), 77);
        munmap(ro, PAGE_SIZE).unwrap();
    }
    assert_eq!(recv_fd(a), Err(EPIPE));
    close(a).unwrap();
    super::say(1, b"ipc descriptor rollback ok\n");

    let [client, server] = channel(O_CLOEXEC).unwrap();
    let child = fork().unwrap();
    if child == 0 {
        dup2(server, 3).unwrap();
        for fd in 4..MAX_FDS as i32 {
            let _ = close(fd);
        }
        setuid(UID_GUEST).unwrap();
        let _ = exec(b"/BIN/IPCSVC.ELF", &[b"ipcsvc"]);
        exit(102)
    }
    close(server).unwrap();
    // Both objects are created after fork. The service never opens a path.
    let path = b"/tmp/ipc.dat";
    let out = open(path, O_CREATE | O_EXCL | O_WRONLY).unwrap();
    write(out, &[99, 1, 2, 3, 4]).unwrap();
    close(out).unwrap();
    let input = open(path, O_RDONLY).unwrap();
    unlink(path).unwrap();
    lseek(input, 1, SEEK_SET).unwrap();
    let shared = shm_create(2 * PAGE_SIZE).unwrap();
    let addr = mmap_file(shared, 0, 2 * PAGE_SIZE, PROT_READ | PROT_WRITE).unwrap();
    // SAFETY: this mapping remains live until after the reply; both parties
    // access the second page's first word only via atomics.
    let word = unsafe { &*((addr + PAGE_SIZE) as *const AtomicU64) };
    assert_eq!(word.load(SeqCst), 0);
    word.store(32, SeqCst);
    send_packet(client, 1, 71, b"sum").unwrap();
    send_fd(client, input).unwrap();
    send_fd(client, shared).unwrap();
    close(shared).unwrap();
    let mut buf = [0; LIMIT];
    let reply = receive_packet(client, &mut buf).unwrap().unwrap();
    assert_eq!(
        (reply.op, reply.id, reply.data),
        (2, 71, b"done".as_slice())
    );
    assert_eq!(lseek(input, 0, SEEK_CUR), Ok(5));
    close(input).unwrap();
    assert!(receive_packet(client, &mut buf).unwrap().is_none());
    close(client).unwrap();
    let mut code = -1;
    wait(child, Some(&mut code)).unwrap();
    assert_eq!(code, status::exited(0));
    assert_eq!(word.load(SeqCst), 42);
    // SAFETY: no remaining users of this mapping.
    unsafe {
        munmap(addr, 2 * PAGE_SIZE).unwrap();
    }
    super::say(1, b"ipc service shared memory ok\n");
}
