# 系统调用契约（`snake-user-abi::syscall`）

> 编码（syscall 号、名称、稳定性函数、errno 集合）以 `src/user-abi/src/syscall.rs` 等为准；逐条语义（参数、返回、错误条件、字符语义、指针安全前提）以本文件为准；`docs/DESIGN.md` §5.7 只保留边界级承诺与失败语义。表格中的编号、名称、稳定性与错误码由 `scripts/check_abi_docs.py` 与 crate 常量/`syscall_name`/`syscall_stability`/`errno::ALL` 逐项核对，逐条契约的 `Stability`/`Errors` 行与总表互查。
> 调用约定（寄存器、`SYSCALL`/`SYSRET` 语义、返回值编码）见 [`arch/x86_64.md`](arch/x86_64.md)，错误码数值见 [`structs.md`](structs.md)。

## 总览

- **编号空间**：全局统一（仅 x86-64，无 compat 入口、无 per-arch 差异）；编号 `1..=SYSCALL_MAX` 连续、无空洞；`0` 与 `> SYSCALL_MAX` 未定义，调用返回 `-ENOSYS` 并计入 `syscall.unknown` 报告键；已定义但尚未实现的号同样返回 `-ENOSYS`。
- **稳定性**：全部已定义调用当前为 `testing`（`snake_user_abi::syscall::syscall_stability(nr)` 逐项给出；提升规则见 [`README.md`](README.md)）。
- **返回值**：`rax >= 0` 成功，`rax < 0` 为 `-(errno)`（`snake_user_abi::errno::neg`）；不使用全局 `errno` 变量。允许短读/短写，返回实际传输字节数。
- **错误码列**：只列契约明确写出的 `-errno`；“—”表示该调用不定义错误（总是成功或永不返回）。所有列出的名字都属于 `snake_user_abi::errno::ALL`。
- **参数位宽**：寄存器参数均为 64 位，但只按语义类型读取——语义类型为 `u32` 的参数（`flags`、`prot`、`request`、`whence`、`clock_id`）取低 32 位，高 32 位不参与检查（`arg as u32`）；`fd` 参数取低 32 位按 `i32` 解释（符号扩展）；`SYS_WAIT` 的 `pid`、`SYS_POLL` 的 `timeout_ms` 与 `SYS_LSEEK` 的 `offset` 按完整 64 位 `i64` 解释。
- **阻塞与非阻塞**：`/dev/console`、`/dev/input` 与管道在无数据（或管道写满）时阻塞；若描述符带 `O_NONBLOCK`（`/dev/console`、`/dev/input` 经 `SYS_OPEN`，管道经 `SYS_PIPE` 的 `flags` 在创建时设在两端），这些调用返回 `-EAGAIN` 而不阻塞；需要同时等待多个描述符时用 `SYS_POLL`。

## 总表

| 编号 | 名称 | 稳定性 | 签名 | 返回 | 错误码 |
| ---: | --- | --- | --- | --- | --- |
| 1 | `SYS_YIELD` | testing | `yield()` | 0 | — |
| 2 | `SYS_EXIT` | testing | `exit(code)` | 不返回 | — |
| 3 | `SYS_GETPID` | testing | `getpid()` | 当前 pid（> 0） | — |
| 4 | `SYS_SLEEP_MS` | testing | `sleep_ms(ms)` | 0 | `EINVAL` |
| 5 | `SYS_WRITE` | testing | `write(fd, buf, len)` | 实际写入字节数 | `EBADF` `EFAULT` `EAGAIN` `EPIPE` `EROFS` `EFBIG` `ENOSPC` |
| 6 | `SYS_READ` | testing | `read(fd, buf, len)` | 实际读取字节数（EOF 为 0） | `EBADF` `EFAULT` `EAGAIN` `EINVAL` |
| 7 | `SYS_OPEN` | testing | `open(path, path_len, flags)` | 新 fd | `EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `EISDIR` `ENOTDIR` `EROFS` `EMFILE` |
| 8 | `SYS_CLOSE` | testing | `close(fd)` | 0 | `EBADF` |
| 9 | `SYS_STAT` | testing | `stat(path, path_len, *mut Stat)` | 0 | `EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `ENOTDIR` |
| 10 | `SYS_BRK` | testing | `brk(addr)` | 新的 program break | `EINVAL` `ENOMEM` |
| 11 | `SYS_MMAP` | testing | `mmap(addr, len, prot, flags)` | 映射基址 | `EINVAL` `ENOMEM` |
| 12 | `SYS_MUNMAP` | testing | `munmap(addr, len)` | 0 | `EINVAL` |
| 13 | `SYS_FORK` | testing | `fork()` | 父进程为子 pid，子进程为 0 | `ENOMEM` |
| 14 | `SYS_EXEC` | testing | `exec(path, path_len, argv, argc)` | 成功不返回 | `EFAULT` `EINVAL` `E2BIG` `ENOENT` `EISDIR` `ENOEXEC` `ENOMEM` |
| 15 | `SYS_WAIT` | testing | `wait(pid, *mut i32)` | 被回收子进程 pid | `ECHILD` `EINVAL` `EFAULT` |
| 16 | `SYS_KILL` | testing | `kill(pid)` | 0 | `EINVAL` `EPERM` `ESRCH` |
| 17 | `SYS_PIPE` | testing | `pipe(*mut [i32; 2], flags)` | 0 | `EFAULT` `EINVAL` `EMFILE` `ENOMEM` |
| 18 | `SYS_IOCTL` | testing | `ioctl(fd, request, arg)` | 0 | `EBADF` `EFAULT` `ENOTTY` |
| 19 | `SYS_TIME_MS` | testing | `time_ms(clock_id)` | 毫秒数 | `EINVAL` `ENOSYS` |
| 20 | `SYS_DUP2` | testing | `dup2(oldfd, newfd)` | `newfd` | `EBADF` |
| 21 | `SYS_LSEEK` | testing | `lseek(fd, offset, whence)` | 新文件偏移 | `EBADF` `EINVAL` `ESPIPE` |
| 22 | `SYS_FSYNC` | testing | `fsync(fd)` | 0 | `EBADF` |
| 23 | `SYS_UNLINK` | testing | `unlink(path, path_len)` | 0 | `EFAULT` `EINVAL` `ENAMETOOLONG` `ENOENT` `ENOTDIR` `EISDIR` `EROFS` |
| 24 | `SYS_MKDIR` | testing | `mkdir(path, path_len)` | 0 | `EFAULT` `EINVAL` `ENAMETOOLONG` `EEXIST` `ENOENT` `ENOTDIR` `EROFS` |
| 25 | `SYS_FSTAT` | testing | `fstat(fd, *mut Stat)` | 0 | `EBADF` `EFAULT` |
| 26 | `SYS_POLL` | testing | `poll(fds, nfds, timeout_ms)` | 就绪条目数（超时为 0） | `EFAULT` `EINVAL` |

## 指针参数安全前提表

所有用户指针都是 untrusted：内核经 `copy_from_user`/`copy_to_user` 逐页校验（区间在 `[USER_BASE, USER_LIMIT)`、页表存在且 `PTE_USER`），配合 SMEP/SMAP；校验失败返回 `-EFAULT`，不 panic、不泄漏内核数据。用户态**不需要**保证指针有效，但需保证自己不想让内核读写的区域不被覆盖。

| 调用 | 指针参数 | 方向 | 校验与前提 | 失败 |
| --- | --- | --- | --- | --- |
| `SYS_WRITE` | `buf`（`len` 字节） | 用户 → 内核 | 逐页拷贝；跨入非法页时返回已传输字节数，首字节前即非法才返回错误；`len == 0` 返回 0（仍先校验 `fd`：无效或不可写返回 `EBADF`；有效则不触碰 `buf` 与设备） | `EFAULT` |
| `SYS_READ` | `buf`（`len` 字节） | 内核 → 用户 | 逐页拷贝；`len == 0` 返回 0（仍先校验 `fd`：无效或不可读返回 `EBADF`；有效则不消费、不触碰设备与 `buf`）；`/dev/input` 只返回整条 `InputEvent`（其余 `len < 24` 为 `EINVAL`，否则向下取整到 24 的倍数）；`/dev/console` 为字节流，可短读、可拆开转义序列 | `EFAULT` |
| `SYS_OPEN` / `SYS_STAT` / `SYS_UNLINK` / `SYS_MKDIR` | `path`（`path_len` 字节） | 用户 → 内核 | 长度定界（不要求 NUL、`path_len` 不含结尾 NUL），`0 < path_len <= MAX_PATH`，绝对路径；内核先拷入内核缓冲再按 `snake-logic::path` 规范化 | `EFAULT` `EINVAL` `ENAMETOOLONG` |
| `SYS_STAT` / `SYS_FSTAT` | `*mut Stat` | 内核 → 用户 | 整体写出 `Stat`（24 B）；不读取调用方旧内容 | `EFAULT` |
| `SYS_EXEC` | `path`、`argv`（`argc` 个用户指针 → NUL 结尾字符串） | 用户 → 内核 | 嵌套指针逐级校验：先读指针数组，再逐个字符串；`argv == 0` 仅允许 `argc == 0`；`argc < MAX_ARGS`（含内核写入的结尾 NULL 槽）、字符串总字节（含 NUL）`<= MAX_ARG_BYTES` | `EFAULT` `E2BIG` |
| `SYS_WAIT` | `*mut i32`（`status`） | 内核 → 用户 | 可为 NULL；非 NULL 时写入 `i32` 退出状态；写失败则子进程保持僵尸 | `EFAULT` |
| `SYS_PIPE` | `*mut [i32; 2]`（输出）、`flags` | 内核 → 用户（仅数组） | 写入 `[read_end, write_end]`；`flags` 仅允许 `O_NONBLOCK`/`O_CLOEXEC`（按 `u32` 取低 32 位），其他位 `EINVAL`；校验顺序 `flags` → `EMFILE` → `ENOMEM` → `EFAULT`，任一失败不安装任何 fd | `EFAULT` `EINVAL` |
| `SYS_IOCTL` | `arg`（按 `request` 解释） | 双向（按请求） | `IOCTL_TTY_GETSIZE` 时指向 `TtySize`（4 B）；未知请求或非 TTY fd 返回 `ENOTTY` | `EFAULT` `ENOTTY` |
| `SYS_POLL` | `fds`（`nfds` 个 `PollFd`，每项 8 B） | 用户 → 内核读 `fd`/`events`；内核 → 用户只写 `revents` | `nfds <= MAX_FDS`；内核先整体拷入内核缓冲，等待结束后只把每项的 `revents` 写回（`fd`/`events` 保持原值）；`nfds == 0` 时 `fds` 可为 0 | `EFAULT` |

## `/dev/console` 字符语义

`/dev/console` 是**翻译后的 ASCII 字符流**，不是原始 HID 键码（原始键码只经 `/dev/input`）。翻译归内核 console 层：`input` 层已持有修饰键与锁键状态，内核把按键事件翻译成字节后入队。

**读（`SYS_READ`）**：只处理按键按下事件（`value == 1`；松开事件不产生字节；阶段 7 无键盘自动重复）。读方向是**字节流而非消息流**：`SYS_READ` 允许短读，返回值是实际复制的字节数，可能小于 `len`，也可能只包含一条转义序列的前缀；调用方（`sh`/libc）必须用增量解析状态机跨多次 `read` 拼装转义序列。`len == 0` 返回 0 且不消费输入。阶段 7 无行规程/规范模式（始终 raw）与 termios。键盘布局仅 US（ASCII），未列出的键（F1–F12、小键盘、媒体键、修饰键本身）丢弃。

| 输入 | 输出字节 |
| --- | --- |
| 可打印键（`0x04..=0x38` 主键区） | ASCII `0x20..=0x7E`（Shift 与 CapsLock 生效；CapsLock 只影响字母） |
| Ctrl + 字母 | `0x01..=0x1A`（Ctrl+A=`0x01` … Ctrl+Z=`0x1A`；Ctrl+C=`0x03`、Ctrl+D=`0x04`） |
| Enter | `0x0A`（`\n`） |
| Backspace | `0x7F` |
| Tab | `0x09` |
| Esc | `0x1B` |
| 方向键 Up / Down / Left / Right | `ESC [ A` / `ESC [ B` / `ESC [ C` / `ESC [ D` |
| Home / End | `ESC [ H` / `ESC [ F` |
| Insert / Delete | `ESC [ 2 ~` / `ESC [ 3 ~` |
| PageUp / PageDown | `ESC [ 5 ~` / `ESC [ 6 ~` |

**写（`SYS_WRITE`）**：内核 console 是字符网格，只接受最小控制集合；阶段 7 **不支持 ANSI/CSI 转义序列**，也不支持 UTF-8（`>= 0x80` 的字节忽略）；没有输出转义状态机，字节逐个按表处理（`0x1B` 本身被忽略），调用方无需也无法依赖跨 `write` 的序列拼接。`sh` 的行编辑用 `\r`（回到行首）+ `0x08`（退格擦除）+ 空格 + 重绘实现。

| 写入字节 | 行为 |
| --- | --- |
| `0x0A`（`\n`） | 回到第 0 列并换到下一行（CR+LF） |
| `0x0D`（`\r`） | 光标回到当前行第 0 列 |
| `0x09`（`\t`） | 前进到下一个 8 列的倍数（用空格填充） |
| `0x08`（退格） | 光标左移一列（到第 0 列为止）并清除该格 |
| `0x20..=0x7E` | 写入可打印 ASCII 字符，到达行尾自动换行 |
| 其它字节（含 `0x1B`、`0x7F`、`>= 0x80`） | 忽略 |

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
- **Returns**：`0..=len` 实际写入字节数；`len == 0` 返回 0（仍先校验 `fd`：无效或不可写返回 `EBADF`；有效则返回 0 且不触碰缓冲区或设备）；管道满时阻塞到至少 1 字节可写即返回写入数（允许短写），带 `O_NONBLOCK` 时满则 `-EAGAIN`；写端关闭/无读端的管道返回 `EPIPE`；`/dev/console` 按上表最小控制集合绘制，其余字节忽略；只读 FAT32 挂载返回 `EROFS`；ramfs 单文件超限 `EFBIG`、总容量或文件数超限 `ENOSPC`。
- **Errors**：`EBADF`（fd 无效或不可写）、`EFAULT`（缓冲区非法且首字节前即失败）、`EAGAIN`（`O_NONBLOCK` 且管道写满）、`EPIPE`、`EROFS`、`EFBIG`、`ENOSPC`。
- **Safety**：`buf` 为用户缓冲区（见上表），内核逐页 `copy_from_user`。
- **Stability**：testing。
- **Users**：`libc` 封装、`init`/`sh`（控制台）、`snake`（7d–7e）。

### 6. `SYS_READ` — read

- **What**：从 FD 读字节；允许短读，返回实际读取数。
- **Args**：`fd`、`buf`、`len`。
- **Returns**：`0..=len`；`len == 0` 返回 0（仍先校验 `fd`：无效或不可读返回 `EBADF`；有效则返回 0，不消费输入、不触碰设备与缓冲区）；`/dev/console` 返回内核翻译的 ASCII 字符流（见上节：US 布局、Shift/CapsLock/Ctrl、固定转义序列），无行规程/无回显，无输入时阻塞到至少 1 字节可用后返回可用字节（**允许短读，可拆开转义序列**，调用方用增量状态机拼装），带 `O_NONBLOCK` 时无数据返回 `-EAGAIN`；`/dev/input` 返回整条 `InputEvent`（原始 HID 键码；`len == 0` 返回 0，其余 `len < 24` 返回 `EINVAL`，否则按 24 向下取整），无事件阻塞或 `O_NONBLOCK` 下 `-EAGAIN`；管道空且有写端时阻塞（`O_NONBLOCK` 下 `-EAGAIN`），写端全关后 EOF；普通文件到末尾返回 0；`/dev/null` 返回 0。
- **Errors**：`EBADF`（fd 无效或不可读）、`EFAULT`、`EAGAIN`（`O_NONBLOCK` 且无数据）、`EINVAL`（`/dev/input` 的 `0 < len < 24`）。
- **Safety**：`buf` 为用户缓冲区（见上表），内核逐页 `copy_to_user`。
- **Stability**：testing。
- **Users**：`libc` 封装、`sh`（控制台读）、`snake`（`/dev/input`，7e）。

### 7. `SYS_OPEN` — open

- **What**：按路径打开文件并返回 FD；打开目录返回 `EISDIR`（阶段 7 无目录枚举调用）。
- **Args**：`path`、`path_len`、`flags`（访问模式 `O_RDONLY` 默认 / `O_WRONLY` / `O_RDWR`，可选 `O_CREATE`/`O_TRUNC`/`O_APPEND`/`O_CLOEXEC`/`O_NONBLOCK`）。
- **Returns**：新 fd（`0..MAX_FDS`），带 `O_CLOEXEC` 时该标志记在描述符上，`SYS_EXEC` 成功时关闭；`O_NONBLOCK` 记在打开文件上，影响后续 `SYS_READ`/`SYS_WRITE`。
- **Errors**：`EFAULT`（路径或内核缓冲拷贝失败）、`EINVAL`（空/相对路径、嵌入 NUL、组件超 255 字节、未知 flags 位、`O_TRUNC` 或 `O_APPEND` 未带写权限、`O_CREATE`/`O_TRUNC` 作用于已有非普通文件如 `/dev/*`）、`ENAMETOOLONG`（总长超 `MAX_PATH`）、`ENOENT`、`EISDIR`（目录，优先于标志检查）、`ENOTDIR`、`EROFS`（只读挂载上创建/截断/写打开）、`EMFILE`（FD 表满）。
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
- **Returns**：0，并向 `Stat` 写入 `size`/`mtime`/`kind`/`mode`（`mode` 由 `kind` 固定，见 `structs.md`；`mtime` 为 RTC 按 UTC 解释的秒数）。
- **Errors**：`EFAULT`、`EINVAL`、`ENAMETOOLONG`、`ENOENT`、`ENOTDIR`。
- **Safety**：`path` 用户读、`Stat` 内核写（见上表）。
- **Stability**：testing。
- **Users**：`sh`、`snake`（7f）。

### 10. `SYS_BRK` — brk

- **What**：查询/设置 program break（映像末尾向上取整到页的初始值）。
- **Args**：`addr`；`addr == 0` 仅查询；非零 `addr` 必须页对齐且在 `[initial_brk, USER_BRK_LIMIT]` 内。
- **Returns**：新的（或当前的）break（总是页对齐）；收缩立即释放页，增长映射清零页；初始 break 已等于 `USER_BRK_LIMIT` 时只能查询或保持原值。
- **Errors**：`EINVAL`（非零 `addr` 未页对齐或越界）、`ENOMEM`（分配失败，break 保持原值）。
- **Stability**：testing。
- **Users**：`src/user/libc` 的堆分配器（7d 起）。

### 11. `SYS_MMAP` — mmap

- **What**：建立匿名映射。
- **Args**：`addr`、`len`、`prot`（`PROT_READ|PROT_WRITE|PROT_EXEC` 子集，0 即 `PROT_NONE` 允许；`PROT_WRITE|PROT_EXEC` 同时出现返回 `EINVAL`，W^X）、`flags`（必须含 `MAP_ANONYMOUS`，且 `MAP_PRIVATE`/`MAP_SHARED` 恰带其一；可选 `MAP_FIXED`）。
- **Returns**：映射基址；无 `MAP_FIXED` 时忽略 `addr`，从 `[USER_MMAP_BASE, USER_MMAP_TOP)` 选空闲区间；有 `MAP_FIXED` 时要求页对齐且在窗口内，并替换所有被重叠的既有映射（可跨多个映射）；`len` 向上取整到页；新页清零；`MAP_FIXED` 替换是原子的（先分配全部新页再替换，中途 `ENOMEM` 时原有映射全部保持不变）；`MAP_PRIVATE` 在 `fork` 后 COW，`MAP_SHARED` 匿名页父子共享同一物理页且一侧 `munmap` 不影响另一侧。
- **Errors**：`EINVAL`（`len == 0`、flags/prot 组合非法、`MAP_FIXED` 未对齐或越界）、`ENOMEM`（区间不足或物理页不足）。
- **Stability**：testing。
- **Users**：`libc` 分配器、`sh`（7d/7f）。

### 12. `SYS_MUNMAP` — munmap

- **What**：解除匿名映射。
- **Args**：`addr`（页对齐且在 mmap 窗口内）、`len`（向上取整到页，`addr + len` 不得越过 `USER_MMAP_TOP`）。
- **Returns**：0；未映射的页是空操作成功。
- **Errors**：`EINVAL`（`addr` 未对齐、不在窗口内，或向上取整后的 `addr + len` 越过 `USER_MMAP_TOP`）。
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

- **What**：用磁盘上的 ELF 映像替换当前进程映像（仅静态非 PIE `ET_EXEC`，路径约定 `/BIN/*.ELF`，加载器要求映像带 ABI note，见 `arch/x86_64.md`）。
- **Args**：`path`、`path_len`、`argv`（用户指针数组，`argc == 0` 时可为 0）、`argc`（`< MAX_ARGS`）。
- **Returns**：成功不返回；失败时旧映像保持完整。内核写入结尾 NULL 并构造初始栈（`argc/argv/NULL/envp NULL/auxv`，见 `arch/x86_64.md`）；成功时关闭带 `O_CLOEXEC` 的 FD。
- **Errors**：`EFAULT`（嵌套指针非法）、`EINVAL`（路径/参数非法）、`E2BIG`（`argc >= MAX_ARGS` 或 argv 字符串总字节含 NUL 超过 `MAX_ARG_BYTES`）、`ENOENT`（路径不存在）、`EISDIR`（路径是目录）、`ENOEXEC`（非 `ET_EXEC`、非 x86-64、段越界/W^X/重叠/触及栈 guard、缺少或错误的 ABI note 等）、`ENOMEM`。
- **Safety**：`path` 与 `argv` 为 untrusted 嵌套指针，逐级 `copy_from_user` 校验（见上表）。
- **Stability**：testing。
- **Users**：`sh`（`/BIN/*.ELF`）、`init`（7d/7f）。

### 15. `SYS_WAIT` — wait

- **What**：阻塞等待并回收一个子进程；已退出的子进程立即回收不阻塞。
- **Args**：`pid`（按 `i64` 解释：`-1` 任一子进程，正数必须是直接子进程，`0` 或 `< -1` 返回 `EINVAL`）、`*mut i32`（`status`，可为 NULL）。
- **Returns**：被回收子进程的 pid；状态按 `snake_user_abi::status` 编码（`exited`/`killed`/`faulted`，见 `structs.md`）；先写 `status` 再释放子进程槽，写失败时子进程保持僵尸、调用返回 `EFAULT`，调用方可用有效指针重试；孤儿重挂到 PID 1。
- **Errors**：`ECHILD`（无子进程或正数 pid 不是直接子进程）、`EINVAL`（`pid == 0` 或 `< -1`）、`EFAULT`（`status` 指针非法；子进程保持僵尸）。
- **Safety**：`status` 可为 NULL，非 NULL 时内核写 `i32`（见上表）。
- **Stability**：testing。
- **Users**：`init`（回收孤儿）、`sh`（前台命令回收，7d/7f）。

### 16. `SYS_KILL` — kill

- **What**：终止另一个进程（阶段 7 无信号机制，单参）。
- **Args**：`pid`（必须为正）。
- **Returns**：0；目标以 `status::killed()` 状态退出；阻塞在可中断等待（`SYS_READ` 的 console/input/pipe、`SYS_WAIT`、`SYS_SLEEP_MS`、`SYS_POLL`）中的目标被立即唤醒并退出、不再返回用户态；处于不可中断内核路径的目标在下次返回用户态前终止；僵尸为空操作成功；`kill(getpid())` 允许并终止调用者。
- **Errors**：`EINVAL`（`pid <= 0`）、`EPERM`（`pid == 1`，init 不可杀）、`ESRCH`（不存在或已回收）。
- **Stability**：testing。
- **Users**：`sh`（前台进程终止，7f）。

### 17. `SYS_PIPE` — pipe

- **What**：创建匿名管道（容量 `PIPE_CAPACITY` 字节，内核环形缓冲，不落 ramfs）；`flags` 在创建时设置两端的标志。
- **Args**：`*mut [i32; 2]`（输出）、`flags`（按 `u32` 取低 32 位；允许 `O_NONBLOCK` 与 `O_CLOEXEC` 的任意组合；其他位返回 `EINVAL`）。`O_NONBLOCK` 设在两端的打开文件描述上，`O_CLOEXEC` 设在两个描述符上。校验顺序：`flags`（`EINVAL`）→ FD 表空位（`EMFILE`）→ 缓冲分配（`ENOMEM`）→ 写出 `[read_end, write_end]`（`EFAULT`）。
- **Returns**：0，并写入 `[read_end, write_end]`；读在空且有写端时阻塞（`O_NONBLOCK` 下 `-EAGAIN`）、返回可用字节（短读）；写在满时阻塞（`O_NONBLOCK` 下 `-EAGAIN`）、至少 1 字节可写即写入并返回（允许短写）；写端全关后读端 EOF，读端全关后写返回 `EPIPE`。任一失败都不安装任何 fd、不占用 FD 槽位、不泄漏缓冲（写出失败时回滚已分配的描述符与缓冲）。
- **Errors**：`EINVAL`（`flags` 含未知位；先于其他检查）、`EMFILE`（FD 表不足两个空位）、`ENOMEM`（环形缓冲分配失败）、`EFAULT`（指针非法，写出失败时回滚）。
- **Safety**：输出数组由内核写出（见上表）；`flags` 仅做位检查；`flags` 校验先于指针写出。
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
- **Args**：`clock_id`：`CLOCK_MONOTONIC`（开机以来毫秒）或 `CLOCK_REALTIME`（Unix 纪元以来毫秒；RTC 按 UTC 解释，不提供时区，秒精度故毫秒部分恒为 0，与 `Stat.mtime` 同一时钟源）。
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
- **Returns**：新偏移（非负）；允许 seek 过文件末尾（随后读返回 0）；在越过 EOF 的偏移写入时，ramfs 与 FAT32 均把空洞补零（不产生稀疏文件），并受与普通写入相同的上限约束（单文件 `EFBIG`、ramfs 容量/条目 `ENOSPC`）。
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

- **What**：删除文件（打开中的文件延迟到最后一次 `close` 释放）；目录一律 `EISDIR`（阶段 7 无 `SYS_RMDIR`）。
- **Args**：`path`、`path_len`。
- **Returns**：0。
- **Errors**：`EFAULT`、`EINVAL`、`ENAMETOOLONG`、`ENOENT`、`ENOTDIR`、`EISDIR`（任何目录，空或非空）、`EROFS`。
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

### 26. `SYS_POLL` — poll

- **What**：同时等待多个描述符就绪（`/dev/console`、`/dev/input`、管道读写端、普通文件、`/dev/null`）；子进程退出不是可 poll 事件（前台命令用阻塞 `SYS_WAIT`）。
- **Args**：`fds`（`*mut PollFd` 数组，每项 8 B）、`nfds`（`<= MAX_FDS`；`nfds == 0` 且 `timeout_ms >= 0` 时纯睡眠至多 `timeout_ms` 后返回 0）、`timeout_ms: i64`（`0` 立即轮询、`-1` 无限等待、正值最多等待该毫秒数；`< -1` 为 `EINVAL`；正超时按 `TICK_HZ` tick 计时，与 `SYS_SLEEP_MS` 同粒度，实际可能多等至多一个 tick）。
- **Returns**：`revents != 0` 的条目数（超时为 0）；每项的 `fd`/`events` 保持调用方传入值，内核只写 `revents`。就绪规则：普通文件与 `/dev/null` 对请求的 `POLLIN`/`POLLOUT` 恒就绪；`/dev/console` 有输入字节时置 `POLLIN`、恒置 `POLLOUT`；`/dev/input` 有事件时置 `POLLIN`；管道读端有数据置 `POLLIN`、所有写端关闭后置 `POLLHUP`；管道写端有空间置 `POLLOUT`、无读端置 `POLLERR`。`fd < 0` 忽略（`revents = 0`）；非负但越界或未打开置 `POLLNVAL`；`POLLERR`/`POLLHUP`/`POLLNVAL` 与请求的 `events` 无关，未知 `events` 位忽略。等待可被 `SYS_KILL` 中断（阶段 7 无 `EINTR`）。
- **Errors**：`EFAULT`（`fds` 非法）、`EINVAL`（`nfds > MAX_FDS`、`timeout_ms < -1`、或 `nfds == 0` 且 `timeout_ms == -1`）。
- **Safety**：`fds` 数组先整体拷入内核缓冲，等待结束后只写回每项 `revents`（见上表）；`PollFd` 无 padding。
- **Stability**：testing。
- **Users**：`snake`（无输入时阻塞到下一帧或输入，7e）、`sh`（控制台输入，7f；子进程回收用阻塞 `SYS_WAIT`）。
