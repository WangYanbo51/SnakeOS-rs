# 跨边界结构体、常量与错误码（`snake-user-abi::types` / `errno` / `status`）

> 权威定义在 `src/user-abi/src/{types,errno,status}.rs`；本文件是审计视图。`scripts/check_abi_docs.py` 核对：
> 每个结构体的总大小/对齐/字段偏移与 `types.rs` 的 `size_of`/`align_of`/`offset_of!` 断言一致；每个常量的数值与 crate 常量一致；errno 表覆盖 `errno::ALL` 的全部条目。
> 所有结构体都是 `#[repr(C)]`、只含定宽整数；当前没有隐式 padding（字段偏移连续，偏移 + 大小之和等于结构体大小）。

## 结构体布局

### `Stat`

- 大小: 24 B，对齐: 8
- 由 `SYS_STAT` / `SYS_FSTAT` 由内核写出。

| 偏移 | 大小 | 字段 | 类型 |
| ---: | ---: | --- | --- |
| 0 | 8 | `size` | `u64` |
| 8 | 8 | `mtime` | `u64` |
| 16 | 4 | `kind` | `u32` |
| 20 | 4 | `mode` | `u32` |

```c
struct snake_stat {
    uint64_t size;   /* 文件字节数；目录/字符设备为 0 */
    uint64_t mtime;  /* Unix 纪元秒（RTC 按 UTC 解释）；未知为 0 */
    uint32_t kind;   /* FT_* */
    uint32_t mode;   /* 由 kind 固定（MODE_*），无 uid/权限模型 */
};
```

`kind` 取 `FT_UNKNOWN`/`FT_FILE`/`FT_DIR`/`FT_CHARDEV`/`FT_PIPE`；`mode` 由 `kind` 固定（`FT_FILE` → `MODE_FILE`，`FT_DIR` → `MODE_DIR`，`FT_CHARDEV` → `MODE_CHARDEV`，`FT_PIPE` → `MODE_PIPE`，`FT_UNKNOWN` → 0）。

### `TtySize`

- 大小: 4 B，对齐: 2
- `SYS_IOCTL(IOCTL_TTY_GETSIZE)` 由内核写出。

| 偏移 | 大小 | 字段 | 类型 |
| ---: | ---: | --- | --- |
| 0 | 2 | `rows` | `u16` |
| 2 | 2 | `cols` | `u16` |

```c
struct snake_tty_size {
    uint16_t rows;
    uint16_t cols;
};
```

### `PipeFds`

- 大小: 8 B，对齐: 4
- 类型别名 `[i32; 2]`：`SYS_PIPE` 写出 `[read_end, write_end]`（`flags` 是独立参数，不在此结构体中）。

| 偏移 | 大小 | 字段 | 类型 |
| ---: | ---: | --- | --- |
| 0 | 4 | `read_end` | `i32` |
| 4 | 4 | `write_end` | `i32` |

```c
struct snake_pipe_fds {
    int32_t read_end;
    int32_t write_end;
};
```

### `PollFd`

- 大小: 8 B，对齐: 4
- `SYS_POLL` 的输入/输出条目：调用方填 `fd`/`events`，内核只写 `revents`；`fd < 0` 表示忽略该项。

| 偏移 | 大小 | 字段 | 类型 |
| ---: | ---: | --- | --- |
| 0 | 4 | `fd` | `i32` |
| 4 | 2 | `events` | `u16` |
| 6 | 2 | `revents` | `u16` |

```c
struct snake_pollfd {
    int32_t fd;       /* < 0: ignored (revents stays 0) */
    uint16_t events;  /* POLLIN | POLLOUT requested by the caller */
    uint16_t revents; /* ready/error bits written by the kernel */
};
```

### `InputEvent`

- 大小: 24 B，对齐: 4
- `SYS_READ` 在 `/dev/input` 上每次返回整条记录（`len == 0` 返回 0；其余 `len < 24` 返回 `EINVAL`，否则 `len` 向下取整到 24 的倍数）；`min`/`max` 仅 `EV_ABS` 使用，其余事件为 0。

| 偏移 | 大小 | 字段 | 类型 |
| ---: | ---: | --- | --- |
| 0 | 4 | `kind` | `u32` |
| 4 | 4 | `code` | `u32` |
| 8 | 4 | `value` | `i32` |
| 12 | 4 | `min` | `i32` |
| 16 | 4 | `max` | `i32` |
| 20 | 4 | `source` | `u32` |

```c
struct snake_input_event {
    uint32_t kind;    /* EV_KEY / EV_BUTTON / EV_REL / EV_ABS */
    uint32_t code;    /* 键码、BTN_*、REL_* 或 ABS_* */
    int32_t  value;   /* 按键 1/0、相对位移或绝对位置 */
    int32_t  min;     /* EV_ABS 逻辑最小值，其余为 0 */
    int32_t  max;     /* EV_ABS 逻辑最大值，其余为 0 */
    uint32_t source;  /* SRC_PS2 / SRC_USB */
};
```

## 标志与常量

> 本节的标志位常量语义类型均为 `u32`；寄存器传入的 `flags`/`prot`/`request`/`whence`/`clock_id` 参数只取低 32 位，高 32 位不参与检查（见 [`syscalls.md`](syscalls.md) 总览“参数位宽”）。

### open 标志（`SYS_OPEN` 的 `flags`）

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `O_RDONLY` | 0 | 只读（默认） |
| `O_WRONLY` | 1 | 只写 |
| `O_RDWR` | 2 | 读写 |
| `O_ACCMODE` | 3 | 访问模式掩码 |
| `O_CREATE` | 0x100 | 不存在则创建 |
| `O_TRUNC` | 0x200 | 写打开时截断为 0 |
| `O_APPEND` | 0x400 | 写入追加到末尾（无写权限时 `SYS_OPEN` 返回 `EINVAL`） |
| `O_CLOEXEC` | 0x800 | 描述符在 `SYS_EXEC` 成功时关闭（无 `fcntl`，只能在 `open` 或 `SYS_PIPE` 的 `flags` 时设置；`SYS_DUP2` 会清除） |
| `O_NONBLOCK` | 0x1000 | 非阻塞模式：`/dev/console`、`/dev/input` 与管道无数据（或管道写满）时返回 `EAGAIN` 而不阻塞；普通文件与 `/dev/null` 不受影响（`open` 或 `SYS_PIPE` 的 `flags` 设置） |

### `SYS_PIPE` 的 `flags`

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `O_NONBLOCK` | 0x1000 | 设在两端的打开文件描述上：读空/写满时返回 `EAGAIN` 而不阻塞 |
| `O_CLOEXEC` | 0x800 | 设在两个描述符上：`SYS_EXEC` 成功时关闭 |

### `SYS_LSEEK` 的 `whence`

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `SEEK_SET` | 0 | 相对文件开头 |
| `SEEK_CUR` | 1 | 相对当前位置 |
| `SEEK_END` | 2 | 相对文件末尾 |

### `SYS_TIME_MS` 的 `clock_id`

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `CLOCK_MONOTONIC` | 0 | 开机以来毫秒 |
| `CLOCK_REALTIME` | 1 | Unix 纪元以来毫秒；RTC 不可用返回 `ENOSYS` |

### `SYS_MMAP` 的 `prot` 与 `flags`

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `PROT_READ` | 1 | 可读 |
| `PROT_WRITE` | 2 | 可写 |
| `PROT_EXEC` | 4 | 可执行（与 `PROT_WRITE` 不可同时置位，W^X） |
| `MAP_PRIVATE` | 1 | 私有映射（`fork` 后 COW）；与 `MAP_SHARED` 恰带其一 |
| `MAP_SHARED` | 2 | 共享映射（`fork` 后共享物理页）；与 `MAP_PRIVATE` 恰带其一 |
| `MAP_ANONYMOUS` | 4 | 匿名映射（必需） |
| `MAP_FIXED` | 8 | 映射到指定地址（须页对齐且在 mmap 窗口内） |

### `Stat.kind` 与 `Stat.mode`

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `FT_UNKNOWN` | 0 | 未知/其它 |
| `FT_FILE` | 1 | 普通文件 |
| `FT_DIR` | 2 | 目录 |
| `FT_CHARDEV` | 3 | 字符设备（console / fb / input） |
| `FT_PIPE` | 4 | 管道端 |
| `MODE_FILE` | 0o644 | `FT_FILE` 的 `Stat.mode` |
| `MODE_DIR` | 0o755 | `FT_DIR` 的 `Stat.mode` |
| `MODE_CHARDEV` | 0o600 | `FT_CHARDEV` 的 `Stat.mode` |
| `MODE_PIPE` | 0o600 | `FT_PIPE` 的 `Stat.mode` |

### `SYS_IOCTL` 请求

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `IOCTL_TTY_GETSIZE` | 1 | 查询终端行列数，`arg` 指向 `TtySize` |

### `SYS_POLL` 事件位（`PollFd.events` / `PollFd.revents`）

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `POLLIN` | 0x001 | 可读（有数据） |
| `POLLOUT` | 0x004 | 可写（有空间） |
| `POLLERR` | 0x008 | 仅结果位：错误（如管道写端无读端） |
| `POLLHUP` | 0x010 | 仅结果位：挂断/EOF（管道读端的所有写端已关闭） |
| `POLLNVAL` | 0x020 | 仅结果位：fd 未打开或越界 |

### `InputEvent` 的 `kind` / `code` / `source`

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `EV_KEY` | 1 | 键盘按键：`code` 为 USB HID usage page 0x07，`value` 1 按下 / 0 松开 |
| `EV_BUTTON` | 2 | 鼠标按钮：`code` 为 `BTN_*`，`value` 1/0 |
| `EV_REL` | 3 | 相对指针移动：`code` 为 `REL_*`，`value` 为有符号增量 |
| `EV_ABS` | 4 | 绝对指针轴：`code` 为 `ABS_*`，`value` 在 `min..=max` |
| `BTN_LEFT` | 1 | 左键 |
| `BTN_RIGHT` | 2 | 右键 |
| `BTN_MIDDLE` | 3 | 中键 |
| `REL_X` | 1 | 相对 X |
| `REL_Y` | 2 | 相对 Y |
| `ABS_X` | 1 | 绝对 X |
| `ABS_Y` | 2 | 绝对 Y |
| `SRC_PS2` | 1 | 事件来自 PS/2 控制器 |
| `SRC_USB` | 2 | 事件来自 USB HID 设备 |

## 退出状态编码（`snake-user-abi::status`）

`SYS_WAIT` 写出 `i32` 状态；不使用 POSIX 的 `WIFEXITED` 位打包，而是按高字节分三类：

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `EXIT_KILLED` | 0x100 | 被 `SYS_KILL` 终止 |
| `EXIT_FAULTED` | 0x200 | 被 CPU 异常终止（低字节为异常向量） |
| `EXIT_KIND_MASK` | 0x300 | 选择状态种类的位 |
| `EXIT_CODE_MASK` | 0xFF | 低字节：退出码或异常向量 |

| 状态范围 | 含义 | 构造/查询辅助 |
| --- | --- | --- |
| `0x00..=0xFF` | 正常退出，低 8 位为退出码 | `status::exited(code)` / `is_exited` / `exit_code` |
| `0x100` | 被 `SYS_KILL` 终止 | `status::killed()` / `is_killed` |
| `0x200..=0x21F` | CPU 异常终止，低字节为向量（如 0=#DE、6=#UD、13=#GP、14=#PF） | `status::faulted(vector)` / `is_faulted` / `fault_vector` |

## 错误码（`snake-user-abi::errno`）

系统调用返回 `-(errno)` 作为负的 `i64`；`0` 或正数为成功。数值沿用传统 POSIX 编号，集合包含内核实际会产生或明确保留的错误码（保留项在表中注明）；**新增错误码不算破坏性变更，改值算**。路径规则到错误码的映射：空/相对/嵌入 NUL/组件超 255 字节 → `EINVAL`；总长超 `MAX_PATH` → `ENAMETOOLONG`；不存在 → `ENOENT`；`SYS_OPEN` 打开目录 → `EISDIR`；只读 FAT32 挂载写/创建/删除 → `EROFS`；ramfs 单文件超限 → `EFBIG`、总容量或文件数超限 → `ENOSPC`。

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `EPERM` | 1 | 操作不允许（如 `kill(1)`） |
| `ENOENT` | 2 | 路径不存在 |
| `ESRCH` | 3 | 进程不存在或已回收 |
| `EIO` | 5 | I/O 错误 |
| `E2BIG` | 7 | `exec` 的 argv 超过 `MAX_ARGS` 或 `MAX_ARG_BYTES` |
| `ENOEXEC` | 8 | 坏的或不支持的 ELF 映像 |
| `EBADF` | 9 | 无效文件描述符 |
| `ECHILD` | 10 | 无子进程或目标不是直接子进程 |
| `EAGAIN` | 11 | 非阻塞（`O_NONBLOCK`）读/写会阻塞（`/dev/console`、`/dev/input`、管道） |
| `ENOMEM` | 12 | 内存不足 |
| `EACCES` | 13 | 权限拒绝 |
| `EFAULT` | 14 | 用户指针校验失败 |
| `EBUSY` | 16 | 资源忙 |
| `EEXIST` | 17 | 已存在 |
| `ENOTDIR` | 20 | 不是目录 |
| `EISDIR` | 21 | 是目录（`SYS_OPEN`/`SYS_EXEC`/`SYS_UNLINK` 作用于目录） |
| `EINVAL` | 22 | 参数非法 |
| `ENFILE` | 23 | 保留：阶段 7 用每进程 FD 表，满时返回 `EMFILE` |
| `EMFILE` | 24 | 本进程打开文件过多 |
| `ENOTTY` | 25 | 不支持的 ioctl / 非 TTY 的 TTY ioctl |
| `EFBIG` | 27 | 文件过大（超过 `RAMFS_MAX_FILE_BYTES` 或文件系统上限） |
| `ENOSPC` | 28 | 空间不足（ramfs 总容量或条目数超限） |
| `ESPIPE` | 29 | 不可 seek 的描述符（管道、控制台等） |
| `EROFS` | 30 | 只读文件系统 |
| `EPIPE` | 32 | 管道无读端 |
| `ERANGE` | 34 | 结果超出范围 |
| `ENAMETOOLONG` | 36 | 文件名过长 |
| `ENOSYS` | 38 | 未实现/未知系统调用；RTC 不可用的 `CLOCK_REALTIME` |
| `ENOTEMPTY` | 39 | 保留：阶段 7 `SYS_UNLINK` 不删除目录（一律返回 `EISDIR`） |
| `EOVERFLOW` | 75 | 值超出数据类型范围 |
| `ENOTSUP` | 95 | 操作不支持 |
| `ETIMEDOUT` | 110 | 操作超时 |

## padding 与写出规则

- 当前所有跨边界结构体都没有隐式 padding（偏移表连续，字段大小之和等于总大小），因此不存在“未初始化字节被拷给用户态”的窗口；`check_abi_docs.py` 要求每个 `pub struct` 都有 `align_of!` 断言、`offset_of!` 覆盖全部字段，并与偏移表逐项核对，保证这一点持续成立（`PipeFds` 是类型别名，仅核对大小与字段连续性）。
- `Stat`/`TtySize`/`PipeFds`/`InputEvent` 是内核写出（`SYS_STAT`/`SYS_FSTAT` 写 `Stat`、`SYS_IOCTL` 写 `TtySize`、`SYS_PIPE` 写 `PipeFds`、`/dev/input` 读写出 `InputEvent`）：内核整体写入全部字节，不读取调用方旧内容。
- `PollFd` 是唯一的**用户传入**结构体：调用方填 `fd`/`events`，内核先整体拷入内核缓冲、只读取这两个字段，等待结束后只把 `revents`（2 B）写回用户；不读取用户未初始化的 `revents`，也不回写 `fd`/`events`。
- 若未来引入带 padding 的结构体：内核写出前必须整体清零再填字段，用户传入结构体的 padding 不得被读取，padding 永不具有语义。
