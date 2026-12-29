# 系统调用契约（`snake-user-abi::syscall`）

> 编码（syscall 号、名称、稳定性函数、errno 集合）以 `src/user-abi/src/syscall.rs` 等为准；逐条语义（参数、返回、错误条件、字符语义、指针安全前提）以本文件为准；`docs/DESIGN.md` §5.7 只保留边界级承诺与失败语义。表格中的编号、名称、稳定性、带类型签名与错误码由 `scripts/check_abi_docs.py` 与 crate 常量/`syscall_name`/`syscall_stability`/`errno::ALL` 逐项核对，逐条契约的 `Stability`/`Errors` 行与总表互查。
> 调用约定（寄存器、`SYSCALL`/`SYSRET` 语义、返回值编码）见 [`arch/x86_64.md`](arch/x86_64.md)，错误码数值见 [`structs.md`](structs.md)。

## 总览

- **编号空间**：全局统一（仅 x86-64，无 compat 入口、无 per-arch 差异）；编号 `1..=SYSCALL_MAX` 连续、无空洞；`0` 与 `> SYSCALL_MAX` 未定义，调用返回 `-ENOSYS` 并计入 `syscall.unknown` 报告键。
- **稳定性**：全部已定义调用当前为 `stable`（`snake_user_abi::syscall::syscall_stability(nr)` 逐项给出；提升规则见 [`README.md`](README.md)）。
- **返回值**：`rax >= 0` 成功，`rax < 0` 为 `-(errno)`（`snake_user_abi::errno::neg`）；不使用全局 `errno` 变量。允许短读/短写，返回实际传输字节数。
- **错误码列**：只列契约明确写出的 `-errno`；“—”表示该调用不定义错误（总是成功或永不返回）。所有列出的名字都属于 `snake_user_abi::errno::ALL`。
- **寄存器解码**：签名按寄存器传参顺序列出。`U8`、`U32`、`I32` 取低 8 或 32 位，`I32` 再按有符号数解释。`U64` 与 `I64` 使用完整 64 位。`Ptr` 是完整 64 位的用户地址值，不是 Rust 引用。只有实际访问内存的参数才执行用户复制检查，`brk`、`mmap`、`munmap` 的地址按各自区间规则处理。`ioctl.arg` 是指针，`fcntl.arg` 是低 32 位标量。未使用的寄存器不参与校验。
- **数值边界**：先按签名解码，再检查范围，最后才允许缩窄。长度、数组字节数、地址末端、页对齐与超时换算不得回绕。PID 使用 `1..=i64::MAX`，成功返回值必须可由非负 `i64` 表示。等待使用单调时间，长超时可分段等待，禁止因换算溢出变成零等待或无限等待。
- **阻塞与非阻塞**：`/dev/console`、`/dev/input` 、管道与消息通道在无数据（或队列写满）时阻塞；若打开文件带 `O_NONBLOCK`（`SYS_OPEN`、`SYS_PIPE` 或 `SYS_CHANNEL` 的 `flags` 设置，或事后经 `SYS_FCNTL` `F_SETFL` 修改），这些调用返回 `-EAGAIN` 而不阻塞；需要同时等待多个描述符时用 `SYS_POLL`。
- **设备队列与多读者共享**：`/dev/console` 输入队列与 `/dev/input` 事件队列是**每终端独立的设备队列，同一终端的多个打开者/描述符共享消费**（不是每 fd 一份副本，同一进程开两次或父子继承读到的是同一份竞争队列）。`SYS_POLL` 的 `POLLIN` 只表示**查询时刻**队列非空；从 `poll` 返回到 `read` 之间数据可能被另一个读者消费掉，因此 `poll` 后 `read` 仍应处理阻塞或 `-EAGAIN`。

## 总表

| 编号 | 名称 | 稳定性 | 签名 | 返回 | 错误码 |
| ---: | --- | --- | --- | --- | --- |
| 1 | `SYS_YIELD` | stable | `yield()` | 0 | — |
| 2 | `SYS_EXIT` | stable | `exit(code: U8)` | 不返回 | — |
| 3 | `SYS_GETPID` | stable | `getpid()` | 当前 pid（> 0） | — |
| 4 | `SYS_SLEEP_MS` | stable | `sleep_ms(ms: I64)` | 0 | `EINVAL` `EINTR` |
| 5 | `SYS_WRITE` | stable | `write(fd: I32, buf: Ptr, len: U64)` | 实际写入字节数 | `EBADF` `EFAULT` `EAGAIN` `EPIPE` `EROFS` `EFBIG` `ENOSPC` `EINTR` `E2BIG` |
| 6 | `SYS_READ` | stable | `read(fd: I32, buf: Ptr, len: U64)` | 实际读取字节数（EOF 为 0） | `EBADF` `EFAULT` `EAGAIN` `EINVAL` `EIO` `EINTR` `E2BIG` |
| 7 | `SYS_OPEN` | stable | `open(path: Ptr, path_len: U64, flags: U32)` | 新 fd | `EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `EISDIR` `ENOTDIR` `EROFS` `EMFILE` `EACCES` |
| 8 | `SYS_CLOSE` | stable | `close(fd: I32)` | 0 | `EBADF` |
| 9 | `SYS_STAT` | stable | `stat(path: Ptr, path_len: U64, stat: Ptr)` | 0 | `EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `EACCES` |
| 10 | `SYS_BRK` | stable | `brk(addr: Ptr)` | 新的 program break | `EINVAL` `ENOMEM` |
| 11 | `SYS_MMAP` | stable | `mmap(addr: Ptr, len: U64, prot: U32, flags: U32)` | 映射基址 | `EINVAL` `ENOMEM` |
| 12 | `SYS_MUNMAP` | stable | `munmap(addr: Ptr, len: U64)` | 0 | `EINVAL` |
| 13 | `SYS_FORK` | stable | `fork()` | 父进程为子 pid，子进程为 0 | `ENOMEM` `EBUSY` |
| 14 | `SYS_EXEC` | stable | `exec(path: Ptr, path_len: U64, argv: Ptr, argc: U64)` | 成功不返回 | `EFAULT` `EINVAL` `E2BIG` `ENAMETOOLONG` `ENOENT` `EISDIR` `ENOEXEC` `ENOMEM` `EIO` `EBUSY` `EACCES` |
| 15 | `SYS_WAIT` | stable | `wait(pid: I64, status: Ptr)` | 被回收子进程 pid | `ECHILD` `EINVAL` `EFAULT` `EINTR` |
| 16 | `SYS_KILL` | stable | `kill(pid: I64)` | 0 | `EINVAL` `EPERM` `ESRCH` |
| 17 | `SYS_PIPE` | stable | `pipe(fds: Ptr, flags: U32)` | 0 | `EFAULT` `EINVAL` `EMFILE` `ENOMEM` |
| 18 | `SYS_IOCTL` | stable | `ioctl(fd: I32, request: U32, arg: Ptr)` | 模式位或 0 | `EBADF` `EFAULT` `ENOTTY` `EBUSY` `EPERM` `EINVAL` `ENOTSUP` |
| 19 | `SYS_TIME_MS` | stable | `time_ms(clock_id: U32)` | 毫秒数 | `EINVAL` `ENOSYS` |
| 20 | `SYS_DUP2` | stable | `dup2(oldfd: I32, newfd: I32)` | `newfd` | `EBADF` |
| 21 | `SYS_LSEEK` | stable | `lseek(fd: I32, offset: I64, whence: U32)` | 新文件偏移 | `EBADF` `EINVAL` `ESPIPE` `EOVERFLOW` |
| 22 | `SYS_FSYNC` | stable | `fsync(fd: I32)` | 0 | `EBADF` |
| 23 | `SYS_UNLINK` | stable | `unlink(path: Ptr, path_len: U64)` | 0 | `EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `EISDIR` `EROFS` `EACCES` |
| 24 | `SYS_MKDIR` | stable | `mkdir(path: Ptr, path_len: U64)` | 0 | `EFAULT` `EINVAL` `ENAMETOOLONG` `EEXIST` `ENOENT` `ENOTDIR` `EROFS` `EACCES` |
| 25 | `SYS_FSTAT` | stable | `fstat(fd: I32, stat: Ptr)` | 0 | `EBADF` `EFAULT` |
| 26 | `SYS_POLL` | stable | `poll(fds: Ptr, nfds: U64, timeout_ms: I64)` | 就绪条目数（超时为 0） | `EFAULT` `EINVAL` `EINTR` |
| 27 | `SYS_FCNTL` | stable | `fcntl(fd: I32, cmd: U32, arg: U32)` | `0` 或标志查询值 | `EBADF` `EINVAL` |
| 28 | `SYS_READDIR` | stable | `readdir(path: Ptr, path_len: U64, start: U64, entries: Ptr, count: U64)` | 目录项数 | `EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOMEM` `EIO` `EACCES` |
| 29 | `SYS_STATX` | stable | `statx(path: Ptr, path_len: U64, statx: Ptr)` | 0 | `EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOMEM` `EIO` `EACCES` |
| 30 | `SYS_LINK` | stable | `link(old: Ptr, old_len: U64, new: Ptr, new_len: U64)` | 0 | `EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `EISDIR` `EEXIST` `EROFS` `ENOSPC` `ENOMEM` `EIO` `EACCES` |
| 31 | `SYS_RENAME` | stable | `rename(old: Ptr, old_len: U64, new: Ptr, new_len: U64)` | 0 | `EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `EISDIR` `EROFS` `ENOMEM` `EIO` `EACCES` |
| 32 | `SYS_FLOCK` | stable | `flock(fd: I32, mode: U32)` | 0 | `EINVAL` `EBADF` `EAGAIN` `EIO` |
| 33 | `SYS_MMAP_FILE` | stable | `mmap_file(fd: I32, offset: U64, len: U64, prot: U32)` | 映射地址 | `EINVAL` `EBADF` `ENOMEM` `EIO` |
| 34 | `SYS_CHDIR` | stable | `chdir(path: Ptr, path_len: U64)` | 0 | `EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOMEM` `EIO` `EACCES` |
| 35 | `SYS_GETCWD` | stable | `getcwd(buf: Ptr, len: U64)` | 字节数 | `EFAULT` `E2BIG` |
| 36 | `SYS_EXECVE` | stable | `execve(path: Ptr, path_len: U64, argv: Ptr, argc: U64, envp: Ptr, envc: U64)` | 成功不返回 | `EFAULT` `EINVAL` `E2BIG` `ENAMETOOLONG` `ENOENT` `EISDIR` `ENOEXEC` `ENOMEM` `EIO` `EBUSY` `EACCES` |
| 37 | `SYS_SETSID` | stable | `setsid()` | 会话 ID | `EPERM` |
| 38 | `SYS_GETPGID` | stable | `getpgid()` | 进程组 ID | — |
| 39 | `SYS_FORKPG` | stable | `forkpg(pgid: I64)` | 父进程为子 pid，子进程为 0 | `EINVAL` `EPERM` `ESRCH` `ENOMEM` `EBUSY` |
| 40 | `SYS_TCSETPGRP` | stable | `tcsetpgrp(pgid: I64)` | 0 | `EINVAL` `EPERM` `ESRCH` |
| 41 | `SYS_SIGNAL` | stable | `signal(target: I64, sig: I32)` | 0 | `EINVAL` `EPERM` `ESRCH` |
| 42 | `SYS_TRY_WAIT` | stable | `try_wait(pid: I64, status: Ptr)` | 子 pid 或 0 | `EINVAL` `ECHILD` `EFAULT` |
| 43 | `SYS_SIGACTION` | stable | `sigaction(sig: I32, handler: Ptr, entry: Ptr)` | 0 | `EINVAL` `EFAULT` `ENOMEM` |
| 44 | `SYS_SIGMASK` | stable | `sigmask(mask: U64)` | 旧掩码 | `EINVAL` |
| 45 | `SYS_SIGRETURN` | stable | `sigreturn()` | 成功不返回 | `EINVAL` |
| 46 | `SYS_GETTID` | stable | `gettid()` | 当前线程 ID | 无 |
| 47 | `SYS_THREAD_CREATE` | stable | `thread_create(entry: Ptr, stack_top: Ptr, tls: Ptr, arg: U64, data: U64)` | 新线程 ID | `EINVAL` `EFAULT` `ENOMEM` `EAGAIN` |
| 48 | `SYS_THREAD_EXIT` | stable | `thread_exit(code: U32)` | 成功不返回 | `EINVAL` |
| 49 | `SYS_THREAD_JOIN` | stable | `thread_join(tid: U64)` | 线程退出值 | `EINVAL` `ESRCH` `EBUSY` |
| 50 | `SYS_SET_TLS` | stable | `set_tls(base: Ptr)` | 0 | `EFAULT` `ENOMEM` |
| 51 | `SYS_FUTEX_WAIT` | stable | `futex_wait(addr: Ptr, expected: U32, timeout_ms: I64)` | 0 | `EINVAL` `EFAULT` `ENOMEM` `EAGAIN` `ETIMEDOUT` `EINTR` |
| 52 | `SYS_FUTEX_WAKE` | stable | `futex_wake(addr: Ptr, count: U32)` | 实际唤醒数 | `EINVAL` `EFAULT` `ENOMEM` |
| 53 | `SYS_FUTEX_CANCEL` | stable | `futex_cancel(tid: U64)` | 0 | `ESRCH` `EAGAIN` |
| 54 | `SYS_GETRANDOM` | stable | `getrandom(buf: Ptr, len: U64)` | 写入字节数 | `EINVAL` `EFAULT` `ENOSYS` `EAGAIN` |
| 55 | `SYS_GETRLIMIT` | stable | `getrlimit(resource: U32)` | 当前软限制 | `EINVAL` |
| 56 | `SYS_SETRLIMIT` | stable | `setrlimit(resource: U32, limit: U64)` | 0 | `EINVAL` |
| 57 | `SYS_CHANNEL` | stable | `channel(fds: Ptr, flags: U32)` | 0 | `EFAULT` `EINVAL` `EMFILE` `ENOMEM` |
| 58 | `SYS_SEND_FD` | stable | `send_fd(channel: I32, fd: I32)` | 0 | `EBADF` `EINVAL` `EPERM` `EAGAIN` `EPIPE` `EINTR` |
| 59 | `SYS_RECV_FD` | stable | `recv_fd(channel: I32)` | 新 FD | `EBADF` `EINVAL` `EMFILE` `EAGAIN` `EPIPE` `EINTR` |
| 60 | `SYS_SHM_CREATE` | stable | `shm_create(len: U64)` | 共享内存 FD | `EINVAL` `ENOMEM` `EMFILE` |
| 61 | `SYS_GETUID` | stable | `getuid()` | 用户 ID | 无 |
| 62 | `SYS_GETGID` | stable | `getgid()` | 主组 ID | 无 |
| 63 | `SYS_SETUID` | stable | `setuid(uid: U32)` | 0 | `EINVAL` `EPERM` `EBUSY` |
| 64 | `SYS_CHMOD` | stable | `chmod(path: Ptr, path_len: U64, mode: U32)` | 0 | `EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOMEM` `EACCES` `EROFS` `EIO` |
| 65 | `SYS_CHOWN` | stable | `chown(path: Ptr, path_len: U64, uid: U32, gid: U32)` | 0 | `EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOMEM` `EACCES` `EROFS` `EIO` |

## 指针参数安全前提表

所有用户指针均不可信。`copy_from_user`、`copy_to_user` 与用户态缺页处理共用同一套页面解析规则。读入要求用户可读，写出要求用户可写。不得直接将用户地址转成 Rust 引用。通过内核直接映射复制时保持 SMAP 状态不变。若直接访问用户虚拟地址且已启用 SMAP，才用 `stac`/`clac` 包围复制，所有退出路径恢复访问限制。

| 访问情况 | 内核处理 |
| --- | --- |
| 地址运算溢出、访问越出 `[USER_BASE, USER_LIMIT)`、无 VMA、`PROT_NONE` 或方向权限不符 | 用户复制按下述错误或短传输规则处理。用户指令直接越权则终止进程。 |
| VMA 合法但匿名页尚未分配 | 按需分配清零页，或引用已经创建的共享页。不能仅凭 PTE 不存在返回 `EFAULT`。 |
| 可写私有 VMA 的 COW 页 | 读可共享，写出前先完成私有化。不得把普通只读映射升级为可写。 |
| 已建立映射 | 检查页表各级合成的用户权限及写权限。阻塞后须重新确认映射仍有效。 |
| 已提交合法 VMA 的按需物化或 COW 因内存耗尽失败 | 与用户指令缺页一致，终止当前进程并报告 `faulted(14)`。建立地址空间或提交 VMA 前的资源不足依各调用返回 `ENOMEM`。 |

**传输提交规则**：`read`、`write` 先校验 fd 和方向，长度为零直接成功。非零长度的请求若地址加长度回绕，返回 `EFAULT`，不产生传输。其余请求按实际传输逐页检查。首个交付单位无法复制时返回 `EFAULT`，已有进度时返回已交付字节数。普通文件偏移和队列消费量只计成功交付的数据。读控制台或管道时先确保目标可写，再提交消费。`/dev/input` 每次提交完整事件，跨页记录的全部目标页必须先确认可写，失败的记录不得部分写出或出队。固定大小的输出（如 `Stat`、`PipeFds`）写出前检查整个目标区间。

| 调用 | 指针参数 | 方向 | 校验与前提 | 失败 |
| --- | --- | --- | --- | --- |
| `SYS_WRITE` | `buf`（`len` 字节） | 用户 → 内核 | 通道整条发送，其他按页拷贝；跨入非法页时返回已传输字节数，首字节前即非法才返回错误；`len == 0` 返回 0（仍先校验 `fd`：无效或不可写返回 `EBADF`；有效则不触碰 `buf` 与设备） | `EFAULT` |
| `SYS_READ` | `buf`（`len` 字节） | 内核 → 用户 | 通道整条接收，其他按传输提交规则逐页写出；`len == 0` 返回 0（仍先校验 `fd`：无效或不可读返回 `EBADF`；有效则不消费、不触碰设备与 `buf`）；`/dev/input` 只返回整条 `InputEvent`（其余 `len < 24` 为 `EINVAL`，否则向下取整到 24 的倍数）；`/dev/console` 为字节流，可短读、可拆开转义序列 | `EFAULT` |
| `SYS_OPEN` / `SYS_STAT` / `SYS_UNLINK` / `SYS_MKDIR` / `SYS_CHMOD` / `SYS_CHOWN` | `path`（`path_len` 字节） | 用户 → 内核 | 长度定界（不要求 NUL、`path_len` 不含结尾 NUL），`0 < path_len <= MAX_PATH`，绝对或相对路径；内核先拷入内核缓冲再按 `snake-logic::path` 规范化 | `EFAULT` `EINVAL` `ENAMETOOLONG` |
| `SYS_STAT` / `SYS_FSTAT` | `*mut Stat` | 内核 → 用户 | 整体写出 `Stat`（24 B）；不读取调用方旧内容 | `EFAULT` |
| `SYS_EXEC` | `path`、`argv`（`argc` 个用户指针 → NUL 结尾字符串） | 用户 → 内核 | 嵌套指针逐级校验：先读指针数组，再逐个字符串；`argv == 0` 仅允许 `argc == 0`；`argc` 按完整 `u64` 判定且 `argc < MAX_ARGS`（含内核写入的结尾 NULL 槽）、字符串总字节（含 NUL）`<= MAX_ARG_BYTES` | `EFAULT` `EINVAL` `E2BIG` |
| `SYS_TRY_WAIT` | `*mut i32`（`status`） | 内核 → 用户 | 可为 NULL，暂停或退出才写入 | `EFAULT` |
| `SYS_WAIT` | `*mut i32`（`status`） | 内核 → 用户 | 可为 NULL；非 NULL 时写入 `i32` 退出状态；写失败则子进程保持僵尸 | `EFAULT` |
| `SYS_PIPE` | `*mut [i32; 2]`（输出）、`flags` | 内核 → 用户（仅数组） | 写入 `[read_end, write_end]`；`flags` 仅允许 `O_NONBLOCK`/`O_CLOEXEC`（按 `u32` 取低 32 位），其他位 `EINVAL`；校验顺序 `flags` → `EMFILE` → `ENOMEM` → `EFAULT`，任一失败不安装任何 fd | `EFAULT` `EINVAL` |
| `SYS_CHANNEL` | `*mut [i32; 2]`（输出）、`flags` | 内核 → 用户 | 写入两个双向 FD，复制失败时回收两端。 |
| `SYS_IOCTL` | `arg` | 按请求 | TTY 写出 `TtySize`，input 获取独占权，fb0 写出 `FbInfo`、获取显示权或读入 `FbPresent` 和像素 | `EFAULT` `ENOTTY` `EINVAL` |
| `SYS_READDIR` | `path`、`entries` | 路径输入、目录项输出 | 按完整 `Dirent` 写出，最多 64 项 | `EFAULT` |
| `SYS_STATX` | `path`、`statx` | 路径输入、元数据输出 | 写出完整 `Statx` | `EFAULT` |
| `SYS_LINK` / `SYS_RENAME` | `old`、`new` | 用户 → 内核 | 各自按路径长度复制 | `EFAULT` `EINVAL` `ENAMETOOLONG` |
| `SYS_POLL` | `fds`（`nfds` 个 `PollFd`，每项 8 B；`nfds` 按完整 `u64` 判定） | 用户 → 内核读 `fd`/`events`；内核 → 用户只写 `revents` | `nfds <= MAX_FDS`；内核先整体拷入内核缓冲，等待结束后只把每项的 `revents` 写回（`fd`/`events` 保持原值）；`nfds == 0` 时 `fds` 可为 0 | `EFAULT` |

## `/dev/console` 字符语义

`/dev/console` 读方向提供翻译后的键盘字节流（当前为 US ASCII），原始键码经 `/dev/input`。写方向接受 UTF-8。

两个设备均按进程的终端绑定路由。新输入只进入正在显示的终端，切换后原终端保留已排队的输入。后台写入更新对应终端的网格和历史。显示与输入均未独占时，Alt+F1/F2 选择已启用的终端，Shift+PageUp/PageDown 浏览滚屏历史，这些快捷键不产生控制台字节。

**规范输入**　开启 `TTY_ICANON` 后，read 或 poll 处理终端队列。退格和 Ctrl+H 删一字节，Ctrl+U 清行，Enter 提交并保留换行，Ctrl+D 提交但不追加字节，空行 Ctrl+D 使一次读取返回 0。最多 255 个 ASCII 字节加换行。完整行或 EOF 才可读，短读保留余下内容。`TTY_ECHO` 独立控制回显。

**作业控制**　每终端最多一个会话。普通 `fork` 继承 SID 和 PGID，`exec` 保留两者。独占输入期间由程序解释按键。否则，前台为作业组时，Ctrl+C 和 Ctrl+Z 分别向整组发送 `SIGINT` 和 `SIGTSTP`，不再排入字节流。提示符下仍交给行编辑器。后台作业组读终端或申请输入、显示独占权时整组暂停，恢复后重新检查。终端输出不受限制。会话首领退出时内核终止剩余成员。

**读（`SYS_READ`）**：只处理按键按下事件（`value == 1`；松开事件不产生字节；阶段 7 无键盘自动重复）。读方向是**字节流而非消息流**：`SYS_READ` 允许短读，返回值是实际复制的字节数，可能小于 `len`，也可能只包含一条转义序列的前缀；调用方（`sh`/libc）必须用增量解析状态机跨多次 `read` 拼装转义序列。键盘 Backspace 在控制台输入流中产生 `0x7F`，回写到 `/dev/console` 时按上表 `0x08` 同样做退格擦除。`len == 0` 返回 0 且不消费输入。阶段 7 无行规程/规范模式（始终 raw）与 termios。键盘布局仅 US（ASCII），未列出的键（F1–F12、小键盘、媒体键、修饰键本身）丢弃。

| 输入 | 输出字节 |
| --- | --- |
| 可打印键（`0x04..=0x38` 主键区） | ASCII `0x20..=0x7E`（Shift 与 CapsLock 生效；CapsLock 只影响字母） |
| Ctrl + 字母 | `0x01..=0x1A`（Ctrl+A=`0x01` … Ctrl+Z=`0x1A`；Ctrl+C=`0x03`、Ctrl+D=`0x04`） |
| Enter | `0x0A`（`\n`） |
| Backspace | `0x7F` |
| Tab | `0x09` |
| Esc | `0x1B` |
| 方向键 Up / Down / Right / Left | `ESC [ A` / `ESC [ B` / `ESC [ C` / `ESC [ D` |
| Home / End | `ESC [ H` / `ESC [ F` |
| Insert / Delete | `ESC [ 2 ~` / `ESC [ 3 ~` |
| PageUp / PageDown | `ESC [ 5 ~` / `ESC [ 6 ~` |

**写（`SYS_WRITE`）**　控制台按共享字节流增量解码 UTF-8，残缺前缀留待后续写入，非法序列产生替代字符。支持有限的 ANSI CSI 序列。`ESC [` 后的参数与结束字节可分多次写入，同一控制台共享解析状态。支持 `A/B/C/D` 移动、`H/f` 定位、`K` 清至行尾、`2J` 清屏、`?25h/l` 显示或隐藏光标、`m` 设置前景色（30–37、90–97，0 或 39 复位）。最多 4 个参数，未知 CSI 被忽略。

| 写入字节 | 行为 |
| --- | --- |
| `0x0A`（`\n`） | 回到第 0 列并换到下一行（CR+LF） |
| `0x0D`（`\r`） | 光标回到当前行第 0 列 |
| `0x09`（`\t`） | 前进到下一个 8 列的倍数（用空格填充） |
| `0x08`（退格）或 `0x7F`（DEL） | 退至本行前一个字符起点并擦除整字，宽字符占两列。行首无操作 |
| `0x20..=0x7E` | 写入可打印 ASCII 字符，到达行尾自动换行 |
| UTF-8 多字节字符 | 中文点阵范围占两列，行尾余一列时先换行。缺字显示 `?`，C1 控制字符忽略 |
| 其他 ASCII 控制字节 | `0x1B` 引入转义序列，其余忽略 |

## 逐条契约

### 1. `SYS_YIELD` — yield

- **What**：主动让出当前进程的 CPU 时间片（调度提示）。
- **Args**：无。
- **Returns**：0。定时器同样会抢占 ring 3，因此该调用只是 hint，不保证切换。
- **Errors**：无。
- **Stability**：stable。

### 2. `SYS_EXIT` — exit

- **What**：终止当前进程，释放 FD、地址空间与内核栈。
- **Args**：`code`（低 8 位生效）。
- **Returns**：永不返回。`wait` 得到的状态为 `status::exited(code & 0xFF)`。
- **Errors**：无。
- **Stability**：stable。

### 3. `SYS_GETPID` — getpid

- **What**：返回当前进程 pid。
- **Args**：无。
- **Returns**：正整数 pid（单调递增、不复用）。
- **Errors**：无。
- **Stability**：stable。

### 4. `SYS_SLEEP_MS` — sleep_ms

- **What**：让当前进程睡眠 `ms` 毫秒（tick 精度，`TICK_HZ`）。
- **Args**：`ms`，`0 <= ms <= 600_000`。
- **Returns**：0。
- **Errors**：`EINTR`（等待被用户回调打断）、`EINVAL`（负值或超过上限）。
- **Stability**：stable。

### 5. `SYS_WRITE` — write

- **What**：向 FD 写字节；允许短写，返回实际写入数。
- **Args**：`fd`（低 32 位 `i32`）、`buf`、`len`（完整 `u64`）。
- **Returns**：`0..=len` 实际写入字节数（`buf + len` 区间溢出或完全在用户地址空间外返回 `EFAULT`；跨页部分非法时允许部分传输后返回已写数）；`len == 0` 返回 0（仍先校验 `fd`：无效或不可写返回 `EBADF`；有效则返回 0 且不触碰缓冲区或设备）；管道满时阻塞到至少 1 字节可写即返回写入数（允许短写），带 `O_NONBLOCK` 时满则 `-EAGAIN`；写端关闭/无读端的管道返回 `EPIPE`；`/dev/console` 按上表最小控制集合绘制，其余字节忽略；只读 FAT32 挂载返回 `EROFS`；ramfs 单文件超限 `EFBIG`、总容量或文件数超限 `ENOSPC`。
- **Errors**：`E2BIG`（通道消息超过单条上限）、`EINTR`（等待被用户回调打断）、`EBADF`（fd 无效或不可写，如 `/dev/input` 不可写）、`EFAULT`（缓冲区非法且首字节前即失败）、`EAGAIN`（`O_NONBLOCK` 且管道写满）、`EPIPE`、`EROFS`、`EFBIG`、`ENOSPC`。
- **Safety**：`buf` 为用户缓冲区（见上表），内核逐页 `copy_from_user`。
- **Stability**：stable。

### 6. `SYS_READ` — read

`/dev/kmsg` 仅允许 root 打开，是只读 UTF-8 字节流，每行格式为 `等级 [秒.毫秒] 模块: 正文`。独立打开各自从最早保留记录开始，`dup2` 和 `fork` 共享游标，禁止定位。普通读取以打开时的末尾为界，到达后返回 EOF。设置 `O_NONBLOCK` 后继续读新记录，追平时返回 `EAGAIN`。清除此位恢复原快照边界，不回退游标。`poll` 只报告 `POLLIN`，快照模式下 EOF 也可读，跟踪模式下有新数据或发生覆盖时就绪。若未读数据被覆盖，返回 `EIO` 并将游标移至首条保留记录或快照末尾。

- **What**：从 FD 读字节；允许短读，返回实际读取数。
- **Args**：`fd`（低 32 位 `i32`）、`buf`、`len`（完整 `u64`）。
- **Returns**：`0..=len`；`len == 0` 返回 0（仍先校验 `fd`：无效或不可读返回 `EBADF`；有效则返回 0，不消费输入、不触碰设备与缓冲区）；`/dev/console` 返回内核翻译的 ASCII 字符流（见上节：US 布局、Shift/CapsLock/Ctrl、固定转义序列），默认按字节读取，内核默认不回显，无输入时阻塞到至少 1 字节可用后返回可用字节（**允许短读，可拆开转义序列**，调用方用增量状态机拼装），带 `O_NONBLOCK` 时无数据返回 `-EAGAIN`；`/dev/input` 返回整条 `InputEvent`（原始 HID 键码；`len == 0` 返回 0，其余 `len < 24` 返回 `EINVAL`，否则按 24 向下取整），无事件阻塞或 `O_NONBLOCK` 下 `-EAGAIN`（`/dev/input` 为全局共享队列，多个读者竞争消费，不保证每个读者看到全部事件）；管道空且有写端时阻塞（`O_NONBLOCK` 下 `-EAGAIN`），写端全关后 EOF；普通文件到末尾返回 0；`/dev/null` 返回 0。
- **Errors**：`E2BIG`（通道非空缓冲区容不下队首消息）、`EINTR`（等待被用户回调打断）、`EIO`（`/dev/kmsg` 游标落后于保留记录，或控制组交出前台后尝试读取终端）、`EBADF`（fd 无效或不可读）、`EFAULT`、`EAGAIN`（`O_NONBLOCK` 且无数据）、`EINVAL`（`/dev/input` 的 `0 < len < 24` 或通道队首为句柄）。
- **Safety**：`buf` 为用户缓冲区（见上表），按本节前的传输提交规则执行 `copy_to_user`，仅消费并报告已成功写出的字节或完整记录。
- **Stability**：stable。

### 7. `SYS_OPEN` — open

- **What**：按路径打开文件并返回 FD；打开目录返回 `EISDIR`。
- **Args**：`path`、`path_len`、`flags`（访问模式 `O_RDONLY` 默认 / `O_WRONLY` / `O_RDWR`，可选 `O_EXCL`（须配合 O_CREATE，否则 EINVAL。可写挂载上目标已存在时返回 EEXIST）/`O_CREATE`/`O_TRUNC`/`O_APPEND`/`O_CLOEXEC`/`O_NONBLOCK`）。
- **Returns**：新 fd（`0..MAX_FDS`），带 `O_CLOEXEC` 时该标志记在描述符上，`SYS_EXEC` 成功时关闭（可用 `SYS_FCNTL` `F_SETFD` 改）；`O_NONBLOCK` 记在打开文件上，影响后续 `SYS_READ`/`SYS_WRITE`（可用 `SYS_FCNTL` `F_SETFL` 改）。`/dev/input` 和 `/dev/kmsg` **仅允许 `O_RDONLY`**（`O_WRONLY`/`O_RDWR` 返回 `EINVAL`，`O_NONBLOCK`/`O_CLOEXEC` 允许叠加），打开后只经 `SYS_READ`/`SYS_POLL`/`SYS_CLOSE`/`SYS_FCNTL` 访问。
- **Errors**：`EACCES`（访客限制）、`EFAULT`（路径或内核缓冲拷贝失败）、`EINVAL`（空路径、嵌入 NUL、未知 flags 位、`O_TRUNC` 或 `O_APPEND` 未带写权限、`O_CREATE`/`O_TRUNC` 作用于已有非普通文件如 `/dev/*`；`/dev/input` 或 `/dev/kmsg` 访问模式非 `O_RDONLY`）、`ENAMETOOLONG`（总长超 `MAX_PATH` 或组件超 `MAX_NAME`）、`ENOENT`、`EISDIR`（目录，优先于标志检查）、`ENOTDIR`、`EROFS`（只读挂载上创建/截断/写打开）、`EMFILE`（FD 表满）。
- **Safety**：`path` 为长度定界用户缓冲区（见上表）。
- **Stability**：stable。

### 8. `SYS_CLOSE` — close

- **What**：关闭 FD；最后一个引用释放后打开文件描述符被回收（`unlink` 的延迟释放也在此发生）。
- **Args**：`fd`。
- **Returns**：0。
- **Errors**：`EBADF`。
- **Stability**：stable。

### 9. `SYS_STAT` — stat

- **What**：按路径查询文件元数据。
- **Args**：`path`、`path_len`、`*mut Stat`。
- **Returns**：0，并向 `Stat` 写入 `size`/`mtime`/`kind`/`mode`（`/tmp` 返回节点权限，其他挂载保留类型默认值，未知 `mtime` 为 0）。
- **Errors**：`EACCES`（访问受限）、`EFAULT`、`EINVAL`、`ENAMETOOLONG`、`ENOENT`、`ENOTDIR`。
- **Safety**：`path` 用户读、`Stat` 内核写（见上表）。
- **Stability**：stable。

### 10. `SYS_BRK` — brk

- **What**：查询/设置 program break（映像末尾向上取整到页的初始值 `initial_brk`）；采用**按需分页（demand-zero）**模型，`brk` 只管理 VMA（虚拟内存区域）而不预分配物理页。
- **Args**：`addr`；`addr == 0` 仅查询；非零 `addr` 必须页对齐且在 `[initial_brk, USER_BRK_LIMIT]` 内。
- **Returns**：新的（或当前的）break（总是页对齐）；收缩立即从 VMA 与页表中解除并释放已物化的物理页；增长只扩展 VMA（新区间在页表中尚未 present，首次合法访问（含内核用户复制）按需分配并清零后映射）；初始 break 已等于 `USER_BRK_LIMIT` 时只能查询或保持原值。调用方在首次触碰某页前应确保 break 已覆盖该页，否则访问未映射 VMA 外的地址仍触发 `#PF` 并终止进程。
- **Errors**：`EINVAL`（非零 `addr` 未页对齐或越界）、`ENOMEM`（仅当建立/扩展 VMA 或页表元数据本身分配失败时返回，此时 break 保持原值，不做部分扩展）。注意：物理页不在 `SYS_BRK` 阶段分配，因此物理内存耗尽**不会**通过 `SYS_BRK` 返回 `ENOMEM`，而是延后到首次按需物化失败时**终止当前进程**（写入退出状态 `status::faulted(14)`，`proc.fault = 14`）。
- **Stability**：stable。

### 11. `SYS_MMAP` — mmap

- **What**：建立匿名映射（**按需分页** VMA；阶段 7 只支持匿名映射，`flags` 必须含 `MAP_ANONYMOUS`）。
- **Args**：`addr`、`len`、`prot`（`PROT_READ|PROT_WRITE|PROT_EXEC` 子集，0 即 `PROT_NONE` 允许；`PROT_WRITE|PROT_EXEC` 同时出现返回 `EINVAL`，W^X；未知位返回 `EINVAL`。x86-64 上 W 或 X 隐含 R，有效权限仅为无、R、RW、RX，见 `types::effective_prot`。VMA 和用户复制采用同一有效权限。用户指令越权触发 `#PF` 终止）、`flags`（必须含 `MAP_ANONYMOUS`，且 `MAP_PRIVATE`/`MAP_SHARED` 恰带其一；可选 `MAP_FIXED`）。
- **Returns**：映射基址；无 `MAP_FIXED` 时忽略 `addr`，从 `[USER_MMAP_BASE, USER_MMAP_TOP)` 选空闲区间；有 `MAP_FIXED` 时要求页对齐且在窗口内，并替换所有被重叠的既有映射（可跨多个映射）；`len` 向上取整到页。**建立映射时不分配/清零物理页**：各页首次合法访问（含取指和用户复制）才按需物化并映射（`PROT_NONE` 页不 present 且拒绝访问，访问即异常终止）。`MAP_FIXED` 的原子性是**区间 VMA 替换原子化**：VMA 记录与区间合并/拆分先在内核元数据中备好并一次性提交（失败时原 VMA 完全不变），无需“先分配全部物理页”；`MAP_PRIVATE` 在 `fork` 后按页 COW（未物化的按需零页父子各自缺页），`MAP_SHARED` 匿名页由父子按共享对象与页偏移共同引用，即使 `fork` 时尚未物化，任一方首次创建的清零页也必须对另一方可见且一侧 `munmap` 不影响另一侧。合法 VMA 的按需物化或 COW 若因内存耗尽失败，内核**终止当前进程**（`status::faulted(14)`，`proc.fault = 14`），不进入内核 `fatal` panic。
- **Errors**：`EINVAL`（`len == 0`、页对齐或所需地址运算溢出、flags/prot 组合非法、`MAP_FIXED` 未对齐或越界）、`ENOMEM`（`mmap` 窗口内无足够连续空闲 VMA 区间，或 VMA/页表元数据分配失败——此时原映射全部保持不变）。
- **Stability**：stable。

### 12. `SYS_MUNMAP` — munmap

- **What**：解除匿名映射。
- **Args**：`addr`（页对齐且在 mmap 窗口内）、`len`（必须非零，向上取整到页，`addr + len` 不得越过 `USER_MMAP_TOP`）。
- **Returns**：0；未映射的页是空操作成功。
- **Errors**：`EINVAL`（`len == 0`、计算溢出、`addr` 未对齐、不在窗口内，或向上取整后的 `addr + len` 越过 `USER_MMAP_TOP`）。
- **Stability**：stable。

### 13. `SYS_FORK` — fork

- **What**：复制当前进程（地址空间 COW，FD 表复制；`O_CLOEXEC` 只在 `exec` 生效）。
- **Args**：无。
- **Returns**：父进程得到子 pid，子进程得到 0。
- **Errors**：`EBUSY`（仍有未回收的工作线程） `ENOMEM`（进程槽、页表或内核栈不足；原进程保持可运行）。
- **Stability**：stable。

### 14. `SYS_EXEC` — exec

- **What**：用磁盘上的 ELF 映像替换当前进程映像（仅静态非 PIE `ET_EXEC`，相对路径基于进程工作目录，加载器要求映像带 ABI note，见 `arch/x86_64.md`）。
- **Args**：`path`、`path_len`、`argv`（用户指针数组，`argc == 0` 时可为 0）、`argc`（完整 `u64`，要求 `< MAX_ARGS`）。
- **Returns**：成功不返回；失败时旧映像保持完整。ELF `PT_LOAD` 段（含 BSS 零尾）在装载时直接映射并清零/写入初值（按页合并权限、W^X）；内核写入结尾 NULL 并构造初始栈（`argc/argv/NULL/envp NULL/auxv`，见 `arch/x86_64.md`），进入 `e_entry` 时 `rsp % 16 == 0`，故 `e_entry` 须为汇编 `_start` 蹦床（推荐 `snake_user_libc::entry!`）；成功时关闭带 `O_CLOEXEC` 的 FD。
- **Errors**：`EACCES`（访问受限）、`EBUSY`（仍有未回收的工作线程） `EFAULT`（非法用户地址）、`EINVAL`（路径非 UTF-8、含 NUL、为空、超过 `MAX_PATH`，或 `argc > 0` 且 `argv == 0`）、`ENAMETOOLONG`（分量或解析后的路径超限）、`E2BIG`（参数数量或总字节超限）、`ENOENT`（路径不存在）、`EISDIR`（目录）、`ENOEXEC`（映像格式或配额不符）、`ENOMEM`（准备新映像时分配失败）、`EIO`（设备错误、文件损坏或短读）。
- **Safety**：先复制指针数组，再逐页读到各字符串的 NUL。读取旧映像时若合法用户页物化失败，进程以 `faulted(14)` 终止。普通错误保留原映像和全部 FD。
- **Stability**：stable。

### 15. `SYS_WAIT` — wait

- **What**：阻塞等待并回收一个子进程；已退出的子进程立即回收不阻塞。
- **Args**：`pid`（按 `i64` 解释：`-1` 任一子进程，正数必须是直接子进程，`0` 或 `< -1` 返回 `EINVAL`）、`*mut i32`（`status`，可为 NULL）。
- **Returns**：被回收子进程的 pid；状态按 `snake_user_abi::status` 编码（`exited`/`killed`/`faulted`，见 `structs.md`）；先写 `status` 再释放子进程槽，写失败时子进程保持僵尸、调用返回 `EFAULT`，调用方可用有效指针重试；孤儿重挂到 PID 1。
- **Errors**：`EINTR`（等待被用户回调打断）、`ECHILD`（无子进程或正数 pid 不是直接子进程）、`EINVAL`（`pid == 0` 或 `< -1`）、`EFAULT`（`status` 指针非法；子进程保持僵尸）。
- **Safety**：`status` 可为 NULL，非 NULL 时内核写 `i32`（见上表）。
- **Stability**：stable。

### 16. `SYS_KILL` — kill

- **What**：请求终止指定进程，包括调用者自身。PID 1 受保护。
- **Args**：`pid`（必须为正）。
- **Returns**：成功返回 0。目标以 `status::killed()` 退出。内核立即唤醒可中断等待，其他内核操作完成后在返回用户态前终止。`kill(getpid())` 成功时不返回。僵尸保留原状态，重复请求成功。`wait`、`sleep_ms`、阻塞读写和 `poll` 等待均可中断。
- **Errors**：`EINVAL`（`pid <= 0`）、`EPERM`（目标为 PID 1，或目标存活且超出权限。PID 1 可管理其他进程，会话首领可管理本会话，普通作业限本组且不能终止首领。除 PID 1 外可终止自己）、`ESRCH`（不存在或已回收）。
- **Stability**：stable。

### 17. `SYS_PIPE` — pipe

- **What**：创建匿名管道（容量 `PIPE_CAPACITY` 字节，内核环形缓冲，不落 ramfs）；`flags` 在创建时设置两端的标志。
- **Args**：`*mut [i32; 2]`（输出）、`flags`（按 `u32` 取低 32 位；允许 `O_NONBLOCK` 与 `O_CLOEXEC` 的任意组合；其他位返回 `EINVAL`）。`O_NONBLOCK` 设在两端的打开文件描述上，`O_CLOEXEC` 设在两个描述符上。校验顺序：`flags`（`EINVAL`）→ FD 表空位（`EMFILE`）→ 缓冲分配（`ENOMEM`）→ 写出 `[read_end, write_end]`（`EFAULT`）。
- **Returns**：0，并写入 `[read_end, write_end]`；读在空且有写端时阻塞（`O_NONBLOCK` 下 `-EAGAIN`）、返回可用字节（短读）；写在满时阻塞（`O_NONBLOCK` 下 `-EAGAIN`）、至少 1 字节可写即写入并返回（允许短写）；写端全关后读端 EOF，读端全关后写返回 `EPIPE`。任一失败都不安装任何 fd、不占用 FD 槽位、不泄漏缓冲（写出失败时回滚已分配的描述符与缓冲）。
- **Errors**：`EINVAL`（`flags` 含未知位；先于其他检查）、`EMFILE`（FD 表不足两个空位）、`ENOMEM`（环形缓冲分配失败）、`EFAULT`（指针非法，写出失败时回滚）。
- **Safety**：输出数组由内核写出（见上表）；`flags` 仅做位检查；`flags` 校验先于指针写出。
- **Stability**：stable。

### 18. `SYS_IOCTL` — ioctl

- **What**：`IOCTL_TTY_GETSIZE` 查询终端行列数。`IOCTL_INPUT_GRAB` 独占 `/dev/input`。`/dev/fb0` 支持查询、独占和矩形提交，见 [请求表](structs.md)。
- **Args**：`fd`、`request`、`arg`。
- `IOCTL_TTY_FLUSH_INPUT` 清空所绑定终端排队的字节和原始事件，以及调用进程的暂存行。成功返回 0。非控制台返回 `ENOTTY`，非 root 返回 `EPERM`，非零参数返回 `EINVAL`。
- `IOCTL_TTY_GETMODE` 直接返回当前进程的模式位。`IOCTL_TTY_SETMODE` 按值传入 `TTY_ICANON` 与 `TTY_ECHO` 的组合，未知位返回 `EINVAL`。仅适用于控制台。默认 0，切换规范模式或重绑终端会丢弃该进程暂存的行。fork 继承模式但不复制暂存行，exec 沿用模式。
- `IOCTL_TTY_BIND` 只允许 PID 1 在控制台 fd 上传入终端编号 1 或 2。绑定作用于进程的控制台与原始输入，随 fork 继承、exec 保留，不切换屏幕。非 PID 1 返回 `EPERM`，编号越界返回 `EINVAL`，持有显示或输入独占权时返回 `EBUSY`。只有当前显示的终端能获取独占权。
- **Returns**：`IOCTL_TTY_GETMODE` 返回模式位，其余请求返回 0。获取显示权需可写 fd，同一进程的同一打开文件及其副本可重复获取。`fork` 不继承显示权或输入独占权，最后一个持有者副本关闭、成功 `exec` 或进程终止时恢复终端。
- `IOCTL_INPUT_GRAB` 绑定到当前进程的打开文件，重复获取成功，其他打开文件或进程获取时返回 `EBUSY`。独占期间只有持有者的描述符及副本能读取原始事件，其他读取阻塞或返回 `EAGAIN`，`poll` 不报告可读。新按键不进入终端字节流。获取和释放时清空待处理的原始事件，显示权独立管理。
- **Errors**：`EBADF`（无效 fd 或只读获取）、`EFAULT`（非法地址）、`ENOTTY`（请求不适用）、`EBUSY`（已占用）、`EPERM`（无权提交）、`EINVAL`（矩形或步长非法）、`ENOTSUP`（无显示后端）。
- **Safety**：内核复制全部有效行后才更新屏幕，失败不会显示部分矩形。`/dev/fb0` 不支持流式读写，非空读写返回 `EBADF`。
- **Stability**：stable。

### 19. `SYS_TIME_MS` — time_ms

- **What**：查询时钟。
- **Args**：`clock_id`：`CLOCK_MONOTONIC`（开机以来毫秒）或 `CLOCK_REALTIME`（Unix 纪元以来毫秒；RTC 按 UTC 解释，不提供时区，秒精度故毫秒部分恒为 0，与 `Stat.mtime` 同一时钟源）。
- **Returns**：`i64` 毫秒数。
- **Errors**：`EINVAL`（未知 clock id）、`ENOSYS`（`CLOCK_REALTIME` 且 RTC 不可用——不返回 0 或纪元时间以免与真实时间混淆）。
- **Stability**：stable。

### 20. `SYS_DUP2` — dup2

- **What**：把 `oldfd` 复制到指定号 `newfd`。
- **Args**：`oldfd`、`newfd`（`0..MAX_FDS`）。
- **Returns**：`newfd`；若 `newfd` 已打开则先关闭；`newfd == oldfd` 为空操作成功；新描述符清 `O_CLOEXEC`（标志属描述符，不属打开文件）；与 `oldfd` 共享打开文件与偏移。
- **Errors**：`EBADF`（`oldfd` 未打开或 `newfd` 越界）。
- **Stability**：stable。

### 21. `SYS_LSEEK` — lseek

- **What**：重定位文件偏移。
- **Args**：`fd`、`offset: i64`、`whence`（`SEEK_SET`/`SEEK_CUR`/`SEEK_END`）。
- **Returns**：新偏移（非负）；允许 seek 过文件末尾（随后读返回 0）；在越过 EOF 的偏移写入时，ramfs 与 FAT32 均把空洞补零（不产生稀疏文件），并受与普通写入相同的上限约束（单文件 `EFBIG`、ramfs 容量/条目 `ENOSPC`）。
- **Errors**：`EBADF`、`EINVAL`（`whence` 非法或结果为负）、`ESPIPE`（管道、控制台等不可 seek 的 FD）、`EOVERFLOW`（数学结果超过 `i64::MAX`）。失败时共享偏移保持原值，见 `types::seek_position`。
- **Stability**：stable。

### 22. `SYS_FSYNC` — fsync

- **What**：刷新描述符到持久介质。
- **Args**：`fd`。
- **Returns**：0；ramfs、`/dev/*` 与管道为空操作成功；FAT32 在 `disk-write` 构建刷设备，只读构建无脏页直接成功。
- **Errors**：`EBADF`。
- **Stability**：stable。

### 23. `SYS_UNLINK` — unlink

- **What**：删除文件（打开中的文件延迟到最后一次 `close` 释放）；目录一律 `EISDIR`（阶段 7 无 `SYS_RMDIR`）。
- **Args**：`path`、`path_len`。
- **Returns**：0。
- **Errors**：`EACCES`（访客限制）、`EFAULT`、`EINVAL`、`ENAMETOOLONG`、`ENOENT`、`ENOTDIR`、`EISDIR`（任何目录，空或非空）、`EROFS`。
- **Safety**：`path` 为长度定界用户缓冲区（见上表）。
- **Stability**：stable。

### 24. `SYS_MKDIR` — mkdir

- **What**：创建目录。
- **Args**：`path`、`path_len`。
- **Returns**：0。
- **Errors**：`EACCES`（访客限制）、`EFAULT`、`EINVAL`、`ENAMETOOLONG`、`EEXIST`、`ENOENT`（父目录不存在）、`ENOTDIR`、`EROFS`。
- **Safety**：`path` 为长度定界用户缓冲区（见上表）。
- **Stability**：stable。

### 25. `SYS_FSTAT` — fstat

- **What**：按已打开的 FD 查询元数据。
- **Args**：`fd`、`*mut Stat`。
- **Returns**：0，并写入 `Stat`。
- **Errors**：`EBADF`、`EFAULT`。
- **Safety**：`Stat` 由内核整体写出（见上表）。
- **Stability**：stable。

### 26. `SYS_POLL` — poll

- **What**：同时等待多个描述符就绪（`/dev/console`、`/dev/input`、管道读写端、普通文件、`/dev/null`、`/dev/kmsg`）；控制台 fd 可请求 `POLLCHILD`。直接子进程有未回收的退出状态或未确认的暂停时置位。`poll` 不消费状态，成功 `try_wait` 确认暂停，继续运行取消暂停通知。
- **Args**：`fds`（`*mut PollFd` 数组，每项 8 B）、`nfds`（完整 `u64`，要求 `<= MAX_FDS`；仅当 64 位 `nfds` 真正等于 0 且 `timeout_ms >= 0` 时纯睡眠至多 `timeout_ms` 后返回 0，`0x1_0000_0000` 之类高位非零值因 `> MAX_FDS` 返回 `EINVAL`）、`timeout_ms: i64`（`0` 立即轮询、`-1` 无限等待、正值最多等待该毫秒数；`< -1` 为 `EINVAL`；正超时按 `TICK_HZ` tick 计时，与 `SYS_SLEEP_MS` 同粒度，实际可能多等至多一个 tick）。
- **Returns**：`revents != 0` 的条目数（超时为 0）；每项的 `fd`/`events` 保持调用方传入值，内核只写 `revents`。就绪规则：普通文件与 `/dev/null` 对请求的 `POLLIN`/`POLLOUT` 恒就绪；`/dev/console` 在前台有可读字节时置 `POLLIN`（规范模式需完整行或 EOF）、恒置 `POLLOUT`；`/dev/input` 在查询时刻有事件时置 `POLLIN`（两者均在同一终端内共享，就绪到 `read` 之间可能被其他读者消费，见“设备队列与多读者共享”）；管道读端有数据置 `POLLIN`、所有写端关闭后置 `POLLHUP`；管道写端有空间置 `POLLOUT`、无读端置 `POLLERR`。`fd < 0` 忽略（`revents = 0`）；非负但越界或未打开置 `POLLNVAL`；`POLLERR`/`POLLHUP`/`POLLNVAL` 与请求的 `events` 无关，未知 `events` 位忽略。等待可被 `SYS_KILL` 中断。
- **Errors**：`EINTR`（等待被用户回调打断）、`EFAULT`（`fds` 非法）、`EINVAL`（`nfds > MAX_FDS`、`timeout_ms < -1`、或 `nfds == 0` 且 `timeout_ms == -1`）。
- **Safety**：`fds` 数组先整体拷入内核缓冲，等待结束后只写回每项 `revents`（见上表）；`PollFd` 无 padding。
- **Stability**：stable。

### 27. `SYS_FCNTL` — fcntl

- **What**：查询或修改已打开描述符的描述符标志（`F_GETFD`/`F_SETFD`）与打开文件状态标志（`F_GETFL`/`F_SETFL`）。ABI v1 只提供最小子集，不支持 POSIX 记录锁、信号通知或任意 `O_APPEND` 动态开关。
- **Args**：`fd`（低 32 位按 `i32` 解释）、`cmd`（`u32` 取低 32 位，取 `F_GETFD`/`F_SETFD`/`F_GETFL`/`F_SETFL`，数值见 `structs.md`）、`arg`（`u32` 取低 32 位，仅 `F_SETFD`/`F_SETFL` 使用；`F_GETFD`/`F_GETFL` 忽略）。
- **Returns**：`F_GETFD` 返回描述符标志（当前仅 `O_CLOEXEC` 位有效，其余位为 0）；`F_SETFD` 仅取 `arg` 的 `O_CLOEXEC` 位写入描述符（其余位忽略），返回 0；`F_GETFL` 返回打开文件的访问模式（`O_RDONLY`/`O_WRONLY`/`O_RDWR`，可用 `O_ACCMODE` 掩码取出）与状态位（含 `O_APPEND`/`O_NONBLOCK` 等已设置状态位，不含 `O_CREATE`/`O_TRUNC`，也不含描述符标志 `O_CLOEXEC`）；`F_SETFL` 仅取 `arg` 的 `O_NONBLOCK` 位更新打开文件（其余 `arg` 位忽略，访问模式与 `O_APPEND` 不变），返回 0。`F_SETFL` 改的是底层打开文件，因此同一打开文件的其他 fd（如 `dup2`/`fork` 共享者）同步看到 `O_NONBLOCK` 变化；`F_SETFD` 只改当前进程的单个 FD 表项。
- **Errors**：`EBADF`（`fd` 无效或未打开）、`EINVAL`（`cmd` 不在 `1..=4` 内）。
- **Stability**：stable。

### 28. `SYS_READDIR` — readdir

- **What**：按目录顺序枚举直接子项，包含直接挂载点，省略 `.` 和 `..`。
- **Args**：`path` 和 `path_len` 指定绝对或相对路径，`start` 是从 0 开始的条目序号，`entries` 指向容量为 `count` 的 `Dirent` 数组。
- **Returns**：本次写出的条目数，最多 64。容量为 0 或到达末尾时返回 0。下次按返回值推进序号，跨调用修改目录可能造成遗漏或重复。
- **Errors**：`EACCES`（访问受限）、`EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOMEM` `EIO`。
- **Safety**：逐条验证整个输出范围，首条地址无效返回 `EFAULT`，后续地址无效返回已写条目数。用户页物化失败按通用规则处理。
- **Stability**：stable。

### 29. `SYS_STATX` — statx

- **What**：查询文件身份、类型、长度、权限位和所有者。
- **Args**：`path` 和 `path_len` 指定绝对或相对路径，`statx` 指向可写的 `Statx`。
- **Returns**：成功返回 0。
- **Errors**：`EACCES`（访问受限）、`EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOMEM` `EIO`。
- **Safety**：先复制路径，再验证并写出 40 字节，地址无效返回 `EFAULT`。
- **Stability**：stable。

### 30. `SYS_LINK` — link

- **What**：创建普通文件的硬链接，目标必须不存在。
- **Args**：`old`、`new` 及各自的字节长度。同一可写挂载内的绝对或相对路径，支持 `/tmp`、可写 `/src` 和持久化根卷。
- **Returns**：成功返回0。
- **Errors**：`EACCES`（访客限制）、`EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `EISDIR` `EEXIST` `EROFS` `ENOSPC` `ENOMEM` `EIO`。
- **Safety**：先复制两个路径，在挂载锁内校验并修改名称。
- **Stability**：stable。

### 31. `SYS_RENAME` — rename

- **What**：原子移动或替换普通文件。若两路径已指向同一对象则成功且保留两名称。旧目标的打开句柄继续有效。
- **Args**：`old`、`new` 及各自的字节长度。同一可写挂载内的绝对或相对路径，支持 `/tmp`、可写 `/src` 和持久化根卷。
- **Returns**：成功返回0。
- **Errors**：`EACCES`（访客限制）、`EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `EISDIR` `EROFS` `ENOMEM` `EIO`。
- **Safety**：先复制两个路径，在挂载锁内校验并修改名称。
- **Stability**：stable。

### 32. `SYS_FLOCK` — flock

- **What**：尝试获取或释放非阻塞建议锁。冲突时保留原有锁，最后一个共享描述符关闭时释放。
- **Args**：`fd` 指向 `/tmp`、`/src` 或持久化根卷的普通文件，`mode` 取 `LOCK_SH`、`LOCK_EX` 或 `LOCK_UN`。
- **Returns**：成功返回0。
- **Errors**：`EINVAL` `EBADF` `EAGAIN` `EIO`。
- **Safety**：仅标量。锁由打开文件描述共享，普通读写不强制检查。
- **Stability**：stable。

### 33. `SYS_MMAP_FILE` — mmap_file

- **What**：普通文件创建私有快照，不改变偏移量，修改不写回。共享内存 FD 映射同一组页，长度和偏移均须按页对齐。关闭描述符不影响映射，使用 `munmap` 释放。
- **Args**：`fd` 必须可读，`offset` 按页对齐。`len` 为 1 到 `MAX_USER_IMAGE` 字节，范围不能超出文件。`prot` 为 `PROT_READ` 或 `PROT_READ | PROT_WRITE`。
- **Returns**：成功返回映射地址。
- **Errors**：`EINVAL` `EBADF` `ENOMEM` `EIO`。
- **Safety**：内核选择空闲地址，按页向上取整并清零尾部，禁止执行。
- **Stability**：stable。

### 34. `SYS_CHDIR` — chdir

- **What**：更新当前进程的工作目录。初始为 `/`，fork 复制，exec 与 execve 保留。所有路径调用均支持相对路径，按规范化后的目录字符串解析。
- **Args**：`path` 和 `path_len` 指定 UTF-8 路径。
- **Returns**：成功返回 0。
- **Errors**：`EACCES`（访问受限）、`EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOMEM` `EIO`。
- **Safety**：确认目标为目录后才提交修改。
- **Stability**：stable。

### 35. `SYS_GETCWD` — getcwd

- **What**：读取当前工作目录。
- **Args**：`buf` 指向 `len` 字节可写缓冲区。
- **Returns**：绝对路径的 UTF-8 字节数，不写结尾 NUL。
- **Errors**：`E2BIG`（容量不足）、`EFAULT`（用户地址无效）。
- **Safety**：先检查容量再写入。
- **Stability**：stable。

### 36. `SYS_EXECVE` — execve

- **What**：与 `SYS_EXEC` 一样替换进程映像，额外传递环境。旧调用仍提供空环境。
- **Args**：前四项与 `SYS_EXEC` 相同，`envp` 指向 `envc` 个 NUL 结尾字符串指针。两个向量分别最多 15 项、4096 字节（含 NUL）。用户态约定 `NAME=value`。
- **Returns**：成功不返回。
- **Errors**：`EACCES`（访问受限）、`EBUSY`（仍有未回收的工作线程） `EFAULT` `EINVAL` `E2BIG` `ENAMETOOLONG` `ENOENT` `EISDIR` `ENOEXEC` `ENOMEM` `EIO`。
- **Safety**：依次复制参数和环境，构造新栈成功后才替换旧映像。
- **Stability**：stable。

### 37. `SYS_SETSID` — setsid

- **What**：绑定当前终端，调用者成为会话首领和前台组长。PID 1、已有会话或终端已绑定时拒绝。
- **Args**：无。
- **Returns**：会话 ID。
- **Errors**：`EPERM`。
- **Stability**：stable。

### 38. `SYS_GETPGID` — getpgid

- **What**：返回当前组，未绑定时为 0。
- **Args**：无。
- **Returns**：进程组 ID。
- **Errors**：无。
- **Stability**：stable。

### 39. `SYS_FORKPG` — forkpg

- **What**：仅会话首领可创建暂停的子进程。0 创建以子 PID 命名的组，正数加入本会话已存在的作业组。其余继承规则同 fork。
- **Args**：`pgid: I64`。
- **Returns**：父进程为子 pid，子进程为 0。
- **Errors**：`EBUSY`（仍有未回收的工作线程） `EINVAL` `EPERM` `ESRCH` `ENOMEM`。
- **Stability**：stable。

### 40. `SYS_TCSETPGRP` — tcsetpgrp

- **What**：仅会话首领可指定同会话存活组为前台，切换本身不恢复执行。
- **Args**：`pgid: I64`。
- **Returns**：0。
- **Errors**：`EINVAL` `EPERM` `ESRCH`。
- **Stability**：stable。

### 41. `SYS_SIGNAL` — signal

- **What**：会话首领向本会话作业发送信号。正数指定 PID，负数指定组。INT(2)、KILL(9)、TERM(15) 终止，STOP(19)、TSTP(20) 暂停，CONT(18) 继续。
- **Args**：`target: I64, sig: I32`。
- **Returns**：0。
- **Errors**：`EINVAL` `EPERM` `ESRCH`。
- **Stability**：stable。

### 42. `SYS_TRY_WAIT` — try_wait

- **What**：仅接受正数子 PID。运行中返回 0 且不写状态。暂停返回子 PID 和 0x300，可重复查询。退出时同 wait，写入失败保留僵尸。
- **Args**：`pid: I64, status: Ptr`。
- **Returns**：子 pid 或 0。
- **Errors**：`EINVAL` `ECHILD` `EFAULT`。
- **Safety**：状态指针可为空，否则须可写 4 字节。
- **Stability**：stable。

**信号递送**　相同信号合并，不嵌套回调。fork 继承设置和屏蔽字，待处理集合从空开始。exec 成功重置回调，保留屏蔽字和待处理信号。KILL、STOP、CONT 始终执行默认动作。CONT 清除待处理的终端暂停请求。内核以 SysV 调用约定进入 `entry(sig, handler)`，在原栈红区以下建立入口，返回地址为 0。入口必须调用 `sigreturn`，不得直接返回。寄存器、浮点状态由内核保存。回调宜只更新原子标志。

### 43. `SYS_SIGACTION` — sigaction

- **What**：设置 INT、TERM、TSTP 的用户回调和入口。两个地址都为 0 时恢复默认动作，否则都必须可执行。
- **Args**：`sig: I32, handler: Ptr, entry: Ptr`。
- **Returns**：0。
- **Errors**：`EINVAL` `EFAULT` `ENOMEM`。
- **Stability**：stable。

### 44. `SYS_SIGMASK` — sigmask

- **What**：替换当前屏蔽字。仅允许 INT、TERM、TSTP 的位，信号 n 对应 1 << n。解除屏蔽后在返回用户态前递送。
- **Args**：`mask: U64`。
- **Returns**：旧掩码。
- **Errors**：`EINVAL`。
- **Stability**：stable。

### 45. `SYS_SIGRETURN` — sigreturn

- **What**：仅在处理函数内可用。恢复内核保存的完整上下文和先前的屏蔽字。
- **Args**：无。
- **Returns**：成功不返回。
- **Errors**：`EINVAL`。
- **Stability**：stable。

### 46. `SYS_GETTID` — gettid

- **What**：进程内主线程为 1，新线程 ID 单调分配。
- **Args**：无。
- **Returns**：当前线程 ID。
- **Errors**：无。
- **Stability**：stable。

### 47. `SYS_THREAD_CREATE` — thread_create

- **What**：同进程最多 16 个线程，含未回收线程。入口可执行，栈顶 16 字节对齐，预留返回地址，TLS 指向可写用户内存。入口按 SysV 接收 arg 和 data，须显式退出。
- **Args**：`entry: Ptr, stack_top: Ptr, tls: Ptr, arg: U64, data: U64`。
- **Returns**：新线程 ID。
- **Errors**：`EINVAL` `EFAULT` `ENOMEM` `EAGAIN`。
- **Stability**：stable。

### 48. `SYS_THREAD_EXIT` — thread_exit

- **What**：结束当前工作线程并保留结果。主线程不能调用。exit 或未处理故障终止整个进程。
- **Args**：`code: U32`。
- **Returns**：成功不返回。
- **Errors**：`EINVAL`。
- **Stability**：stable。

### 49. `SYS_THREAD_JOIN` — thread_join

- **What**：等待并回收一次。不能等待自身或主线程。重复等待、循环等待被拒绝。
- **Args**：`tid: U64`。
- **Returns**：线程退出值。
- **Errors**：`EINVAL` `ESRCH` `EBUSY`。
- **Stability**：stable。

### 50. `SYS_SET_TLS` — set_tls

- **What**：设置当前线程的 FS 基址。0 表示清除，其他值必须指向至少 8 字节可写用户内存。
- **Args**：`base: Ptr`。
- **Returns**：0。
- **Errors**：`EFAULT` `ENOMEM`。
- **Stability**：stable。

### 51. `SYS_FUTEX_WAIT` — futex_wait

- **What**：原子比较并登记等待，仅限同进程内 4 字节对齐的可读 u32 地址。值不符返回 `EAGAIN`。相对毫秒数为 -1 时无限等待，0 时立即超时，小于 -1 无效。取消或被信号打断返回 `EINTR`。等待期间须保持映射，醒后重查条件。
- **Args**：`addr: Ptr, expected: U32, timeout_ms: I64`。
- **Returns**：0。
- **Errors**：`EINVAL` `EFAULT` `ENOMEM` `EAGAIN` `ETIMEDOUT` `EINTR`。
- **Stability**：stable。

### 52. `SYS_FUTEX_WAKE` — futex_wake

- **What**：按同一进程内的虚拟地址唤醒至多 count 个等待者。地址要求同 wait。零个等待者时不保存通知，不保证唤醒顺序。
- **Args**：`addr: Ptr, count: U32`。
- **Returns**：实际唤醒数。
- **Errors**：`EINVAL` `EFAULT` `ENOMEM`。
- **Stability**：stable。

### 53. `SYS_FUTEX_CANCEL` — futex_cancel

- **What**：仅中断指定线程当前的 futex 等待。无此线程返回 `ESRCH`，未等待或已超时返回 `EAGAIN`。不终止线程。
- **Args**：`tid: U64`。
- **Returns**：0。
- **Errors**：`ESRCH` `EAGAIN`。
- **Stability**：stable。

### 54. `SYS_GETRANDOM` — getrandom

- **What**：一次读取至多 `MAX_RANDOM_BYTES` 字节，超长返回 `EINVAL`，长度为零时直接返回 0。x86_64 使用 RDRAND，不支持返回 `ENOSYS`，重试耗尽返回 `EAGAIN`，两者均不写缓冲区。
- **Args**：`buf: Ptr, len: U64`。
- **Returns**：写入字节数。
- **Errors**：`EINVAL` `EFAULT` `ENOSYS` `EAGAIN`。
- **Stability**：stable。

### 55. `SYS_GETRLIMIT` — getrlimit

- **What**：查询进程的 `RLIMIT_NOFILE` 或 `RLIMIT_THREADS`。初始值分别为 `MAX_FDS` 和 `MAX_THREADS`。
- **Args**：`resource: U32`。
- **Returns**：当前软限制。
- **Errors**：`EINVAL`。
- **Stability**：stable。

### 56. `SYS_SETRLIMIT` — setrlimit

- **What**：软限制可在 1 至对应硬上限之间调整。`fork` 复制，`exec` 保留。降低限制不关闭已有描述符或终止线程。新分配的 FD 必须小于限制，超限 `open`、`pipe` 返回 `EMFILE`，`dup2` 新目标越界返回 `EBADF`。线程数含主线程及未回收线程，达到限制后创建返回 `EAGAIN`。
- **Args**：`resource: U32, limit: U64`。
- **Returns**：0。
- **Errors**：`EINVAL`。
- **Stability**：stable。

### 57. `SYS_CHANNEL` — channel

- **What**：创建两个 `O_RDWR` 消息端点，`fstat` 返回 `FT_PIPE`。每方向独立 FIFO，最多 `CHANNEL_DEPTH` 条，每条最多 `CHANNEL_MESSAGE_MAX` 字节。每次非空 `write` 完整发送一条，`read` 最多取一条。句柄与数据共用队列，`POLLIN` 表示有记录。`read` 遇到句柄时返回 `EINVAL` 并保留该记录。长度为 0 时无操作。缓冲区过小返回 `E2BIG`，用户复制失败返回 `EFAULT`，均不改变队列。
- **Args**：`fds` 指向两个 `i32`，`flags` 仅支持 `O_NONBLOCK` 和 `O_CLOEXEC`。
- **Returns**：0。空读或满写会等待，非阻塞时返回 `EAGAIN`。`poll` 按消息和空位报告 `POLLIN`、`POLLOUT`。对端最后一个引用关闭时报告 `POLLHUP`，可同时有 `POLLIN`。读完积压消息后返回 EOF，写入返回 `EPIPE`。
- **Errors**：`EFAULT` `EINVAL` `EMFILE` `ENOMEM`。
- **Stability**：stable。

### 58. `SYS_SEND_FD` — send_fd

- **What**：向通道排入一个打开文件描述的引用，发送方保留原 FD。仅接受普通文件和共享内存，其他类型返回 `EPERM`。共享访问模式、状态标志和偏移量。记录与字节消息共用 FIFO，满时等待，非阻塞返回 `EAGAIN`。对端已关闭返回 `EPIPE`。
- **Args**：`channel: I32, fd: I32`。
- **Returns**：0。
- **Errors**：`EBADF` `EINVAL` `EPERM` `EAGAIN` `EPIPE` `EINTR`。
- **Stability**：stable。

### 59. `SYS_RECV_FD` — recv_fd

- **What**：取出队首句柄，接收端设置 `O_CLOEXEC`。队首为字节消息返回 `EINVAL`，描述符表满返回 `EMFILE`，均保留队列。空队列等待，非阻塞时返回 `EAGAIN`，对端关闭且无记录时返回 `EPIPE`。
- **Args**：`channel: I32`。
- **Returns**：新 FD。
- **Errors**：`EBADF` `EINVAL` `EMFILE` `EAGAIN` `EPIPE` `EINTR`。
- **Stability**：stable。

### 60. `SYS_SHM_CREATE` — shm_create

- **What**：创建零初始化的共享对象，长度必须为正、按页对齐且不超过 `SHM_MAX_BYTES`。初始为 `O_RDWR | O_CLOEXEC`，`fstat` 返回 `FT_FILE` 和对象大小。使用 `mmap_file` 访问，不支持直接读写或定位。关闭最后一个句柄后已有映射继续有效。
- **Args**：`len: U64`。
- **Returns**：共享内存 FD。
- **Errors**：`EINVAL` `ENOMEM` `EMFILE`。
- **Stability**：stable。

### 61. `SYS_GETUID` — getuid

- **What**：查询本进程身份。`fork` 复制凭据，`exec` 保留凭据，线程共享凭据。
- **Args**：无。
- **Returns**：`UID_ROOT` 或 `UID_GUEST`。
- **Errors**：无。
- **Stability**：stable。

### 62. `SYS_GETGID` — getgid

- **What**：查询本进程主组。当前每个内置账户使用同号主组。
- **Args**：无。
- **Returns**：主组 ID。
- **Errors**：无。
- **Stability**：stable。

### 63. `SYS_SETUID` — setuid

- **What**：单线程进程可保持原身份，或由 root 不可逆地切换为 guest。切换时关闭可写普通文件、内核日志、原始输入及帧缓冲的所有 FD 别名，释放输入和显示独占权。保留普通只读文件、控制台、管道、通道及共享内存。
- **Args**：`uid` 取低 32 位。
- **Returns**：0。
- **Errors**：`EINVAL`（未知身份）、`EPERM`（提权或 PID 1 降权）、`EBUSY`（仍有未回收的工作线程）。
- **Stability**：stable。

guest 可打开控制台和空设备，禁止打开内核日志、原始输入和帧缓冲。普通文件访问按下述权限规则检查。`kill` 和 `signal` 在原有会话、作业控制规则上增加身份检查，访客不能向 root 进程发信号。通过 `recv_fd` 显式接收的文件仍按原访问模式操作。

### 64. `SYS_CHMOD` — chmod

- **What**：root 或属主可修改 `/tmp` 下已有文件和目录的权限。硬链接共享修改，已打开 FD 保留授权。
- **Args**：`path`、`path_len` 和低 32 位 `mode`，仅允许八进制 000 至 777。
- **Returns**：0。
- **Errors**：`EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOMEM` `EACCES` `EROFS` `EIO`。
- **Stability**：stable。

### 65. `SYS_CHOWN` — chown

- **What**：仅 root 可修改 `/tmp` 下已有文件和目录的属主及组。其他挂载和 `/tmp` 根目录使用固定元数据，返回 `EROFS`。
- **Args**：`path`、`path_len`、`uid`、`gid`。两个 ID 独立取低 32 位，当前支持 0 和 1000。
- **Returns**：0。
- **Errors**：`EINVAL` `EFAULT` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOMEM` `EACCES` `EROFS` `EIO`。
- **Stability**：stable。

## 文件访问规则

- `/tmp` 新文件默认 0644，目录 0755，归创建者及其主组所有。先选属主、组、其他三类中首个匹配的权限位。遍历需要目录 x，列举需要 rx，创建、删除及改名需要相应父目录 wx。访客只能硬链接自己拥有的文件。
- 打开时按读写方向检查，截断需要写权限。执行需要 x，root 可绕过普通权限检查，但执行时仍需至少一个执行位。`exec` 仍校验 ELF 格式。
- 其他挂载按 root 所有处理。目录、`/init`、`/live/init` 和以 `.elf` 结尾的普通文件（忽略 ASCII 大小写）默认 0755，其他普通文件 0644。只读挂载清除写位，访客不能写这些挂载。
