# 跨边界结构体、常量与错误码（`snake-user-abi::types` / `errno` / `status`）

所有结构体使用 `#[repr(C)]` 和定宽整数。大小、对齐和偏移均以字节计，定义见 [snake-user-abi](../../src/user-abi/src)。

## 结构体布局

### `Dirent`

- 大小: 272 B，对齐: 8
- `kind` 取 `FT_*`。文件名为前 `name_len` 字节的 UTF-8，最长 255 字节，剩余空间清零。

| 偏移 | 大小 | 字段 | 类型 |
| ---: | ---: | --- | --- |
| 0 | 8 | `size` | `u64` |
| 8 | 4 | `kind` | `u32` |
| 12 | 4 | `name_len` | `u32` |
| 16 | 256 | `name` | `[u8; 256]` |

### `Statx`

- 大小: 40 B，对齐: 8
- 同一次挂载期间用 `mount_id` 和 `inode` 判断两个现存路径是否指向同一对象。删除后编号可复用。
- `kind` 取 `FT_*`。只读对象清除 `mode` 的写位。`/tmp` 下的 `uid`、`gid` 和 `mode` 来自节点，重启后清空。其余挂载使用固定属主和权限，`reserved` 为零。

| 偏移 | 大小 | 字段 | 类型 |
| ---: | ---: | --- | --- |
| 0 | 8 | `size` | `u64` |
| 8 | 8 | `inode` | `u64` |
| 16 | 4 | `mount_id` | `u32` |
| 20 | 4 | `kind` | `u32` |
| 24 | 4 | `mode` | `u32` |
| 28 | 4 | `uid` | `u32` |
| 32 | 4 | `gid` | `u32` |
| 36 | 4 | `reserved` | `u32` |

### `Stat`

- 大小: 24 B，对齐: 8
- 由内核通过 `SYS_STAT` / `SYS_FSTAT` 写出。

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
    uint32_t mode;   /* tmp 节点权限，其他挂载按类型返回默认值 */
};
```

`kind` 取 `FT_UNKNOWN`/`FT_FILE`/`FT_DIR`/`FT_CHARDEV`/`FT_PIPE`；`mode` 在 `/tmp` 中返回节点权限，其他挂载沿用 `kind` 默认值（`FT_FILE` → `MODE_FILE`，`FT_DIR` → `MODE_DIR`，`FT_CHARDEV` → `MODE_CHARDEV`，`FT_PIPE` → `MODE_PIPE`，`FT_UNKNOWN` → 0）。

### `FbInfo`

- 大小: 16 B，对齐: 4
- 只报告逻辑尺寸与用户像素格式，不暴露物理地址。

| 偏移 | 大小 | 字段 | 类型 |
| ---: | ---: | --- | --- |
| 0 | 4 | `width` | `u32` |
| 4 | 4 | `height` | `u32` |
| 8 | 4 | `format` | `u32` |
| 12 | 4 | `bytes_per_pixel` | `u32` |

### `FbPresent`

- 大小: 32 B，对齐: 8
- `pixels` 指向首个源像素，`stride` 是相邻源行首之间的像素数，至少为 `width`。`x,y` 为屏幕左上角起算的目标坐标。宽高非零，矩形须完全位于屏幕内，`reserved` 必须为零。

| 偏移 | 大小 | 字段 | 类型 |
| ---: | ---: | --- | --- |
| 0 | 8 | `pixels` | `u64` |
| 8 | 4 | `x` | `u32` |
| 12 | 4 | `y` | `u32` |
| 16 | 4 | `width` | `u32` |
| 20 | 4 | `height` | `u32` |
| 24 | 4 | `stride` | `u32` |
| 28 | 4 | `reserved` | `u32` |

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
    uint16_t events;  /* POLLIN | POLLOUT | POLLCHILD requested by the caller */
    uint16_t revents; /* ready/error bits written by the kernel */
};
```

### `InputEvent`

- 大小: 24 B，对齐: 4
- `SYS_READ` 在 `/dev/input` 上每次返回整条记录（`len == 0` 返回 0；其余 `len < 24` 返回 `EINVAL`，否则 `len` 向下取整到 24 的倍数）；`min`/`max` 仅 `EV_ABS` 使用，其余事件为 0。`/dev/input` 只能以 `O_RDONLY` 打开；多个 fd 共享全局设备输入队列，不每 fd 复制事件。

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
    uint32_t code;    /* EV_KEY 时为 KEY_*（HID page 0x07），其余为 BTN_* / REL_* / ABS_* */
    int32_t  value;   /* 按键 1/0、相对位移或绝对位置 */
    int32_t  min;     /* EV_ABS 逻辑最小值，其余为 0 */
    int32_t  max;     /* EV_ABS 逻辑最大值，其余为 0 */
    uint32_t source;  /* SRC_PS2 / SRC_USB */
};
```

## 标志与常量

> 本节的标志位常量语义类型均为 `u32`；寄存器传入的 `flags`/`prot`/`request`/`whence`/`clock_id`/`cmd`/`arg` 参数只取低 32 位，高 32 位不参与检查（见 [`syscalls.md`](syscalls.md) 总览“参数位宽”）。

### open 标志（`SYS_OPEN` 的 `flags`）

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `O_RDONLY` | 0 | 只读（默认） |
| `O_WRONLY` | 1 | 只写 |
| `O_RDWR` | 2 | 读写 |
| `LOCK_UN` | 0 | 释放锁 |
| `LOCK_SH` | 1 | 非阻塞共享锁 |
| `LOCK_EX` | 2 | 非阻塞独占锁 |
| `O_ACCMODE` | 3 | 访问模式掩码 |
| `O_CREATE` | 0x100 | 不存在则创建 |
| `O_TRUNC` | 0x200 | 写打开时截断为 0 |
| `O_APPEND` | 0x400 | 写入追加到末尾（无写权限时 `SYS_OPEN` 返回 `EINVAL`） |
| `O_CLOEXEC` | 0x800 | 描述符标志：在 `SYS_EXEC` 成功时关闭；可在 `open`/`SYS_PIPE` 的 `flags` 设置，或用 `SYS_FCNTL` 的 `F_SETFD` 修改（`SYS_DUP2` 会清除） |
| `O_EXCL` | 0x2000 | 配合 O_CREATE 独占创建，已存在则返回 EEXIST |
| `O_NONBLOCK` | 0x1000 | 非阻塞模式（属打开文件描述）：`/dev/console`、`/dev/input` 与管道无数据（或管道写满）时返回 `EAGAIN` 而不阻塞；`/dev/kmsg` 使用跟踪模式，普通文件与 `/dev/null` 不受影响；可在 `open`/`SYS_PIPE` 的 `flags` 设置或用 `SYS_FCNTL` 的 `F_SETFL` 修改 |

### `SYS_PIPE` 的 `flags`

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `O_NONBLOCK` | 0x1000 | 设在两端的打开文件描述上：读空/写满时返回 `EAGAIN` 而不阻塞 |
| `O_CLOEXEC` | 0x800 | 设在两个描述符上：`SYS_EXEC` 成功时关闭 |

### `SYS_FCNTL` 的 `cmd`

`cmd` 与 `arg` 均按 `u32` 取低 32 位；`F_SETFD`/`F_GETFD` 作用于 FD 表项（描述符标志），`F_SETFL`/`F_GETFL` 作用于底层打开文件描述（`dup2`/`fork` 后共享）。

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `F_GETFD` | 1 | 返回描述符标志（当前仅 `O_CLOEXEC` 位有意义，其余位为 0）；`arg` 忽略 |
| `F_SETFD` | 2 | 设置描述符标志：仅取 `arg` 的 `O_CLOEXEC` 位，其余位忽略；返回 0 |
| `F_GETFL` | 3 | 返回打开文件状态：访问模式（`O_RDONLY`/`O_WRONLY`/`O_RDWR`，见 `O_ACCMODE`）与状态位（`O_APPEND`/`O_NONBLOCK` 等，不含 `O_CREATE`/`O_TRUNC`/`O_CLOEXEC`）；`arg` 忽略 |
| `F_SETFL` | 4 | 修改打开文件状态位：仅取 `arg` 的 `O_NONBLOCK` 位更新（其余状态位与访问模式不变，`O_NONBLOCK` 以外的 `arg` 位忽略）；返回 0 |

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
| `PROT_WRITE` | 2 | 可写，隐含可读 |
| `PROT_EXEC` | 4 | 可执行，隐含可读（与 `PROT_WRITE` 不可同时置位，W^X） |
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
| `IOCTL_TTY_GETMODE` | 0x5402 | 查询当前进程终端模式 |
| `IOCTL_TTY_SETMODE` | 0x5403 | 设置模式位 |
| `IOCTL_TTY_FLUSH_INPUT` | 0x5404 | root 清空当前终端输入，`arg` 为 0 |
| `TTY_ICANON` | 1 | 规范行输入 |
| `TTY_ECHO` | 2 | 输入回显 |
| `IOCTL_TTY_BIND` | 0x5401 | PID 1 选择进程终端，`arg` 直接传编号 1 或 2 |
| `TTY_COUNT` | 2 | 虚拟终端数量 |
| `IOCTL_INPUT_GRAB` | 0x4900 | 独占 `/dev/input`，`arg` 传 0 |
| `IOCTL_FB_GETINFO` | 0x4600 | 查询屏幕，写出 `FbInfo` |
| `IOCTL_FB_ACQUIRE` | 0x4601 | 独占显示，`arg` 传 0 |
| `IOCTL_FB_PRESENT` | 0x4602 | 读取 `FbPresent` 与源像素 |
| `FB_XRGB8888` | 1 | 每像素 4 B，数值 0x00RRGGBB，高字节忽略 |

### `SYS_POLL` 事件位（`PollFd.events` / `PollFd.revents`）

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `POLLIN` | 0x001 | 可读（有数据） |
| `POLLOUT` | 0x004 | 可写（有空间） |
| `POLLERR` | 0x008 | 仅结果位：错误（如管道写端无读端） |
| `POLLCHILD` | 0x040 | 控制台订阅直接子进程退出或尚未确认的暂停 |
| `POLLHUP` | 0x010 | 仅结果位：挂断/EOF（管道读端的所有写端已关闭） |
| `POLLNVAL` | 0x020 | 仅结果位：fd 未打开或越界 |

### `InputEvent` 的 `kind` / `code` / `source`

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `EV_KEY` | 1 | 键盘按键：`code` 为下表 `KEY_*`（USB HID usage page 0x07），`value` 1 按下 / 0 松开 |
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

### `EV_KEY` 键码（`KEY_*`，USB HID usage page 0x07）

`InputEvent.code` 在 `kind == EV_KEY` 时取下列 `KEY_*` 之一（`u32`）。数值与内核 `input::Key`（`#[repr(u8)]`）的显式判别值逐一相等，由 `scripts/check_abi_docs.py` 交叉核对；修饰键使用 E0–E7 段（`KEY_LEFT_CONTROL`..`KEY_RIGHT_META`）。下表说明列中的英文为键名助记。

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `KEY_A` | 0x04 | `A`（HID page 0x07 usage `0x04`） |
| `KEY_B` | 0x05 | `B`（HID page 0x07 usage `0x05`） |
| `KEY_C` | 0x06 | `C`（HID page 0x07 usage `0x06`） |
| `KEY_D` | 0x07 | `D`（HID page 0x07 usage `0x07`） |
| `KEY_E` | 0x08 | `E`（HID page 0x07 usage `0x08`） |
| `KEY_F` | 0x09 | `F`（HID page 0x07 usage `0x09`） |
| `KEY_G` | 0x0A | `G`（HID page 0x07 usage `0x0A`） |
| `KEY_H` | 0x0B | `H`（HID page 0x07 usage `0x0B`） |
| `KEY_I` | 0x0C | `I`（HID page 0x07 usage `0x0C`） |
| `KEY_J` | 0x0D | `J`（HID page 0x07 usage `0x0D`） |
| `KEY_K` | 0x0E | `K`（HID page 0x07 usage `0x0E`） |
| `KEY_L` | 0x0F | `L`（HID page 0x07 usage `0x0F`） |
| `KEY_M` | 0x10 | `M`（HID page 0x07 usage `0x10`） |
| `KEY_N` | 0x11 | `N`（HID page 0x07 usage `0x11`） |
| `KEY_O` | 0x12 | `O`（HID page 0x07 usage `0x12`） |
| `KEY_P` | 0x13 | `P`（HID page 0x07 usage `0x13`） |
| `KEY_Q` | 0x14 | `Q`（HID page 0x07 usage `0x14`） |
| `KEY_R` | 0x15 | `R`（HID page 0x07 usage `0x15`） |
| `KEY_S` | 0x16 | `S`（HID page 0x07 usage `0x16`） |
| `KEY_T` | 0x17 | `T`（HID page 0x07 usage `0x17`） |
| `KEY_U` | 0x18 | `U`（HID page 0x07 usage `0x18`） |
| `KEY_V` | 0x19 | `V`（HID page 0x07 usage `0x19`） |
| `KEY_W` | 0x1A | `W`（HID page 0x07 usage `0x1A`） |
| `KEY_X` | 0x1B | `X`（HID page 0x07 usage `0x1B`） |
| `KEY_Y` | 0x1C | `Y`（HID page 0x07 usage `0x1C`） |
| `KEY_Z` | 0x1D | `Z`（HID page 0x07 usage `0x1D`） |
| `KEY_DIGIT1` | 0x1E | `DIGIT1`（HID page 0x07 usage `0x1E`） |
| `KEY_DIGIT2` | 0x1F | `DIGIT2`（HID page 0x07 usage `0x1F`） |
| `KEY_DIGIT3` | 0x20 | `DIGIT3`（HID page 0x07 usage `0x20`） |
| `KEY_DIGIT4` | 0x21 | `DIGIT4`（HID page 0x07 usage `0x21`） |
| `KEY_DIGIT5` | 0x22 | `DIGIT5`（HID page 0x07 usage `0x22`） |
| `KEY_DIGIT6` | 0x23 | `DIGIT6`（HID page 0x07 usage `0x23`） |
| `KEY_DIGIT7` | 0x24 | `DIGIT7`（HID page 0x07 usage `0x24`） |
| `KEY_DIGIT8` | 0x25 | `DIGIT8`（HID page 0x07 usage `0x25`） |
| `KEY_DIGIT9` | 0x26 | `DIGIT9`（HID page 0x07 usage `0x26`） |
| `KEY_DIGIT0` | 0x27 | `DIGIT0`（HID page 0x07 usage `0x27`） |
| `KEY_ENTER` | 0x28 | `ENTER`（HID page 0x07 usage `0x28`） |
| `KEY_ESC` | 0x29 | `ESC`（HID page 0x07 usage `0x29`） |
| `KEY_BACKSPACE` | 0x2A | `BACKSPACE`（HID page 0x07 usage `0x2A`） |
| `KEY_TAB` | 0x2B | `TAB`（HID page 0x07 usage `0x2B`） |
| `KEY_SPACE` | 0x2C | `SPACE`（HID page 0x07 usage `0x2C`） |
| `KEY_MINUS` | 0x2D | `MINUS`（HID page 0x07 usage `0x2D`） |
| `KEY_EQUAL` | 0x2E | `EQUAL`（HID page 0x07 usage `0x2E`） |
| `KEY_LEFT_BRACKET` | 0x2F | `LEFT BRACKET`（HID page 0x07 usage `0x2F`） |
| `KEY_RIGHT_BRACKET` | 0x30 | `RIGHT BRACKET`（HID page 0x07 usage `0x30`） |
| `KEY_BACKSLASH` | 0x31 | `BACKSLASH`（HID page 0x07 usage `0x31`） |
| `KEY_NON_US_HASH` | 0x32 | `NON US HASH`（HID page 0x07 usage `0x32`） |
| `KEY_SEMICOLON` | 0x33 | `SEMICOLON`（HID page 0x07 usage `0x33`） |
| `KEY_APOSTROPHE` | 0x34 | `APOSTROPHE`（HID page 0x07 usage `0x34`） |
| `KEY_GRAVE` | 0x35 | `GRAVE`（HID page 0x07 usage `0x35`） |
| `KEY_COMMA` | 0x36 | `COMMA`（HID page 0x07 usage `0x36`） |
| `KEY_PERIOD` | 0x37 | `PERIOD`（HID page 0x07 usage `0x37`） |
| `KEY_SLASH` | 0x38 | `SLASH`（HID page 0x07 usage `0x38`） |
| `KEY_CAPS_LOCK` | 0x39 | `CAPS LOCK`（HID page 0x07 usage `0x39`） |
| `KEY_F1` | 0x3A | `F1`（HID page 0x07 usage `0x3A`） |
| `KEY_F2` | 0x3B | `F2`（HID page 0x07 usage `0x3B`） |
| `KEY_F3` | 0x3C | `F3`（HID page 0x07 usage `0x3C`） |
| `KEY_F4` | 0x3D | `F4`（HID page 0x07 usage `0x3D`） |
| `KEY_F5` | 0x3E | `F5`（HID page 0x07 usage `0x3E`） |
| `KEY_F6` | 0x3F | `F6`（HID page 0x07 usage `0x3F`） |
| `KEY_F7` | 0x40 | `F7`（HID page 0x07 usage `0x40`） |
| `KEY_F8` | 0x41 | `F8`（HID page 0x07 usage `0x41`） |
| `KEY_F9` | 0x42 | `F9`（HID page 0x07 usage `0x42`） |
| `KEY_F10` | 0x43 | `F10`（HID page 0x07 usage `0x43`） |
| `KEY_F11` | 0x44 | `F11`（HID page 0x07 usage `0x44`） |
| `KEY_F12` | 0x45 | `F12`（HID page 0x07 usage `0x45`） |
| `KEY_PRINT_SCREEN` | 0x46 | `PRINT SCREEN`（HID page 0x07 usage `0x46`） |
| `KEY_SCROLL_LOCK` | 0x47 | `SCROLL LOCK`（HID page 0x07 usage `0x47`） |
| `KEY_PAUSE` | 0x48 | `PAUSE`（HID page 0x07 usage `0x48`） |
| `KEY_INSERT` | 0x49 | `INSERT`（HID page 0x07 usage `0x49`） |
| `KEY_HOME` | 0x4A | `HOME`（HID page 0x07 usage `0x4A`） |
| `KEY_PAGE_UP` | 0x4B | `PAGE UP`（HID page 0x07 usage `0x4B`） |
| `KEY_DELETE` | 0x4C | `DELETE`（HID page 0x07 usage `0x4C`） |
| `KEY_END` | 0x4D | `END`（HID page 0x07 usage `0x4D`） |
| `KEY_PAGE_DOWN` | 0x4E | `PAGE DOWN`（HID page 0x07 usage `0x4E`） |
| `KEY_RIGHT` | 0x4F | `RIGHT`（HID page 0x07 usage `0x4F`） |
| `KEY_LEFT` | 0x50 | `LEFT`（HID page 0x07 usage `0x50`） |
| `KEY_DOWN` | 0x51 | `DOWN`（HID page 0x07 usage `0x51`） |
| `KEY_UP` | 0x52 | `UP`（HID page 0x07 usage `0x52`） |
| `KEY_NUM_LOCK` | 0x53 | `NUM LOCK`（HID page 0x07 usage `0x53`） |
| `KEY_NUM_PAD_DIVIDE` | 0x54 | `NUM PAD DIVIDE`（HID page 0x07 usage `0x54`） |
| `KEY_NUM_PAD_MULTIPLY` | 0x55 | `NUM PAD MULTIPLY`（HID page 0x07 usage `0x55`） |
| `KEY_NUM_PAD_MINUS` | 0x56 | `NUM PAD MINUS`（HID page 0x07 usage `0x56`） |
| `KEY_NUM_PAD_PLUS` | 0x57 | `NUM PAD PLUS`（HID page 0x07 usage `0x57`） |
| `KEY_NUM_PAD_ENTER` | 0x58 | `NUM PAD ENTER`（HID page 0x07 usage `0x58`） |
| `KEY_NUM_PAD1` | 0x59 | `NUM PAD1`（HID page 0x07 usage `0x59`） |
| `KEY_NUM_PAD2` | 0x5A | `NUM PAD2`（HID page 0x07 usage `0x5A`） |
| `KEY_NUM_PAD3` | 0x5B | `NUM PAD3`（HID page 0x07 usage `0x5B`） |
| `KEY_NUM_PAD4` | 0x5C | `NUM PAD4`（HID page 0x07 usage `0x5C`） |
| `KEY_NUM_PAD5` | 0x5D | `NUM PAD5`（HID page 0x07 usage `0x5D`） |
| `KEY_NUM_PAD6` | 0x5E | `NUM PAD6`（HID page 0x07 usage `0x5E`） |
| `KEY_NUM_PAD7` | 0x5F | `NUM PAD7`（HID page 0x07 usage `0x5F`） |
| `KEY_NUM_PAD8` | 0x60 | `NUM PAD8`（HID page 0x07 usage `0x60`） |
| `KEY_NUM_PAD9` | 0x61 | `NUM PAD9`（HID page 0x07 usage `0x61`） |
| `KEY_NUM_PAD0` | 0x62 | `NUM PAD0`（HID page 0x07 usage `0x62`） |
| `KEY_NUM_PAD_DECIMAL` | 0x63 | `NUM PAD DECIMAL`（HID page 0x07 usage `0x63`） |
| `KEY_INTL_BACKSLASH` | 0x64 | `INTL BACKSLASH`（HID page 0x07 usage `0x64`） |
| `KEY_MENU` | 0x65 | `MENU`（HID page 0x07 usage `0x65`） |
| `KEY_POWER` | 0x66 | `POWER`（HID page 0x07 usage `0x66`） |
| `KEY_NUM_PAD_EQUAL` | 0x67 | `NUM PAD EQUAL`（HID page 0x07 usage `0x67`） |
| `KEY_F13` | 0x68 | `F13`（HID page 0x07 usage `0x68`） |
| `KEY_F14` | 0x69 | `F14`（HID page 0x07 usage `0x69`） |
| `KEY_F15` | 0x6A | `F15`（HID page 0x07 usage `0x6A`） |
| `KEY_F16` | 0x6B | `F16`（HID page 0x07 usage `0x6B`） |
| `KEY_F17` | 0x6C | `F17`（HID page 0x07 usage `0x6C`） |
| `KEY_F18` | 0x6D | `F18`（HID page 0x07 usage `0x6D`） |
| `KEY_F19` | 0x6E | `F19`（HID page 0x07 usage `0x6E`） |
| `KEY_F20` | 0x6F | `F20`（HID page 0x07 usage `0x6F`） |
| `KEY_F21` | 0x70 | `F21`（HID page 0x07 usage `0x70`） |
| `KEY_F22` | 0x71 | `F22`（HID page 0x07 usage `0x71`） |
| `KEY_F23` | 0x72 | `F23`（HID page 0x07 usage `0x72`） |
| `KEY_F24` | 0x73 | `F24`（HID page 0x07 usage `0x73`） |
| `KEY_LEFT_CTRL` | 0xE0 | `LEFT CTRL`（HID page 0x07 usage `0xE0`） |
| `KEY_LEFT_SHIFT` | 0xE1 | `LEFT SHIFT`（HID page 0x07 usage `0xE1`） |
| `KEY_LEFT_ALT` | 0xE2 | `LEFT ALT`（HID page 0x07 usage `0xE2`） |
| `KEY_LEFT_META` | 0xE3 | `LEFT META`（HID page 0x07 usage `0xE3`） |
| `KEY_RIGHT_CTRL` | 0xE4 | `RIGHT CTRL`（HID page 0x07 usage `0xE4`） |
| `KEY_RIGHT_SHIFT` | 0xE5 | `RIGHT SHIFT`（HID page 0x07 usage `0xE5`） |
| `KEY_RIGHT_ALT` | 0xE6 | `RIGHT ALT`（HID page 0x07 usage `0xE6`） |
| `KEY_RIGHT_META` | 0xE7 | `RIGHT META`（HID page 0x07 usage `0xE7`） |

## 退出状态编码（`snake-user-abi::status`）

`SYS_WAIT` 写出 `i32` 状态；不使用 POSIX 的 `WIFEXITED` 位打包，而按严格数值区间分类（不用掩码模糊匹配）：`decode(status)` 返回 `status::ExitStatus` 枚举（`Exited(u8)` / `Killed` / `Faulted(u8)` / `Other(i32)`），所有 `is_*` 与 `*_code`/`fault_vector` 辅助函数都基于 `decode`，三类互不重叠：

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `EXIT_KILLED` | 0x100 | 被 `SYS_KILL` 终止 |
| `EXIT_FAULTED` | 0x200 | 被 CPU 异常终止（低字节为异常向量） |
| `STOPPED` | 0x300 | 仅 try_wait 暂停通知，不是退出码 |
| `SIGINT` | 2 | 中断 |
| `SIGKILL` | 9 | 强制终止 |
| `SIGTERM` | 15 | 终止 |
| `SIGCONT` | 18 | 继续 |
| `SIGSTOP` | 19 | 暂停 |
| `SIGTSTP` | 20 | 终端暂停 |
| `EXIT_KIND_MASK` | 0x300 | 选择状态种类的位 |
| `EXIT_CODE_MASK` | 0xFF | 低字节：退出码或异常向量 |

| 状态范围 | `decode` 结果 | 含义 | 构造/查询辅助 |
| --- | --- | --- | --- |
| `0x00..=0xFF` | `Exited(code)` | 正常退出，低 8 位为退出码 | `status::exited(code)` / `is_exited` / `exit_code` |
| `0x100`（仅此值） | `Killed` | 被 `SYS_KILL` 终止（`0x101` 等为 `Other`） | `status::killed()` / `is_killed` |
| `0x200..=0x21F` | `Faulted(vector)` | CPU 异常终止，向量 `0..=31`（如 0=#DE、6=#UD、13=#GP、14=#PF） | `status::faulted(vector)` / `is_faulted` / `fault_vector` |
| 其它（含负数、`0x101..=0x1FF`、`>= 0x220`） | `Other(raw)` | 非标准/保留状态，`is_exited`/`is_killed`/`is_faulted` 均为 `false` | `decode` |

`status::faulted(vector)` 要求 `vector <= 31`，否则 panic（宿主测试与内核编码处保证）；它只会产生 `0x200..=0x21F`。`EXIT_KIND_MASK`/`EXIT_CODE_MASK` 仅供位操作参考，不用于分类判定。

## 错误码（`snake-user-abi::errno`）

系统调用返回 `-(errno)` 作为负的 `i64`；`0` 或正数为成功。数值沿用传统 POSIX 编号，集合包含内核实际会产生或明确保留的错误码（保留项在表中注明）；**新增错误码不算破坏性变更，改值算**。路径规则到错误码的映射：空/相对/嵌入 NUL → `EINVAL`；组件超 `MAX_NAME` 或总长超 `MAX_PATH` → `ENAMETOOLONG`（`SYS_EXEC` 沿用 `EINVAL`）；不存在 → `ENOENT`；`SYS_OPEN` 打开目录 → `EISDIR`；只读 FAT32 挂载写/创建/删除 → `EROFS`；ramfs 单文件超限 → `EFBIG`、总容量或文件数超限 → `ENOSPC`。

原始返回值转换规则（`errno.rs`，Linux 风格 `-MAX_ERRNO` 约定，私有上限 `4095`）：

- `is_error(raw)` 仅在 `-4095 <= raw <= -1` 时为 `true`；`0` 与正数为成功，`raw < -4095`（含 `i64::MIN`）不算合法内核 errno 返回。
- `error_of(raw)` 仅在 `-4095..=-1` 区间返回 `Some(-raw)`，其余返回 `None`；内部先做区间判定再取负，不会溢出或在 `i32` 截断（如 `-0x1_0000_0001` 返回 `None` 而不是截断成 1）。
- `check(raw)`：`raw >= 0` 返回 `Ok(raw as u64)`；`-4095..=-1` 返回 `Err(error_of(raw))`；其余负值（越界负数或 `i64::MIN`）统一兜底为 `Err(EIO)`，不 panic。

| 常量 | 值 | 说明 |
| --- | --- | --- |
| `EPERM` | 1 | 操作不允许（如 `kill(1)`） |
| `ENOENT` | 2 | 路径不存在 |
| `ESRCH` | 3 | 进程不存在或已回收 |
| `EINTR` | 4 | 等待被信号打断 |
| `EIO` | 5 | I/O 错误 |
| `E2BIG` | 7 | `exec` 的 argv 超过 `MAX_ARGS` 或 `MAX_ARG_BYTES` |
| `ENOEXEC` | 8 | 坏的或不支持的 ELF 映像 |
| `EBADF` | 9 | 无效文件描述符 |
| `ECHILD` | 10 | 无子进程或目标不是直接子进程 |
| `EAGAIN` | 11 | 非阻塞（`O_NONBLOCK`）操作会阻塞：`/dev/console`、`/dev/input`、管道空读，或管道写满时的写 |
| `ENOMEM` | 12 | 内存不足（如 VMA/页表/进程槽/内核缓冲元数据分配失败；`brk`/`mmap` 缺页物理内存耗尽见 `syscalls.md` 的终止语义） |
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

- 当前布局无隐式 padding。守卫核对大小、对齐和各字段偏移，`PipeFds` 为别名，仅核对大小和字段连续性。
- `Stat`、`TtySize`、`PipeFds`、`InputEvent` 由内核完整写出，不读取旧内容。
- `PollFd` 拷入后只解析 `fd` 和 `events`，等待结束仅写回 2 字节 `revents`。
- 将来若引入 padding，输出前整体清零再填字段，输入时忽略填充字节。
