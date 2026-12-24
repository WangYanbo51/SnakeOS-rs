# 系统调用契约（`snake-user-abi::syscall`）

> 权威定义在 `src/user-abi/src/syscall.rs`；本文件是逐条可审计视图，表格中的编号、名称、稳定性与错误码由 `scripts/check_abi_docs.py` 与 crate 常量/`syscall_name`/`syscall_stability`/`errno::ALL` 逐项核对。
> 调用约定（寄存器、`SYSCALL`/`SYSRET` 语义、返回值编码）见 [`arch/x86_64.md`](arch/x86_64.md)，错误码数值见 [`structs.md`](structs.md)。

## 总览

- **编号空间**：全局统一（仅 x86-64，无 compat 入口、无 per-arch 差异）；编号 `1..=SYSCALL_MAX` 连续、无空洞；`0` 与 `> SYSCALL_MAX` 未定义，调用返回 `-ENOSYS` 并计入 `syscall.unknown` 报告键；已定义但尚未实现的号同样返回 `-ENOSYS`。
- **稳定性**：全部 25 个调用当前为 `testing`（`snake_user_abi::syscall::syscall_stability(nr)`；提升规则见 [`README.md`](README.md)）。
- **返回值**：`rax >= 0` 成功，`rax < 0` 为 `-(errno)`（`snake_user_abi::errno::neg`）；不使用全局 `errno` 变量。允许短读/短写，返回实际传输字节数。
- **错误码列**：只列契约明确写出的 `-errno`；“—”表示该调用不定义错误（总是成功或永不返回）。所有列出的名字都属于 `snake_user_abi::errno::ALL`。

## 总表

| 编号 | 名称 | 稳定性 | 签名 | 返回 | 错误码 |
| ---: | --- | --- | --- | --- | --- |
| 1 | `SYS_YIELD` | testing | `yield()` | 0 | — |
| 2 | `SYS_EXIT` | testing | `exit(code)` | 不返回 | — |
| 3 | `SYS_GETPID` | testing | `getpid()` | 当前 pid（> 0） | — |
| 4 | `SYS_SLEEP_MS` | testing | `sleep_ms(ms)` | 0 | `EINVAL` |
| 5 | `SYS_WRITE` | testing | `write(fd, buf, len)` | 实际写入字节数 | `EBADF` `EFAULT` `EPIPE` `EROFS` `EFBIG` `ENOSPC` |
| 6 | `SYS_READ` | testing | `read(fd, buf, len)` | 实际读取字节数（EOF 为 0） | `EBADF` `EFAULT` |
| 7 | `SYS_OPEN` | testing | `open(path, path_len, flags)` | 新 fd | `EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `EISDIR` `ENOTDIR` `EROFS` `EMFILE` |
| 8 | `SYS_CLOSE` | testing | `close(fd)` | 0 | `EBADF` |
| 9 | `SYS_STAT` | testing | `stat(path, path_len, *mut Stat)` | 0 | `EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `ENOTDIR` |
| 10 | `SYS_BRK` | testing | `brk(addr)` | 新的 program break | `EINVAL` `ENOMEM` |
| 11 | `SYS_MMAP` | testing | `mmap(addr, len, prot, flags)` | 映射基址 | `EINVAL` `ENOMEM` |
| 12 | `SYS_MUNMAP` | testing | `munmap(addr, len)` | 0 | `EINVAL` |
| 13 | `SYS_FORK` | testing | `fork()` | 父进程为子 pid，子进程为 0 | `ENOMEM` |
| 14 | `SYS_EXEC` | testing | `exec(path, path_len, argv, argc)` | 成功不返回 | `EFAULT` `EINVAL` `E2BIG` `ENOENT` `ENOEXEC` `ENOMEM` |
| 15 | `SYS_WAIT` | testing | `wait(pid, *mut i32)` | 被回收子进程 pid | `ECHILD` `EINVAL` `EFAULT` |
| 16 | `SYS_KILL` | testing | `kill(pid)` | 0 | `EINVAL` `EPERM` `ESRCH` |
| 17 | `SYS_PIPE` | testing | `pipe(*mut [i32; 2])` | 0 | `EFAULT` `EMFILE` |
| 18 | `SYS_IOCTL` | testing | `ioctl(fd, request, arg)` | 0 | `EBADF` `EFAULT` `ENOTTY` |
| 19 | `SYS_TIME_MS` | testing | `time_ms(clock_id)` | 毫秒数 | `EINVAL` `ENOSYS` |
| 20 | `SYS_DUP2` | testing | `dup2(oldfd, newfd)` | `newfd` | `EBADF` |
| 21 | `SYS_LSEEK` | testing | `lseek(fd, offset, whence)` | 新文件偏移 | `EBADF` `EINVAL` `ESPIPE` |
| 22 | `SYS_FSYNC` | testing | `fsync(fd)` | 0 | `EBADF` |
| 23 | `SYS_UNLINK` | testing | `unlink(path, path_len)` | 0 | `EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `ENOTEMPTY` `EROFS` |
| 24 | `SYS_MKDIR` | testing | `mkdir(path, path_len)` | 0 | `EFAULT` `EINVAL` `ENAMETOOLONG` `EEXIST` `ENOENT` `ENOTDIR` `EROFS` |
| 25 | `SYS_FSTAT` | testing | `fstat(fd, *mut Stat)` | 0 | `EBADF` `EFAULT` |

## 指针参数安全前提表

所有用户指针都是 untrusted：内核经 `copy_from_user`/`copy_to_user` 逐页校验（区间在 `[USER_BASE, USER_LIMIT)`、页表存在且 `PTE_USER`），配合 SMEP/SMAP；校验失败返回 `-EFAULT`，不 panic、不泄漏内核数据。用户态**不需要**保证指针有效，但需保证自己不想让内核读写的区域不被覆盖。

| 调用 | 指针参数 | 方向 | 校验与前提 | 失败 |
| --- | --- | --- | --- | --- |
| `SYS_WRITE` | `buf`（`len` 字节） | 用户 → 内核 | 逐页拷贝；跨入非法页时返回已传输字节数，首字节前即非法才返回错误；`len == 0` 返回 0 | `EFAULT` |
| `SYS_READ` | `buf`（`len` 字节） | 内核 → 用户 | 逐页拷贝；`/dev/input` 只返回整条 `InputEvent`（`len` 向下取整到 24 的倍数）；`len == 0` 返回 0 | `EFAULT` |
| `SYS_OPEN` / `SYS_STAT` / `SYS_UNLINK` / `SYS_MKDIR` | `path`（`path_len` 字节） | 用户 → 内核 | 长度定界（不要求 NUL、`path_len` 不含结尾 NUL），`0 < path_len <= MAX_PATH`，绝对路径；内核先拷入内核缓冲再按 `snake-logic::path` 规范化 | `EFAULT` `EINVAL` `ENAMETOOLONG` |
| `SYS_STAT` / `SYS_FSTAT` | `*mut Stat` | 内核 → 用户 | 整体写出 `Stat`（24 B）；不读取调用方旧内容 | `EFAULT` |
| `SYS_EXEC` | `path`、`argv`（`argc` 个用户指针 → NUL 结尾字符串） | 用户 → 内核 | 嵌套指针逐级校验：先读指针数组，再逐个字符串；`argv == 0` 仅允许 `argc == 0`；`argc < MAX_ARGS`（含内核写入的结尾 NULL 槽）、字符串总字节（含 NUL）`<= MAX_ARG_BYTES` | `EFAULT` `E2BIG` |
| `SYS_WAIT` | `*mut i32`（`status`） | 内核 → 用户 | 可为 NULL；非 NULL 时写入 `i32` 退出状态 | `EFAULT` |
| `SYS_PIPE` | `*mut [i32; 2]` | 内核 → 用户 | 写入 `[read_end, write_end]` | `EFAULT` |
| `SYS_IOCTL` | `arg`（按 `request` 解释） | 双向（按请求） | `IOCTL_TTY_GETSIZE` 时指向 `TtySize`（4 B）；未知请求或非 TTY fd 返回 `ENOTTY` | `EFAULT` `ENOTTY` |

## 逐条契约

### 1. `SYS_YIELD` — yield

- **What**：主动让出当前进程的 CPU 时间片（调度提示）。
- **Args**：无。
- **Returns**：0。定时器同样会抢占 ring 3，因此该调用只是 hint，不保证切换。
- **Errors**：无。
- **Stability**：testing。
- **Users**：`src/user/libc`（忙等/协作让出，7d 起）。

### 2. `SYS_EXIT` — exit

- **What**：终止当前进程，释放 FD、地址空间与内核栈。
- **Args**：`code`（低 8 位生效）。
- **Returns**：永不返回。`wait` 得到的状态为 `status::exited(code & 0xFF)`。
- **Errors**：无。
- **Stability**：testing。
- **Users**：`src/user/libc`（`_start` 返回路径）、`init`、`sh`（7d/7f）。

### 3. `SYS_GETPID` — getpid

- **What**：返回当前进程 pid。
- **Args**：无。
- **Returns**：正整数 pid（单调递增、不复用）。
- **Errors**：无。
- **Stability**：testing。
- **Users**：`sh`、`snake`（7e/7f）。

### 4. `SYS_SLEEP_MS` — sleep_ms

- **What**：让当前进程睡眠 `ms` 毫秒（tick 精度，`TICK_HZ`）。
- **Args**：`ms`，`0 <= ms <= 600_000`。
- **Returns**：0。
- **Errors**：`EINVAL`（负值或超过上限）。
- **Stability**：testing。
- **Users**：`snake`（帧节拍）、`sh`（7e/7f）。

### 5. `SYS_WRITE` — write

- **What**：向 FD 写字节；允许短写，返回实际写入数。
- **Args**：`fd`（`i32` 符号扩展）、`buf`、`len`。
- **Returns**：`0..=len` 实际写入字节数；`len == 0` 返回 0；管道满时阻塞到至少 1 字节可写即返回写入数（允许短写）；写端关闭/无读端的管道返回 `EPIPE`；只读 FAT32 挂载返回 `EROFS`；ramfs 单文件超限 `EFBIG`、总容量或文件数超限 `ENOSPC`。
- **Errors**：`EBADF`（fd 无效或不可写）、`EFAULT`（缓冲区非法且首字节前即失败）、`EPIPE`、`EROFS`、`EFBIG`、`ENOSPC`。
- **Safety**：`buf` 为用户缓冲区（见上表），内核逐页 `copy_from_user`。
- **Stability**：testing。
- **Users**：`libc` 封装、`init`/`sh`（控制台）、`snake`（7d–7e）。

### 6. `SYS_READ` — read

- **What**：从 FD 读字节；允许短读，返回实际读取数。
- **Args**：`fd`、`buf`、`len`。
- **Returns**：`0..=len`；`len == 0` 返回 0；`/dev/console` 无输入时阻塞到至少 1 字节可用后返回可用字节（原始字节、无行规程/无回显、短读）；`/dev/input` 无事件时阻塞并只返回整条 `InputEvent`；管道空且有写端时阻塞，写端全关后 EOF；普通文件到末尾返回 0；`/dev/null` 返回 0。
- **Errors**：`EBADF`（fd 无效或不可读）、`EFAULT`。
- **Safety**：`buf` 为用户缓冲区（见上表），内核逐页 `copy_to_user`。
- **Stability**：testing。
- **Users**：`libc` 封装、`sh`（控制台读）、`snake`（`/dev/input`，7e）。

### 7. `SYS_OPEN` — open

- **What**：按路径打开文件并返回 FD；打开目录返回 `EISDIR`（阶段 7 无目录枚举调用）。
- **Args**：`path`、`path_len`、`flags`（`O_RDONLY`/`O_WRONLY`/`O_RDWR`，可带 `O_CREATE`/`O_TRUNC`/`O_APPEND`/`O_CLOEXEC`）。
- **Returns**：新 fd（`0..MAX_FDS`），带 `O_CLOEXEC` 时该标志记在描述符上，`SYS_EXEC` 成功时关闭。
- **Errors**：`EFAULT`（路径或内核缓冲拷贝失败）、`EINVAL`（空/相对路径、嵌入 NUL、组件超 255 字节、非法 flags）、`ENAMETOOLONG`（总长超 `MAX_PATH`）、`ENOENT`、`EISDIR`、`ENOTDIR`、`EROFS`（只读挂载上创建/截断/写打开）、`EMFILE`（FD 表满）。
- **Safety**：`path` 为长度定界用户缓冲区（见上表）。
- **Stability**：testing。
- **Users**：`sh`（`/BIN/*.ELF`、文件重定向）、`snake`（`/SNAKE.HI` 迁移后路径，7e/7f）。

### 8. `SYS_CLOSE` — close

- **What**：关闭 FD；最后一个引用释放后打开文件描述符被回收（`unlink` 的延迟释放也在此发生）。
- **Args**：`fd`。
- **Returns**：0。
- **Errors**：`EBADF`。
- **Stability**：testing。
- **Users**：`libc`、`sh`、`snake`（7d–7f）。

### 9. `SYS_STAT` — stat

- **What**：按路径查询文件元数据。
- **Args**：`path`、`path_len`、`*mut Stat`。
- **Returns**：0，并向 `Stat` 写入 `size`/`mtime`/`kind`/`mode`（`mode` 由 `kind` 固定，见 `structs.md`）。
- **Errors**：`EFAULT`、`EINVAL`、`ENAMETOOLONG`、`ENOENT`、`ENOTDIR`。
- **Safety**：`path` 用户读、`Stat` 内核写（见上表）。
- **Stability**：testing。
- **Users**：`sh`、`snake`（7f）。

### 10. `SYS_BRK` — brk

- **What**：查询/设置 program break（映像末尾向上取整到页的初始值）。
- **Args**：`addr`；`addr == 0` 仅查询。
- **Returns**：新的（或当前的）break；收缩立即释放页，增长映射清零页。
- **Errors**：`EINVAL`（非零 `addr` 不在 `[initial_brk, USER_BRK_LIMIT]`）、`ENOMEM`（分配失败，break 保持原值）。
- **Stability**：testing。
- **Users**：`src/user/libc` 的堆分配器（7d 起）。

### 11. `SYS_MMAP` — mmap

- **What**：建立匿名映射。
- **Args**：`addr`、`len`、`prot`（`PROT_READ|PROT_WRITE|PROT_EXEC` 子集，`PROT_WRITE|PROT_EXEC` 同时出现返回 `EINVAL`，W^X）、`flags`（必须含 `MAP_ANONYMOUS`，且 `MAP_PRIVATE`/`MAP_SHARED` 恰带其一；可选 `MAP_FIXED`）。
- **Returns**：映射基址（无 `MAP_FIXED` 时从 `[USER_MMAP_BASE, USER_MMAP_TOP)` 选空闲区间）；新页清零；`MAP_PRIVATE` 在 `fork` 后 COW，`MAP_SHARED` 匿名页父子共享同一物理页且一侧 `munmap` 不影响另一侧。
- **Errors**：`EINVAL`（`len == 0`、flags/prot 组合非法、`MAP_FIXED` 未对齐或越界）、`ENOMEM`（区间不足或物理页不足）。
- **Stability**：testing。
- **Users**：`libc` 分配器、`sh`（7d/7f）。

### 12. `SYS_MUNMAP` — munmap

- **What**：解除匿名映射。
- **Args**：`addr`（页对齐且在 mmap 窗口内）、`len`（向上取整到页）。
- **Returns**：0；未映射的页是空操作成功。
- **Errors**：`EINVAL`（`addr` 未对齐或不在窗口内）。
- **Stability**：testing。
- **Users**：`libc` 分配器（7d 起）。

### 13. `SYS_FORK` — fork

- **What**：复制当前进程（地址空间 COW，FD 表复制；`O_CLOEXEC` 只在 `exec` 生效）。
- **Args**：无。
- **Returns**：父进程得到子 pid，子进程得到 0。
- **Errors**：`ENOMEM`（进程槽、页表或内核栈不足；原进程保持可运行）。
- **Stability**：testing。
- **Users**：`sh`（执行外部命令，7f）。

### 14. `SYS_EXEC` — exec

- **What**：用磁盘上的 ELF 映像替换当前进程映像（仅静态非 PIE `ET_EXEC`，路径约定 `/BIN/*.ELF`）。
- **Args**：`path`、`path_len`、`argv`（用户指针数组，`argc == 0` 时可为 0）、`argc`（`< MAX_ARGS`）。
- **Returns**：成功不返回；失败时旧映像保持完整。内核写入结尾 NULL 并构造初始栈（`argc/argv/NULL/envp NULL/auxv`，见 `arch/x86_64.md`）；成功时关闭带 `O_CLOEXEC` 的 FD。
- **Errors**：`EFAULT`（嵌套指针非法）、`EINVAL`（路径/参数非法）、`E2BIG`（`argc >= MAX_ARGS` 或 argv 字符串总字节含 NUL 超过 `MAX_ARG_BYTES`）、`ENOENT`、`ENOEXEC`（非 `ET_EXEC`、非 x86-64、段越界/W^X/重叠/触及栈 guard 等）、`ENOMEM`。
- **Safety**：`path` 与 `argv` 为 untrusted 嵌套指针，逐级 `copy_from_user` 校验（见上表）。
- **Stability**：testing。
- **Users**：`sh`（`/BIN/*.ELF`）、`init`（7d/7f）。

### 15. `SYS_WAIT` — wait

- **What**：阻塞等待并回收一个子进程。
- **Args**：`pid`（按 `i64` 解释：`-1` 任一子进程，正数必须是直接子进程，`0` 或 `< -1` 返回 `EINVAL`）、`*mut i32`（`status`，可为 NULL）。
- **Returns**：被回收子进程的 pid；状态按 `snake_user_abi::status` 编码（`exited`/`killed`/`faulted`，见 `structs.md`）；孤儿重挂到 PID 1。
- **Errors**：`ECHILD`（无子进程或正数 pid 不是直接子进程）、`EINVAL`（`pid == 0` 或 `< -1`）、`EFAULT`（`status` 指针非法）。
- **Safety**：`status` 可为 NULL，非 NULL 时内核写 `i32`（见上表）。
- **Stability**：testing。
- **Users**：`init`（回收孤儿）、`sh`（前台命令回收，7d/7f）。

### 16. `SYS_KILL` — kill

- **What**：终止另一个进程（阶段 7 无信号机制，单参）。
- **Args**：`pid`（必须为正）。
- **Returns**：0；目标以 `status::killed()` 状态退出；僵尸为空操作成功；`kill(getpid())` 允许并终止调用者。
- **Errors**：`EINVAL`（`pid <= 0`）、`EPERM`（`pid == 1`，init 不可杀）、`ESRCH`（不存在或已回收）。
- **Stability**：testing。
- **Users**：`sh`（前台进程终止，7f）。

### 17. `SYS_PIPE` — pipe

- **What**：创建匿名管道（容量 `PIPE_CAPACITY` 字节，内核环形缓冲，不落 ramfs）。
- **Args**：`*mut [i32; 2]`。
- **Returns**：0，并写入 `[read_end, write_end]`；读在空且有写端时阻塞、返回可用字节（短读）；写在满时阻塞、至少 1 字节可写即写入并返回（允许短写）；写端全关后读端 EOF，读端全关后写返回 `EPIPE`。
- **Errors**：`EFAULT`（指针非法）、`EMFILE`（FD 表满）。
- **Safety**：输出数组由内核写出（见上表）。
- **Stability**：testing。
- **Users**：`sh`（管道，7f）。

### 18. `SYS_IOCTL` — ioctl

- **What**：设备控制；阶段 7 仅定义 `IOCTL_TTY_GETSIZE`（`arg` 指向 `TtySize`）。
- **Args**：`fd`、`request`、`arg`。
- **Returns**：0（`IOCTL_TTY_GETSIZE` 写入控制台行列数）。
- **Errors**：`EBADF`、`EFAULT`（`arg` 非法）、`ENOTTY`（未知请求或非 TTY 描述符）。
- **Safety**：`arg` 按 `request` 解释，内核按请求校验并写入 `TtySize`（见上表）。
- **Stability**：testing。
- **Users**：`snake`（控制台尺寸，7e）。

### 19. `SYS_TIME_MS` — time_ms

- **What**：查询时钟。
- **Args**：`clock_id`：`CLOCK_MONOTONIC`（开机以来毫秒）或 `CLOCK_REALTIME`（Unix 纪元以来毫秒）。
- **Returns**：`i64` 毫秒数。
- **Errors**：`EINVAL`（未知 clock id）、`ENOSYS`（`CLOCK_REALTIME` 且 RTC 不可用——不返回 0 或纪元时间以免与真实时间混淆）。
- **Stability**：testing。
- **Users**：`snake`（帧计时）、`sh`（7e/7f）。

### 20. `SYS_DUP2` — dup2

- **What**：把 `oldfd` 复制到指定号 `newfd`。
- **Args**：`oldfd`、`newfd`（`0..MAX_FDS`）。
- **Returns**：`newfd`；若 `newfd` 已打开则先关闭；`newfd == oldfd` 为空操作成功；新描述符清 `O_CLOEXEC`（标志属描述符，不属打开文件）；与 `oldfd` 共享打开文件与偏移。
- **Errors**：`EBADF`（`oldfd` 未打开或 `newfd` 越界）。
- **Stability**：testing。
- **Users**：`sh`（管道重定向到 0/1/2，7f）。

### 21. `SYS_LSEEK` — lseek

- **What**：重定位文件偏移。
- **Args**：`fd`、`offset: i64`、`whence`（`SEEK_SET`/`SEEK_CUR`/`SEEK_END`）。
- **Returns**：新偏移（非负）；允许 seek 过文件末尾（随后读返回 0）。
- **Errors**：`EBADF`、`EINVAL`（`whence` 非法或结果为负）、`ESPIPE`（管道、控制台等不可 seek 的 FD）。
- **Stability**：testing。
- **Users**：`sh`、`snake`（7e/7f）。

### 22. `SYS_FSYNC` — fsync

- **What**：刷新描述符到持久介质。
- **Args**：`fd`。
- **Returns**：0；ramfs、`/dev/*` 与管道为空操作成功；FAT32 在 `disk-write` 构建刷设备，只读构建无脏页直接成功。
- **Errors**：`EBADF`。
- **Stability**：testing。
- **Users**：`sh`（写文件后落盘）、`snake`（7e/7f）。

### 23. `SYS_UNLINK` — unlink

- **What**：删除文件（打开中的文件延迟到最后一次 `close` 释放）。
- **Args**：`path`、`path_len`。
- **Returns**：0。
- **Errors**：`EFAULT`、`EINVAL`、`ENAMETOOLONG`、`ENOENT`、`ENOTDIR`、`ENOTEMPTY`（非空目录）、`EROFS`。
- **Safety**：`path` 为长度定界用户缓冲区（见上表）。
- **Stability**：testing。
- **Users**：`sh`（`rm`）、`snake`（7e/7f）。

### 24. `SYS_MKDIR` — mkdir

- **What**：创建目录。
- **Args**：`path`、`path_len`。
- **Returns**：0。
- **Errors**：`EFAULT`、`EINVAL`、`ENAMETOOLONG`、`EEXIST`、`ENOENT`（父目录不存在）、`ENOTDIR`、`EROFS`。
- **Safety**：`path` 为长度定界用户缓冲区（见上表）。
- **Stability**：testing。
- **Users**：`sh`（`mkdir`）、`snake`（7e/7f）。

### 25. `SYS_FSTAT` — fstat

- **What**：按已打开的 FD 查询元数据。
- **Args**：`fd`、`*mut Stat`。
- **Returns**：0，并写入 `Stat`。
- **Errors**：`EBADF`、`EFAULT`。
- **Safety**：`Stat` 由内核整体写出（见上表）。
- **Stability**：testing。
- **Users**：`sh`、`snake`（7f）。
