# SnakeOS-rs 用户态 ABI 评审（阶段 7.0）

> 评审基线：`HEAD d664097`（`docs: pin down stage 7e ramfs (/tmp) layout, limits and disk fallback`）
> 评审范围：`src/user-abi`（`layout`/`syscall`/`errno`/`types`）、`src/user` 骨架与 `user.ld`、`tools/mkuser.py`、`docs/DESIGN.md` §5.7（C-MEM-5、C-PROC-1/2、C-SYS-1/2、C-USER-1、C-IO-1、C-IPC-1）与 §6/§7、`docs/ROADMAP.md` 阶段 7（7.0–7g）、`scripts/check_fixtures.py` / `scripts/check.ps1` / `scripts/lib/check-lint.ps1`、`README.md` 相关条目。
> 方法：逐条对照契约承诺与 ABI crate 的符号/常量/测试；核对内核现有 VFS 路径、输入事件、调度与构建配置；实际运行 `cargo test -p snake-user-abi`（11 passed）；复算 `layout.rs` 栈区间；全仓检索契约引用但未定义的符号（`RAMFS_*`、`ENOEXEC`、`O_CLOEXEC` 等）。
> 级别：**P0** 进入下一实现步骤前必须修（契约自相矛盾或直接阻塞 7a/7b/7c）；**P1** 对应步骤（7c–7f）落地前必须补；**P2** 加固与文档一致性。

## 总评

用户态约定（阶段 7.0）的**框架方向是对的**：先立契约（`DESIGN.md` §5.7）→ 抽唯一 ABI crate `snake-user-abi`（`#![forbid(unsafe_code)]`、无依赖、编译期断言 + 宿主单测）→ 用 `src/user` 骨架 + `mkuser.py` 占位 ELF 打通构建/放盘链路，并接入 `check.ps1`/clippy/rustfmt，再按 7a–7g 分步落地。这延续了项目“明约、自证”的方法论。

但作为一份**声称已定稿的 7.0 契约**，它目前是“常量 + 骨架”完成了一半，离“可据以实现 7b–7f”还有明显距离。主要问题不是写得乱，而是四类：

1. **契约承诺了 ABI crate 里不存在的东西**（`ENOEXEC`、`RAMFS_*`、`fsync`/`unlink`、`O_CLOEXEC`、`/dev/input` 事件结构、`auxv` 布局）；
2. **syscall 表不足以支撑已承诺的 shell/管道/ramfs 场景**（缺 `dup2`、`lseek`、目录枚举、时间查询、`fsync`/`unlink`）；
3. **语义空白**（wait/exit 状态编码、短读短写、brk/mmap 边界、TTY 行规程、路径到 errno 映射、PID 复用、用户页清零）；
4. **测试并不真正锁死 ABI 值**，且“唯一来源”没有守卫（内核尚未依赖 `snake-user-abi`，`MAX_PATH` 与 VFS 的 `MAX_PATH_LEN` 已经打架）。

一句话结论：**方向与工程纪律很好，但 7.0 的“约定”只完成了常量与骨架这一半；真正的 ABI 契约（错误码覆盖、syscall 表面、语义、防漂移测试）需要在进 7a 前补齐，否则 7b–7f 会被迫在实现时临时发明约定。**

## 做得好的地方

- **单一来源骨架正确**：`layout`/`syscall`/`errno`/`types` 四模块边界清楚；`Errno`、`SyscallArgs`、`syscall_name` 兼顾内核日志与用户诊断；用户 crate 只依赖 `libc` → `user-abi`，层次干净。
- **构建链路交叉校验有想法**：`scripts/check_fixtures.py` 校验 `layout.rs` ↔ `mkuser.py` 的 `USER_BASE`/`PAGE_SIZE`，并校验占位 ELF 头/`PT_LOAD`（R-X、entry 在段内）与数据盘 `/BIN/HELLO.ELF` 字节一致；`stub_elf()` 的 `p_offset`/`p_vaddr` 同余、映射关系正确。
- **布局取舍合理**：用户区压在 PML4[0] 的低 2 GiB，brk / mmap / stack 分区 + guard 页 + 非 PIE `ET_EXEC`，让 7a/7d 的实现难度可控；`src/user` 独立 workspace、`user.ld` 分 R-X/RW- 两段符合 W^X。
- **文档纪律仍在**：契约编号、状态分级、7a–7g 完成标准、7e 的 ramfs 细节补充（`d664097`）说明这套流程在运转；`check.ps1` 已接入 `cargo test -p snake-user-abi`（`scripts/check.ps1:177-178`），`src/user` 已纳入 rustfmt 目录（`scripts/lib/check-lint.ps1:64`）。

## 问题索引

| 编号 | 问题 | 级别 |
| --- | --- | --- |
| A-1 | 契约要求的 `ENOEXEC` 等错误码不在 `errno.rs` | P1 |
| A-2 | 契约引用的 `RAMFS_*`、`fsync`/`flush`、`unlink` 无定义 | P1 |
| A-3 | `kill(pid, sig)` 与 `SYS_KILL(pid)` 签名冲突 | P1 |
| A-4 | syscall 表缺 `dup2`/`lseek`/目录枚举/时间查询，7f 管道与 shell 不可实现 | P0 |
| A-5 | `C-PROC-1` 要求 `CLOEXEC`，ABI 无 `O_CLOEXEC` | P1 |
| A-6 | `Stat.mode` 语义空白；无 `fstat` | P2 |
| A-7 | `/dev/input` 没有 `#[repr(C)]` 事件结构 | P1 |
| A-8 | 初始栈 `argc/argv/envp/auxv` 布局未在 ABI 定义 | P0 |
| A-9 | 路径约定自相矛盾：`MAX_PATH=256` vs VFS `MAX_PATH_LEN=1024`；NUL 结尾 vs `path_len` | P0 |
| A-10 | `C-USER-1` 段范围 `[USER_BASE, USER_LIMIT)` 比 `layout.rs` 的 `[USER_BASE, USER_BRK_LIMIT)` 宽 | P0 |
| B-1 | `wait`/`exit` 状态编码、`kill` 的 wait 状态、孤儿重挂、init 语义未定义 | P0 |
| B-2 | PID 类型/符号性/复用未定义 | P1 |
| B-3 | 短读短写、跨页缓冲区、`len==0` 语义未定义 | P1 |
| B-4 | `brk`/`mmap`/`munmap` 边界与失败语义未定义 | P1 |
| B-5 | 新映射用户页清零未写进契约 | P0 |
| B-6 | `/dev/console` TTY 行规程与 `/dev/input` 阻塞语义空白 | P1 |
| B-7 | 用户态是否被 timer 抢占未写明 | P1 |
| B-8 | `copy_from_user` 嵌套指针（`exec` 的 argv）与总字节上限未定义 | P1 |
| B-9 | `C-PROC-2` 把 `[proc]` 自由日志当契约，缺 `proc.*` report key | P2 |
| C-1 | `layout.rs` 顶部 ASCII 栈图算错（差 4 KiB，60 KiB ≠ 64 KiB） | P1 |
| C-2 | `README.md` 未同步 7.0，仍写“无用户态、ring 0” | P1 |
| C-3 | `user.ld` 的 `0x400000` 无守卫 | P1 |
| C-4 | `mkuser.py --build` 只验证“编得过”，不校验产物 ELF | P1 |
| C-5 | `src/user` 缺 `.cargo/config.toml`，直接 `cargo build` 会继承内核链接参数 | P1 |
| C-6 | 无 `USER_ABI_VERSION` 常量 | P2 |
| C-7 | 措辞/参数顺序/fd 符号扩展/ioctl 未知请求/`sleep_ms` 边界等小问题 | P2 |
| C-8 | `C-IO-1` 与 `C-FS-1` 对只读策略的适用范围未对齐；8.3 大小写映射未写 | P2 |
| D-1 | 11 个宿主单测几乎不锁字面值，ABI 值漂移测试仍全绿 | P1 |
| D-2 | “唯一来源”无守卫：内核未依赖 `snake-user-abi`，无裸常量检查 | P1 |
| D-3 | `src/user` 不在 clippy 范围（已声明，可接受）；构建产物 ELF 无结构断言 | P2 |

---

## A. 契约 ↔ ABI crate 一致性 / 缺口

### A-1 契约要求的错误码不在 `errno.rs`（P1）

- **证据**：`docs/DESIGN.md:420`（C-USER-1）明确坏 ELF 返回 `ENOEXEC`/`EINVAL`；`DESIGN.md:412`（C-SYS-2）规定“新增错误码须先入 ABI crate 再在内核使用”。但 `src/user-abi/src/errno.rs:12-58` 没有 `ENOEXEC(8)`。同类缺口：`E2BIG(7)`（`exec` argv 超 `MAX_ARGS`）、`ESRCH(3)`（`kill` 目标不存在，`DESIGN.md:436` 只说“7b 按需增补”）、`EFBIG(27)`（FAT32 单文件 ≤ 4 GiB−1）、`EROFS(30)`（`DESIGN.md:428` 自己提到“可在 7e 增补”）、`ENOTTY(25)`/`ENOTSUP(95)`（ioctl 非 TTY / 未知 request）。
- **影响**：7b/7c/7d 实现时会先在核心里写数字或临时加常量，破坏“错误码唯一来源”，也违反 C-SYS-2 的顺序约束；回归无法断言 `ENOEXEC`。
- **建议**：在进 7b 前一次性补齐上述 errno（POSIX 数值），并把 `C-IPC-1` 的“按需增补”改为“已入 ABI crate 的 `ESRCH`”。

### A-2 契约引用的 `RAMFS_*`、`fsync`/`flush`、`unlink` 无定义（P1）

- **证据**：`DESIGN.md:427`（C-IO-1）写“强制总容量、单文件与文件数上限（`RAMFS_*` 常量）”、“`fsync`/`flush` 为空操作成功”、“`unlink` 打开中的文件延迟到最后一次 `close` 释放”；全仓检索 `RAMFS_` 仅命中 `DESIGN.md:427`，`src/user-abi` 无定义；`src/user-abi/src/syscall.rs:18-58` 无 `SYS_FSYNC`、`SYS_UNLINK`、`SYS_MKDIR`。`ROADMAP.md:316` 声称 7e“布局、上限已钉死”，实际数值没有落在任何代码里。
- **影响**：7e 的 ramfs 上限、失败语义（`ENOSPC`）和“可写 `/tmp`”验收没有可引用的常量与调用入口；`C-IO-1` 的承诺不可测试。
- **建议**：把 `RAMFS_TOTAL_BYTES`/`RAMFS_MAX_FILE_BYTES`/`RAMFS_MAX_FILES` 落进 `snake-user-abi::layout`（或明确的 ramfs 配置模块）并加编译期断言；syscall 表补 `SYS_FSYNC`、`SYS_UNLINK`（以及若需要创建目录的 `SYS_MKDIR`），或把契约改为 7e 实际提供的子集。

### A-3 `kill(pid, sig)` 与 `SYS_KILL(pid)` 签名冲突（P1）

- **证据**：`DESIGN.md:435`（C-IPC-1）写 `kill(pid, sig)`；`src/user-abi/src/syscall.rs:50-51` 是 `SYS_KILL(pid)` 单参，注释“Terminate another process”。
- **影响**：7b/7f 实现与用户库封装必然二选一，测试与文档对不上。
- **建议**：二选一并同步：要么 `SYS_KILL(pid, sig)`（`sig` 仅接受 0/固定值，其余 `EINVAL`），要么把 `DESIGN.md:435`、`ROADMAP.md:326` 改为 `kill(pid)`。推荐前者，给未来留出兼容位。

### A-4 syscall 表缺关键调用，7f 管道与 shell 不可实现（P0）

- **证据**：`syscall.rs:18-58` 共 18 个号（yield/exit/getpid/sleep_ms/write/read/open/close/stat/brk/mmap/munmap/fork/exec/wait/kill/pipe/ioctl）。没有：
  - `dup`/`dup2`：`pipe()` 返回的两个 fd 无法重定向到 0/1，`ROADMAP.md:325-326` 的“管道连接两个用户程序”“shell 管道”不可实现；
  - `lseek`/`seek`：文件只能顺序读，`snake`/`sh` 无法回读或定位；
  - 目录枚举（`getdents` 或等价）：`/BIN` 列表不可得（若 7f 明确不做 `ls` 可暂缓，但应写进契约）；
  - 时间查询（`time`/`clock_gettime`）：只有 `sleep_ms`，用户态拿不到墙钟/单调时钟，`Stat.mtime` 对用户无意义，游戏帧计时只能忙等或固定 sleep；
  - `fsync`/`unlink`（见 A-2）。
- **影响**：`C-IPC-1` 与 7f 完成标准在现有 ABI 下无法达成；7c 一旦“定表”，补号就是 ABI 变更。
- **建议**：在 7c 定表前补 `SYS_DUP2`、`SYS_LSEEK`、`SYS_CLOCK_GETTIME`（或 `SYS_TIME_MS`）、`SYS_FSYNC`、`SYS_UNLINK`；目录枚举在 7f 前决定“做 `getdents`”或“契约声明 shell 不做目录列表”。

### A-5 `C-PROC-1` 要求 `CLOEXEC`，ABI 无 `O_CLOEXEC`（P1）

- **证据**：`DESIGN.md:387`“`exec` … 按 `CLOEXEC` 处理旧 FD”；`src/user-abi/src/types.rs:6-19` 只有 `O_RDONLY/WRONLY/RDWR/ACCMODE/CREATE/TRUNC/APPEND`，没有 `O_CLOEXEC`；也没有 `fcntl`。
- **影响**：`exec` 无法按契约处理 FD；要么实现时发明私有 flag，要么 `C-PROC-1` 的 `CLOEXEC` 承诺落空。
- **建议**：在 `types.rs` 增加 `O_CLOEXEC: u32 = 1 << 11`（不与现有位冲突），并写明 `exec` 关闭带该标志的 FD；若不打算支持，删掉 `DESIGN.md:387` 的 `CLOEXEC` 表述。

### A-6 `Stat.mode` 语义空白；无 `fstat`（P2）

- **证据**：`types.rs:48-58` 注释“`mode` carries permission bits”；`DESIGN.md:427` 声明“无 uid/权限模型”；`open` 没有 mode 参数，`SYS_STAT` 只有按路径版本，无 `fstat(fd)`。
- **影响**：内核该往 `mode` 填什么（0？固定 0o644/0o755？）无定义，测试无法断言；拿不到 fd 的 `Stat`。
- **建议**：要么定义固定值（如 `FT_DIR` → `0o755`、其余 `0o644`，FAT32 同样套用），要么删除 `mode` 字段（趁 ABI 未发布）；同时考虑加 `SYS_FSTAT(fd, *mut Stat)`，或明确 7e 不需要。

### A-7 `/dev/input` 没有 ABI 事件结构（P1）

- **证据**：`DESIGN.md:427` 承诺 `/dev/input`（统一输入事件）；`types.rs` 只有 `Stat`/`TtySize`/`PipeFds`。内核 `src/kernel/src/input/mod.rs:280-315` 的 `KeyEvent`/`MouseEvent`/`AbsPointerEvent`/`InputEvent` 是 Rust `enum`，无 `#[repr(C)]`、无稳定 tag、无固定字节布局。
- **影响**：用户态读 `/dev/input` 得到的字节流无契约，7e 只能在实现时临时定义，违反“唯一来源”。
- **建议**：在 `types.rs` 定义 `#[repr(C)]` 的 `InputEvent`（如 `kind: u32` + `code: u32` + `value: i32` + `source: u32`，或 `tag + union`）与 `EV_KEY`/`EV_REL`/`EV_ABS`/`SRC_PS2`/`SRC_USB` 常量，编译期断言大小/对齐；内核 `input` 层只做转换。

### A-8 初始栈 `argc/argv/envp/auxv` 布局未定义（P0）

- **证据**：`DESIGN.md:419`（C-USER-1）承诺初始 RSP 指向 `argc/argv/envp/auxv` 布局；`ROADMAP.md:308` 同样；`syscall.rs:45-47` 的 `SYS_EXEC(path, path_len, argv, argc)` 未说明 `argv` 的指针形态；`layout.rs:71-72` 的 `MAX_ARGS` 注释“including the trailing NULL slot the kernel adds”。全仓无 `AT_*` 常量、无 argv 字符串编码约定、无 envp 是否恒 NULL 的说明、无 argv 总字节上限。
- **影响**：7b 的 `exec`、7c 的 `SYS_EXEC`、7d 的加载器与 `libc` 的 `_start` 四边各写一份理解，必然对不齐；`auxv` 目前是空承诺。
- **建议**：在 `layout.rs`（或新模块 `start.rs`）定义并文档化：RSP 处 `argc: u64`、`argv[0..argc]`、NULL、envp（约定为单个 NULL）、auxv（至少 `AT_NULL=0` 结束；若需要则定义 `AT_PAGESZ=6`、`AT_ENTRY=9`）；argv 字符串为 NUL 结尾、`argv[argc] == NULL` 由内核写入；`argv` 参数类型为 `*const *const u8`（用户指针）；新增 `MAX_ARG_BYTES` 总量上限并规定超限 `E2BIG`；同时收敛 `SYS_EXEC` 签名：要么保留 `(path, path_len, argv, argc)` 但写明 `argc` 必须等于尾 NULL 前的项数、内核自行写入 `argv[argc] = NULL`，要么改为 `(path, path_len, argv)` 由内核计数（二选一并写入 ABI）。

### A-9 路径约定自相矛盾：`MAX_PATH=256` vs VFS `1024`（P0）

- **证据**：
  - `layout.rs:68-69`：`MAX_PATH = 256`，注释“excluding the NUL terminator”，暗示 NUL 结尾字符串；但 `syscall.rs:30/34/45` 的 `open/stat/exec` 都显式传 `path_len`（长度定界），NUL 是否必需、`path_len` 是否含 NUL 未定义。
  - 内核 VFS `src/logic/src/path.rs:9`：`MAX_PATH_LEN = 1024`，`MAX_COMPONENT_LEN = 255`，`normalize()` 会折叠 `//`、丢弃 `.`、解析 `..`（根处钳制）、拒绝空/相对/NUL/超长/组件超长。ABI 侧对这些规则只字未提。
  - `PathError::{Empty,NotAbsolute,TooLong,Nul,ComponentTooLong}` 到 errno 的映射未定义（`EINVAL`？`ENOENT`？`ENAMETOOLONG`？）。
- **影响**：用户按 ABI 最多传 256 字节，内核 VFS 接受 1024 字节；或者内核在 syscall 层截断到 256 而 VFS 另有 1024——两套上限必然漂移。`open` 的路径含 `..`、NUL、相对路径时返回什么错误码，7c 只能临时决定，回归无法锁定。
- **建议**：让 `snake-logic::path` 直接复用 `snake_user_abi::layout::MAX_PATH`（或反向统一为 1024 并同步 `layout.rs`），只留一个常量；在 `syscall.rs` 明确路径是“长度定界、不要求 NUL，`path_len` 不含结尾 NUL、`0 < path_len <= MAX_PATH`”；给出路径规则→errno 映射表（空/相对/NUL/组件超长 → `EINVAL`，总长超限 → `ENAMETOOLONG`，不存在 → `ENOENT`）。

### A-10 `C-USER-1` 段范围比 `layout.rs` 宽（P0）

- **证据**：`DESIGN.md:419` 写“入口与段 VMA 落在 `[USER_BASE, USER_LIMIT)`”；`layout.rs:25-27` 写“ELF loader (`7d`) rejects images that would leave the `[USER_BASE, USER_BRK_LIMIT)` window”。
- **影响**：按契约字面，加载器可以接受落在 mmap 窗口甚至栈窗口的 `PT_LOAD`；按 `layout.rs` 则应拒绝。7d 实现与 selftest 会各按一边写。
- **建议**：`C-USER-1` 收紧为 `[USER_BASE, USER_BRK_LIMIT)`（映像 + BSS + 初始 brk 都不得越过 `USER_BRK_LIMIT`），并补一句“任意一页不得同时具有 `PF_W` 与 `PF_X`（按页合并权限后检查，防止两个 `PT_LOAD` 共享一页绕过）”。

---

## B. 语义空白（7b–7f 实现前必须钉死）

### B-1 `wait`/`exit` 状态编码、`kill` 状态、孤儿重挂、init 语义（P0）

- **证据**：`syscall.rs:48` `SYS_WAIT(pid, *mut i32) -> pid`；`syscall.rs:20` `SYS_EXIT(code)`；`DESIGN.md:435` `wait(pid, &status)` 阻塞等待子进程退出并回收；`DESIGN.md:396` 无法修复的用户异常“当前进程以非零状态退出，`wait` 返回该状态”。未定义：
  - `status` 是裸退出码还是 POSIX 编码（`code << 8`、信号位）？
  - 被 `kill` 终止的进程，`wait` 返回什么状态？如何与正常 `exit(n)` 区分？
  - `pid` 允许 `-1`（任一子进程）/`0` 吗？传非子进程 pid 返回 `ECHILD` 还是 `EINVAL`？`status` 指针可以为 NULL 吗？
  - 父进程先退出时孤儿是否重挂到 PID 1？`src/user/init/src/main.rs:5-6` 注释写“spawns `sh`, reaps orphans”，但 `DESIGN.md` §5.7 与 `ROADMAP.md:290-296`（7b）均未写重挂规则；init 自己退出会怎样（内核 panic / 停机 / 重启）？
- **影响**：`sh` 无法判断子进程是崩溃、被杀还是正常退出；`init` 的“reaps orphans”没有契约依据；7b 的 `process` selftest 没有可断言的语义。
- **建议**：在 `syscall.rs` 与 `DESIGN.md` C-PROC-1/2、C-IPC-1 写明：`status` 为 `i32` 裸退出码（`SYS_EXIT` 取低 8 位）；`kill` 终止的进程 `wait` 返回约定值（如 `128 + 9` 或专用负值）并定义 `WIFEXITED`/`WEXITSTATUS` 辅助函数（放 ABI crate）；`pid == -1` 等待任一子进程、其余 `pid` 必须为直接子进程否则 `ECHILD`；`status == NULL` 允许；孤儿重挂到 PID 1；init 退出由内核 `fatal` 或停机（二选一并写入契约）。

### B-2 PID 类型、符号性与复用（P1）

- **证据**：`layout.rs:77-78` `MAX_PROCS = 32`；`syscall.rs:22-23` `SYS_GETPID() -> pid`、`:48` `SYS_WAIT(pid, ...)`、`:50` `SYS_KILL(pid)`；`types.rs:83` `PipeFds = [i32; 2]`，而 syscall 参数是 `u64`。
- **影响**：`wait(-1)` 需要 `pid` 是有符号；若用槽位下标当 PID，回收后复用会让 `wait(pid)` 等到新进程；fd 从 `i32` 传给 `u64` 参数时符号扩展/零扩展未定义。
- **建议**：定义 PID 为单调递增 `u32`（或带 generation 的槽位索引），`pid` 参数按 `i64` 解释（允许 -1）；fd 统一为 `i32` 并按符号扩展传参，或统一为 `u32` 并在 `PipeFds` 用 `[u32; 2]`。

### B-3 短读短写、跨页缓冲区、`len==0`（P1）

- **证据**：`syscall.rs:26-29` 只有一行注释；`DESIGN.md:435` 只说 pipe“阻塞读写”；无任何短读/短写/部分完成说明。
- **影响**：`write(fd, buf, 8192)` 到容量 4096 的 pipe：是阻塞到全部写完（单进程无读者时死锁）还是返回部分写？缓冲区跨未映射页时是已写字节数还是 `EFAULT`？`read` 在 console/pipe/file 上是否保证读满 `len`？这些直接决定 `sh`/`snake` 的读写循环写法。
- **建议**：写明“`read`/`write` 可短读/短写，返回实际字节数；pipe 写超过 `PIPE_CAPACITY` 时按可用容量部分写（或阻塞直到全部写完，二选一明确）；缓冲区跨入非法页时已完成的字节数优先返回，未开始即非法返回 `EFAULT`；`len == 0` 返回 0；`read` 对 `/dev/null` 返回 0（EOF）”。

### B-4 `brk`/`mmap`/`munmap` 边界（P1）

- **证据**：`syscall.rs:36-42` 仅一行注释；`layout.rs:9-23` 只有区域划分。
- **影响**：7c 实现与 7d/7e 用户程序对边界行为理解不一致。
- **建议**：明确：`brk(0)` 查询；`brk` 低于初始 brk 或超 `USER_BRK_LIMIT` 时返回当前 brk（不报错）还是 `ENOMEM`；`brk` 收缩是否立即释放页；`mmap` 仅支持匿名（无 fd 参数，未带 `MAP_ANONYMOUS` 时 `EINVAL` 或忽略）；`len == 0` → `EINVAL`；`len`/`addr` 非页对齐向上取整；`MAP_FIXED` 覆盖已有映射的规则；`munmap` 部分解除/未映射区间返回 0 还是 `EINVAL`；`MAP_SHARED|MAP_ANONYMOUS` 在 `fork` 后共享、`MAP_PRIVATE` COW。

### B-5 新映射用户页清零未写进契约（P0）

- **证据**：`DESIGN.md` C-MEM-3（清零契约）覆盖堆新段、帧缓冲后缓冲、栈；§5.7 的 C-MEM-5/C-USER-1 只写隔离与 W^X，没有“新映射用户页必须清零”。
- **影响**：`brk`/`mmap`/栈/`exec` 新映像页若复用未清零物理页，会把内核或上一进程数据泄露给用户态，属于安全缺陷；且现有“清零契约”没有覆盖到用户页，评审时容易漏。
- **建议**：在 `C-MEM-5` 或 `C-USER-1` 增加一条：“所有新映射到用户地址空间的页（ELF 的 BSS、brk 增长、mmap、用户栈）在用户可访问前必须清零，不得泄露内核或其他进程数据；COW 复制页同理”。7a selftest 增加“未初始化用户页读出为 0”断言。

### B-6 TTY 行规程与 `/dev/input` 阻塞语义（P1）

- **证据**：`DESIGN.md:427` 只写 `/dev/console`（TTY 读写 + `IOCTL_TTY_GETSIZE`）、`/dev/input`（统一输入事件）、`/dev/null`；`types.rs:67` 只有 `IOCTL_TTY_GETSIZE`。
- **影响**：`sh` 在 ring 3 怎么读命令行（原始字节还是行规程？回显由内核还是 shell 做？Ctrl-C 是否产生中断？）完全未定；`snake` 读 `/dev/input` 是阻塞还是 `EAGAIN`、一次返回几个事件未定。这是 7e 的验收面，却没有任何契约条文。
- **建议**：在 C-IO-1 补一小节：`/dev/console` 读返回原始输入字节（不回显、不做行编辑，由 `sh` 自行处理；或采用行规程并写明回显/退格/Ctrl-D/Ctrl-C 行为），无输入时阻塞；`/dev/input` 读返回整数个 `InputEvent`、无事件时阻塞或返回 `EAGAIN`（若引入 `O_NONBLOCK` 则一并定义）；`/dev/null` 读返回 0、写丢弃；`IOCTL_TTY_GETSIZE` 对非 console fd 返回 `EINVAL`（或 `ENOTTY`）。

### B-7 用户态是否被 timer 抢占未写明（P1）

- **证据**：`syscall.rs:18-19` `SYS_YIELD` 写“Cooperative yield”；`ROADMAP.md:296` 7b 完成标准写“多进程并发抢占运行”；`DESIGN.md:395` 只讲缺页修复。
- **影响**：用户程序若按“只有 `SYS_YIELD` 才切换”来写循环，会在抢占式内核下出现意外竞态；反之若内核不抢占用户态，7b 的“并发抢占”无法成立。
- **建议**：在 C-PROC-1 或 C-SYS-1 写明：timer tick 是否在 ring 3 触发调度（结论应是“是”），`SYS_YIELD` 只是主动让出；`SYS_SLEEP_MS` 的唤醒精度与最大时长。

### B-8 `copy_from_user` 嵌套指针与 argv 总字节上限（P1）

- **证据**：`DESIGN.md:403`（C-SYS-1）“所有用户指针参数经 `copy_from_user`/`copy_to_user` 校验”；`syscall.rs:45-47` `SYS_EXEC(..., argv, argc)`。
- **影响**：`argv` 是二级指针（用户指针数组 → 用户字符串），只校验外层会留下任意读/越界风险；`MAX_ARGS` 只限制条数，不限制总字节，恶意程序可让内核拷贝任意大字符串。
- **建议**：契约写明“嵌套指针逐级校验（先读指针数组，再逐个字符串），任何一级非法返回 `EFAULT`；argv 总字节 ≤ `MAX_ARG_BYTES`，超限返回 `E2BIG`”；`SYS_EXEC` 的 `argv` 类型与布局引用 A-8 的定义。

### B-9 `C-PROC-2` 把 `[proc]` 自由日志当契约（P2）

- **证据**：`DESIGN.md:395` 写“记录原因（`[proc] ... killed by ...`）”；`DESIGN.md:324-330`（C-TEST-1）规定只有 `[report] key=value` 是回归契约，`[kernel]`/自由文本可改。
- **影响**：回归若断言 `[proc]` 文案，会与 C-TEST-1 冲突；若不断言，又无法验证“只杀当前进程并记录原因”。
- **建议**：定义 `proc.killed`/`proc.exit`/`proc.fault` 等 `proc.*` report key（含 pid、原因枚举、退出码），`[proc]` 行仅作展示。

---

## C. 细节错误与文档漂移

### C-1 `layout.rs` 顶部 ASCII 栈图算错（P1）

- **证据**：`src/user-abi/src/layout.rs:17-20` 图写 `0x7FFE_F000 USER_STACK_GUARD_PAGE`、`0x7FFF_0000 USER_STACK_BASE`；但代码 `:44-58`：`USER_STACK_TOP = 0x7FFF_F000`、`USER_STACK_SIZE = 64 KiB` ⇒ `USER_STACK_BASE = 0x7FFE_F000`、`USER_STACK_GUARD_BASE = 0x7FFE_E000`。图里的区间 `0x7FFF_F000 − 0x7FFF_0000 = 0xF000 = 60 KiB`，不是 64 KiB；guard 页位置也高了一页。
- **影响**：常量与编译期断言是对的，但读文档的人（或后续 7d 实现者）会按图算错栈底与 guard 位置，导致栈映射/缺页判断偏移 4 KiB。
- **建议**：把图改为 `0x7FFE_E000` guard、`0x7FFE_F000` stack base、`0x7FFF_F000` stack top；补一条测试锁定 `USER_STACK_BASE == 0x7FFE_F000`、`USER_STACK_GUARD_BASE == 0x7FFE_E000`。

### C-2 `README.md` 未同步 7.0（P1）

- **证据**：`README.md:193` 仍写“单核、ring 0，无 SMP、用户态、系统调用与 POSIX 兼容层”；`README.md:202` 写“P0–P3 共 29 条已全部收口；之后进入用户态与系统调用阶段”；“已验证”一节（约 `README.md:186-188`）clippy 覆盖列表没有 `snake-user-abi`、rustfmt 仍写“15 个文件”；全文无 `snake-user-abi`/`mkuser.py`/`/BIN` 入口。而 `DESIGN.md:14`（G1）已改为“内核 ring 0 + 用户 ring 3（阶段 7 起）”，7.0 已完成。
- **影响**：README 与 DESIGN 对“是否已有用户态约定”表述矛盾，新读者会得到错误边界；ROADMAP 自己要求“每阶段 README 同步”，7.0 漏做。
- **建议**：更新 README：边界改为“当前实现仍为单核 ring 0；用户态按 DESIGN §5.7 自阶段 7 起纳入，7.0 已落地共享 ABI crate 与用户程序骨架，7a 起进入 ring 3 实现”；“已验证”补 `snake-user-abi` 宿主单测、`mkuser.py --build`、`src/user` rustfmt、fixtures 用户程序校验；补一节“用户程序构建（`tools/mkuser.py`、`src/user`、`/BIN/*.ELF`）”。

### C-3 `user.ld` 的 `0x400000` 无守卫（P1）

- **证据**：`src/user/user.ld:19` `. = 0x400000;`；`scripts/check_fixtures.py:139-182` 的 `check_user_fixture()` 只解析 `layout.rs` 的 `USER_BASE`/`PAGE_SIZE` 与 `mkuser.py` 的 `USER_BASE`/`PAGE_SIZE` 对比，并校验 `stub_elf()` 与 FAT 卷，不读取 `user.ld`。全脚本无 `user.ld` 引用（仅 `mkuser.py:14/30` 路径拼接）。
- **影响**：改 `layout.rs` 的 `USER_BASE` 或改 `user.ld` 时，占位 ELF 与真实用户程序会落在不同基址，回归仍 PASS。
- **建议**：`check_fixtures.py` 解析 `user.ld` 的 `. = 0x...`（以及 `ENTRY(_start)`），断言等于 `layout.rs::USER_BASE`；或让 `mkuser.py` 从 `layout.rs` 生成/替换链接脚本，彻底去掉第二份字面量。

### C-4 `mkuser.py --build` 只验证“编得过”（P1）

- **证据**：`tools/mkuser.py:122-155` 的 `build_user_workspace()` 只检查 `cargo build` 返回码和产物文件存在，不检查 ELF 头/段；`check.ps1:192-197` 只跑该脚本并看退出码。`check_fixtures.py` 只验 `stub_elf()`（占位），不验 `INIT.ELF`/`SH.ELF`/`SNAKE.ELF`。
- **影响**：真实用户程序若因链接脚本/编译选项变成 PIE、入口越界、出现 W+X 段或段压栈，回归不会发现；这正是 C-USER-1 要防的。
- **建议**：在 `mkuser.py` 或 `check_fixtures.py` 中对 `--build` 产物做与 `stub_elf()` 同级校验：`EI_CLASS=64`/`e_type=ET_EXEC`/`e_machine=x86-64`；`e_entry ∈ [USER_BASE, USER_BRK_LIMIT)`；每个 `PT_LOAD` 页对齐、不越界、无 `PF_W|PF_X`；各段页范围不重叠且不落入 `[USER_STACK_GUARD_BASE, USER_STACK_TOP)`。

### C-5 `src/user` 缺 `.cargo/config.toml`（P1）

- **证据**：`src/user/` 下无 `.cargo` 目录；链接参数只存在于 `tools/mkuser.py:130-133` 注入的 `RUSTFLAGS` 环境变量。根 `.cargo/config.toml` 的 `[target.x86_64-unknown-none]` 设置 `-Tsrc/kernel/linker.ld`、`code-model=large`、`no-redzone=y`、`target-dir = "build/target"`。Cargo 从当前目录向上查找配置，因此在 `src/user` 直接 `cargo build` 会继承内核链接脚本参数并失败（`-Tsrc/kernel/linker.ld` 相对 `src/user` 不存在，且 code-model/redzone 也不适合用户程序）。
- **影响**：只有 `mkuser.py` 能构建用户 crate；IDE/rust-analyzer/手动 `cargo check` 体验差，容易误配。
- **建议**：新增 `src/user/.cargo/config.toml`（`target-dir = "../../build/target-user"`、`[target.x86_64-unknown-none] rustflags = ["-C","relocation-model=static","-C","code-model=small","-C","panic=abort","-C","link-arg=-Tsrc/user/user.ld", ...]`），并让 `mkuser.py` 不再覆盖 `RUSTFLAGS`（或仅在必要时追加），使两条构建路径等价。

### C-6 无 `USER_ABI_VERSION`（P2）

- **证据**：`src/user-abi/src/lib.rs:15-17` 只以注释声明“Changing any value in this crate is an ABI break”；对比 `src/boot-abi` 有 `BOOT_MAGIC` + `BOOT_ABI_VERSION` + 入口校验。
- **影响**：内核与用户程序无法在日志/`user.*` 报告/`auxv` 中标识所依据的 ABI 版本；升级后旧 `/BIN/*.ELF` 与新内核不匹配时只能靠行为失败发现。
- **建议**：增加 `pub const USER_ABI_VERSION: u32 = 1;`（或 `(major, minor)`），在 `C-SYS-1`/C-USER-1 约定内核启动日志打印、`exec` 可经 `auxv` 的 `AT_ABI_VERSION` 传给用户程序；将来 ABI 变更时递增。

### C-7 措辞/参数顺序/边界小问题（P2）

- `syscall.rs:18` `SYS_YIELD` 写“current thread”，其余写“current process”（`:20`/`:22`/`:24`）；用户可见实体是进程（无用户线程创建 syscall），应统一为 process。
- `syscall.rs:45-47` `SYS_EXEC(path, path_len, argv, argc)`：`argv, argc` 顺序反常规且 `argc` 与“尾 NULL 槽”冗余，见 A-8。
- `syscall.rs:54` `SYS_IOCTL` 未写未知 `request` 的错误码（建议 `EINVAL` 或 `ENOTTY`）。
- `syscall.rs:24-25` `SYS_SLEEP_MS` 未写最大时长/溢出处理/是否被抢占唤醒。
- `syscall.rs:12-16` 注释写“numbers above `SYSCALL_MAX` are reserved”，而 `C-SYS-2` 说未知号返回 `-ENOSYS`；应明确“保留号同样返回 `-ENOSYS` 并计入 `syscall.unknown`”。
- `syscall.rs:3-13` 未写 `RFLAGS` 约定（`DF=0`？`IF` 保持？用户可设哪些位由 `FMASK` 屏蔽？）、`gs`/`fs` 基址是否保留、`SYSRET` 非规范地址处理；建议补进“调用约定”小节或明确留给 7c 实现文档。
- `DESIGN.md:403`（C-SYS-1）写“调用约定在 7c 固定为 `SYSCALL` 进入…”，但 `syscall.rs:3-13` 在 7.0 已写死该约定；把“7c 固定”改为“以 `snake-user-abi::syscall` 为准，7c 实现”。
- `DESIGN.md:411` 声明“阶段 7 不引入 `EINTR`”，但 `errno.rs` 无 `EINTR` 是对的；无需改动，仅提示实现时不要临时加。

### C-8 `C-IO-1` 与 `C-FS-1` 的只读适用范围、8.3 大小写（P2）

- **证据**：`DESIGN.md:427`（C-IO-1）写“`/` 为 FAT32 数据盘（生产只读，`disk-write` 构建可写）… `/tmp` 为 ramfs（可写）”；而 `C-FS-1` 的生产只读策略针对 `fs::runtime` 的 FAT32 卷。两处未明说“只读策略只约束 FAT32 挂载，不约束 `/tmp` ramfs / `/dev`”。
- **影响**：7e 实现时可能把 `runtime::writable()` 误用到 ramfs，导致生产构建 `/tmp` 不可写，与 `C-IO-1` 及 7e“持久化回落写 `/tmp`”矛盾。
- **建议**：在 C-IO-1 加一句“只读策略仅适用于 FAT32 `/`（及 `/BIN`）；`/tmp` ramfs 与 `/dev` 在所有构建可写/可用”；同时写明“FAT32 8.3 短名全大写、大小写不敏感匹配由 VFS 还是 shell 负责（建议 VFS 对 8.3 做 ASCII 大写归一，shell 可直接用 `snake`/`SNAKE`）”。

---

## D. “自证”硬度不足

### D-1 11 个宿主单测几乎不锁字面值（P1）

- **证据**：`errno.rs:127-207` 只测往返/互异/名称非 `EUNKNOWN`，不测 `ENOENT == 2` 等字面值；`syscall.rs:128-158` 只测名字非 `unknown`/连续/`SyscallArgs` 往返，不测 `SYS_WRITE == 5`；`layout.rs:113-136` 只测有序/对齐/`USER_BASE == 0x40_0000`，不测 `USER_STACK_TOP == 0x7FFF_F000`、`USER_MMAP_TOP == 0x4000_0000` 等；`types.rs:101-115` 只测部分 flag 位关系与 `IOCTL_TTY_GETSIZE == 1`，不锁 `O_CREATE == 1 << 8` 等。
- **影响**：`lib.rs:15-17` 声明“改任何值都是 ABI 破坏”，但把 `SYS_OPEN` 从 7 改成 70、`ENOENT` 从 2 改成 3，11 个测试仍全绿（我实际运行确认当前 11 passed；上述改法按现有断言推演同样通过）。ABI 值没有回归保护。
- **建议**：加“字面值锁定表”：对每个 `SYS_*`、每个 errno、每个 `layout::*` 常量、每个 `O_*`/`PROT_*`/`MAP_*`/`FT_*` 常量逐一 `assert_eq!(X, 字面量)`（表驱动或独立 `abi_values_are_frozen` 测试）；`Stat`/`TtySize` 用 `offset_of!` 断言字段偏移（与 `boot-abi` 对齐，目前只有 size/align）；测试里对 `USER_STACK_BASE`/`USER_STACK_GUARD_BASE` 锁字面值（顺带防 C-1 复发）。

### D-2 “唯一来源”无守卫（P1）

- **证据**：`src/kernel/Cargo.toml:18-22` 依赖只有 `boot-abi`、`snake-demo`、`snake-logic`，没有 `snake-user-abi`（7.0 预期内）；`scripts/check_layers.py` 只扫内核 `.rs` 的模块依赖，不涉及 `user-abi`；无任何脚本检查内核源码是否出现裸 syscall 号/errno 字面量。`MAX_PATH` 与 `src/logic/src/path.rs:9` 的 `1024` 已经出现两个来源（A-9）。
- **影响**：7c 落地时内核可以继续手写数字常量而不依赖 `snake-user-abi`，C-SYS-1 的“唯一来源”只能靠人工评审。
- **建议**：7c 起让 `snake-kernel` 依赖 `snake-user-abi`（`no_std`、无 unsafe，代价为零）；在 `check_layers.py` 或新增 lint 脚本中加规则：`src/kernel/src` 内除 `snake_user_abi` 路径外不得出现 `SYS_*` 数值定义/裸 syscall 号/裸 errno 数字；`src/logic` 的路径上限改为引用 `snake_user_abi::layout::MAX_PATH`。

### D-3 `src/user` 不在 clippy 范围；构建产物无结构断言（P2）

- **证据**：`scripts/lib/check-lint.ps1:38-44` 的 clippy 包列表无 `src/user` crate（`DESIGN.md` §7 已声明“`src/user` 骨架由 `mkuser.py --build` 构建检查”）；rustfmt 已覆盖 `src/user`（`:64`）；产物校验缺失见 C-4。
- **影响**：骨架阶段可接受；7d 起用户 crate 代码量上升后，仅“能编过”不足以保证质量。
- **建议**：7d 起把 `src/user` 纳入 clippy（独立 `--manifest-path src/user/Cargo.toml` 或 workspace 化）；配合 C-4 的产物 ELF 断言。

---

## 建议修复顺序

1. **契约纠错（进 7a 前，改动小）**：C-1 栈图；A-9 `MAX_PATH` 与 VFS 统一 + 路径规则/errno 映射；A-10 `C-USER-1` 收紧到 `[USER_BASE, USER_BRK_LIMIT)`；B-5 用户页清零写进 `C-MEM-5`/`C-USER-1`。
2. **补齐 ABI 表面（进 7b/7c 前）**：A-1 errno（`ENOEXEC`/`E2BIG`/`ESRCH`/`EFBIG`/`EROFS`/`ENOTTY`）；A-3 `kill` 签名；A-4 `dup2`/`lseek`/`fsync`/`unlink`/时间查询（目录枚举二选一）；A-5 `O_CLOEXEC`；A-8 `argc/argv/envp/auxv` 与 `MAX_ARG_BYTES`；A-7 `InputEvent` `#[repr(C)]`；A-2 `RAMFS_*` 常量；A-6 `Stat.mode`。
3. **补语义规范（可与 2 并行）**：在 ABI crate 文档注释或 `docs/ABI.md` 写清 B-1 wait/exit/孤儿/init、B-2 PID/fd 类型、B-3 短读写、B-4 brk/mmap、B-6 TTY 与 `/dev/input`、B-7 抢占、B-8 嵌套指针、B-9 `proc.*` report key；同步修正 `DESIGN.md` 与 `ROADMAP.md` 对应条文。
4. **加硬守卫**：D-1 字面值锁定 + `offset_of!`；C-3 `user.ld` 解析校验；C-4 构建产物 ELF 结构断言；C-5 `src/user/.cargo/config.toml`；C-6 `USER_ABI_VERSION`；D-2 唯一来源守卫。
5. **同步文档**：C-2 README（边界、7.0 内容、已验证列表）；在 `docs/HISTORY.md` 记录本次评审与修复；`docs/REVIEW.md` 或本文末尾维护关闭状态。

---

## 非缺陷（已声明的范围限制，不计入问题）

以下取舍已在 `DESIGN.md` §5.7 或 §7（`DESIGN.md:493-495`）声明，本次评审不将其视为缺陷，仅要求实现时不要在文档中留下与声明冲突的表述：

- 不做 PIE/ASLR/动态链接，仅静态非 PIE `ET_EXEC`；
- 无完整 POSIX 信号、作业控制、进程组；`kill` 仅终止进程；
- 阶段 7 不引入 `EINTR`；
- 无 uid/权限模型（但 `Stat.mode` 与 `open` 创建语义仍需按 A-6 明确）；
- 不做 KPTI/用户页表隔离，仅靠 U/S 位与 SMEP/SMAP；
- 路径仅支持绝对路径（但需按 A-9 写明到 errno 的映射）。

---

## 处理状态（7.0.1，2026-12-23）

> 评审基线 `d664097` 之后的 7.0.1 契约补齐提交：`d664097`（ramfs `/tmp` 设计）、`43d48c7`（ABI crate 补齐与字面值冻结）、`7e79b55` 及后续构建守卫调整、文档同步提交。下表逐条给出结论；未在 7.0.1 落地的条目明确责任阶段。

| 编号 | 结论 | 落地内容 / 说明 |
| --- | --- | --- |
| A-1 | 已修复（`43d48c7`） | `errno` 新增 `ESRCH=3`/`E2BIG=7`/`ENOEXEC=8`/`ENOTTY=25`/`EFBIG=27`/`ESPIPE=29`/`EROFS=30`/`ENOTSUP=95`，`ALL` 列表与 `errno_name` 更新；路径规则→errno 映射写入 `errno` 模块文档；`C-IPC-1` 改为 `ESRCH`。 |
| A-2 | 已修复（`43d48c7`、`d664097`） | `layout` 定义 `RAMFS_TOTAL_BYTES`=2 MiB、`RAMFS_MAX_FILE_BYTES`=512 KiB、`RAMFS_MAX_FILES`=64 并加编译期断言；syscall 补 `FSYNC`/`UNLINK`/`MKDIR`/`FSTAT`；`DESIGN` C-IO-1 写明上限与 `EFBIG`/`ENOSPC`。 |
| A-3 | 已修复（选单参 `kill(pid)`） | 保持 `SYS_KILL(pid)` 单参（阶段 7 无信号机制），`DESIGN` C-IPC-1 与 `ROADMAP` 7f 改为 `kill(pid)`，退出状态 `status::killed()`，目标不存在 `-ESRCH`。未采纳评审推荐的 `(pid, sig)` 兼容位。 |
| A-4 | 已修复（`43d48c7`，7.0.2 修正目录错误码），目录枚举明确不做 | 新增 syscall 19–25：`TIME_MS`/`DUP2`/`LSEEK`/`FSYNC`/`UNLINK`/`MKDIR`/`FSTAT`；时间查询用单调/墙钟时钟 id 的 `TIME_MS` 代替 `clock_gettime`。**不提供 `getdents`**：`DESIGN` C-IPC-1/§7、`ROADMAP` 7f 明确无目录枚举；`SYS_OPEN` 打开目录返回 `EISDIR`（7.0.2 由 `EINVAL` 改为使用已冻结的 `EISDIR`）。 |
| A-5 | 已修复（`43d48c7`） | `types` 新增 `O_CLOEXEC = 1 << 11`，`C-PROC-1` 的 `CLOEXEC` 处理有对应位。 |
| A-6 | 已修复（`43d48c7`） | `types` 定义 `MODE_FILE`=0o644/`MODE_DIR`=0o755/`MODE_CHARDEV`=0o600/`MODE_PIPE`=0o600，`Stat.mode` 按 `kind` 固定取值；新增 `SYS_FSTAT`。 |
| A-7 | 已修复（`43d48c7`） | `types` 定义 `#[repr(C)] InputEvent { kind, code, value, min, max, source }`（24 B，align 4）与 `EV_*`/`BTN_*`/`REL_*`/`ABS_*`/`SRC_*`；`DESIGN` C-IO-1 规定 `/dev/input` 读返回整条 `InputEvent`。 |
| A-8 | 已修复（`43d48c7`，7.0.2 明确 `MAX_ARGS` 计数） | `layout` 新增 `AT_NULL`/`AT_PAGESZ`/`AT_ENTRY`/`AT_ABI_VERSION`/`MAX_ARG_BYTES`，模块文档写明初始栈布局（`argc`/`argv`/内核写 NULL/`envp` 单 NULL/auxv 四对）；`MAX_ARGS` 含内核写入的结尾 NULL 槽，故 `argc < MAX_ARGS`（`argc >= MAX_ARGS` → `-E2BIG`）；`syscall` 写明 `argv` 为嵌套指针、`MAX_ARG_BYTES` 超限 `-E2BIG`、内核写尾 NULL 并建栈；`DESIGN` C-SYS-1/C-USER-1 引用。 |
| A-9 | 已修复（`43d48c7`） | `MAX_PATH` 统一为 1024，`snake-logic::path::MAX_PATH_LEN` 改为引用 `snake_user_abi::layout::MAX_PATH`（宿主测试 `max_path_matches_user_abi` 锁定）；`syscall` 写明路径为 `(ptr, path_len)` 不要求 NUL、`0 < path_len <= MAX_PATH`、绝对路径；路径规则→errno 映射写入 `errno` 文档。 |
| A-10 | 已修复 | `DESIGN` C-USER-1 收紧为 `[USER_BASE, USER_BRK_LIMIT)`；`mkuser.validate_user_elf()` 按页区间检查不重叠（覆盖“两段共享一页绕过 W^X”），并拒绝 W+X 与触及栈 guard 的段；`DESIGN`/`ROADMAP` 7d 同步。 |
| B-1 | 已修复（`43d48c7` + 文档；7.0.2 补边界） | 新增 `status` 模块（自定编码：低 8 位 `exited`、`0x100` `killed()`、`0x200 \| vector` `faulted(vector)`，含 `exit_code`/`is_exited`/`is_killed`/`is_faulted`/`fault_vector`），未采纳 POSIX `code<<8` 编码；`DESIGN` C-PROC-1/2 写明 `wait` 首参按 `i64`（`-1` 任一子进程；`pid == 0` 或 `< -1` → `EINVAL`）、孤儿重挂 PID 1、PID 1 退出停机；`kill(pid)` 单参，`pid <= 0` → `EINVAL`、`kill(1)` → `EPERM`、僵尸空操作、`kill(self)` 允许（7.0.2）。 |
| B-2 | 已修复（`43d48c7` + 文档） | `syscall` 文档规定 PID 为正数、单调递增、不复用；fd 为 `i32` 按符号扩展传入 `u64` 参数；`SYS_WAIT` 首参按 `i64` 解释。 |
| B-3 | 已修复（文档；7.0.2 补管道规则） | `syscall` 文档写明读写允许短读短写、返回实际字节数，`len == 0` 返回 0；管道阻塞写在至少 1 字节可写时即返回已写字节数（允许短写，不等待整块），读在空且有写端时阻塞，无 `O_NONBLOCK`、阻塞调用不返回 `EAGAIN`；`DESIGN` C-SYS-1/C-IPC-1 同步。 |
| B-4 | 已修复（`43d48c7` 文档；7.0.2 对齐本表） | `syscall` 的 `BRK`/`MMAP`/`MUNMAP` 注释写明边界与失败语义：`brk(0)` 仅查询；其余 `addr` 不在 `[initial_brk, USER_BRK_LIMIT]` 返回 `-EINVAL`；`-ENOMEM` 时 brk 保持原值；`mmap` 仅匿名且 `MAP_PRIVATE`/`MAP_SHARED` 恰带其一（否则 `EINVAL`），`len==0` `EINVAL`，页对齐向上取整，`MAP_FIXED`/`munmap` 规则；7c 实现按此执行。 |
| B-5 | 已修复（文档） | `DESIGN` C-MEM-5 承诺“新映射用户页（BSS、`brk`、`mmap`、用户栈、COW 复制页）必须清零”，`C-USER-1` 补 BSS 清零，7a/7d 强制项加入清零 selftest。 |
| B-6 | 已修复（文档；7.0.2 统一为阻塞） | `DESIGN` C-IO-1 与 `syscall` 一致：`/dev/console` 读返回原始输入字节（无行规程、无回显），无输入时阻塞直到至少 1 字节可用后返回可用字节（短读，行编辑由 `sh` 处理）；`/dev/input` 读整条 `InputEvent`（无事件阻塞）；`/dev/null` 读 0 写丢弃；未知/非 TTY ioctl 返回 `ENOTTY`；无 `O_NONBLOCK`、不返回 `EAGAIN`。 |
| B-7 | 已修复（文档） | `DESIGN` C-PROC-1 写明用户进程可被 timer tick 抢占，`SYS_YIELD` 仅主动让出，`SYS_SLEEP_MS` 以 tick 为精度。 |
| B-8 | 已修复（`43d48c7` 文档） | `syscall` 与 `DESIGN` C-SYS-1 写明嵌套指针逐级 `copy_from_user` 校验、`argv` 总字节 `MAX_ARG_BYTES` 超限 `-E2BIG`。 |
| B-9 | 已修复（文档） | `DESIGN` C-PROC-2 改用 `proc.fault` 报告键（异常向量）替代 `[proc]` 自由文本，C-PROC-1/2 报告键前缀沿用 `proc.*`。 |
| C-1 | 已修复（`43d48c7`） | `layout` 顶部 ASCII 栈图修正为 guard `0x7FFE_E000` / base `0x7FFE_F000` / top `0x7FFF_F000`；`USER_STACK_BASE`/`USER_STACK_GUARD_BASE` 改为字面量并由编译期断言与 `TOP-SIZE`/`-GUARD` 绑定，宿主测试锁定字面值。 |
| C-2 | 部分采纳（只改失真事实） | `README.md` 修正过时数字与边界表述（layering 69/14/44、logic 32、user-abi 20、clippy/rustfmt 覆盖、`src/user` 构建校验、ring 0/3 边界、`src/user` 不在 clippy、阶段 7 进度）；未按评审建议新增“用户程序构建”专节（保持 README 原有结构，细节以 `DESIGN`/`ROADMAP` 为准）。 |
| C-3 | 已修复（`7e79b55`） | `scripts/check_fixtures.py` 解析 `src/user/user.ld` 的 `. = 0x...` 与 `ENTRY(_start)`，断言基址等于 `layout.rs::USER_BASE`。 |
| C-4 | 已修复（`7e79b55`） | `tools/mkuser.py` 新增 `validate_user_elf()`（ELF64 LE/`ET_EXEC`/x86-64/头尺寸/程序头边界/入口在可执行段/`PT_LOAD` 对齐与同余/窗口内/非 W+X/页区间不重叠/不触及栈 guard），`stub_elf()` 与 `--build` 产物均校验。 |
| C-5 | 不采纳（改由 `RUSTFLAGS` 方案解决） | 实测 cargo 会拼接父目录与子目录 `.cargo/config.toml` 的 rustflags，`src/user/.cargo/config.toml` 仍会继承内核 `-Tsrc/kernel/linker.ld`；把 `-T` 移入 `src/kernel/build.rs` 又因 clippy 包装下 build script 用宿主 GNU 工具链而失败（`link.exe not found`）。最终撤销 `src/kernel/build.rs` 与 `src/user/.cargo/config.toml`，`mkuser.py --build` 以 `RUSTFLAGS`（覆盖全部 config rustflags，含 `code-model=small`）注入用户链接布局；根 `.cargo/config.toml` 与 `DESIGN` §7 注明原因。 |
| C-6 | 已修复（`43d48c7`；7.0.2 澄清键/值） | `snake-user-abi` 新增 `USER_ABI_VERSION: u32 = 1`（宿主测试冻结），`layout` 新增 `AT_ABI_VERSION = 0x534E_0001` 并由 `lib.rs` 文档说明用于启动报告键与 auxv；7.0.2 明确 `AT_ABI_VERSION` 是 auxv **键**（`0x534E_0001`，OS 自定义 tag 空间），其配对**值**为 `USER_ABI_VERSION`（`1`）。 |
| C-7 | 已修复（`43d48c7`；7.0.2 补小缺口） | `SYS_YIELD` 措辞统一为 process；`SYS_EXEC` 文档写明 `argv` 嵌套指针与尾 NULL 由内核写入；`SYS_IOCTL` 未知请求 `-ENOTTY`；`SYS_SLEEP_MS` 写明时钟 id/精度；`syscall` 模块文档写明调用约定（`DF=0`、返回 `IF=1`、`fs`/`gs` 保留零、保留号同样 `-ENOSYS` 计 `syscall.unknown`）；`DESIGN` C-SYS-1 的“7c 固定”改为“以 `snake-user-abi::syscall` 为准”；7.0.2 补 `SYS_DUP2` 清 `O_CLOEXEC`、`SYS_OPEN` 目录 `EISDIR`、`CLOCK_REALTIME` RTC 不可用返回 `-ENOSYS`。 |
| C-8 | 已修复（文档） | `DESIGN` C-IO-1 写明只读策略只约束 FAT32 挂载点（`/`、`/BIN`），`/tmp` ramfs 与 `/dev` 所有构建可用；FAT32 8.3 大小写由 VFS 做 ASCII 大写归一。 |
| D-1 | 已修复（`43d48c7`） | 新增字面值冻结测试：errno（含 `ALL`）、syscall 号（含 `SYSCALL_MAX`）、flags/kind、结构偏移（`offset_of!`，`Stat`/`TtySize`/`InputEvent`/`PipeFds`）、layout 常量（含栈字面量）、`status` 编码、`USER_ABI_VERSION`；`snake-user-abi` 宿主测试 11→20 项。 |
| D-2 | 部分落地（7a 起） | `src/logic` 已引用 `snake_user_abi::layout::MAX_PATH`（A-9）；`snake-kernel` 依赖 `snake-user-abi` 与“内核不重复定义 `SYS_*`/errno 数字”的简单守卫按 `ROADMAP` 7a 落地（避免在 7a 前引入未使用的依赖）。 |
| D-3 | 已修复 C-4 部分；clippy 范围维持声明 | 产物 ELF 校验已落地（C-4）；`src/user` 仍不在 clippy 范围（因 cargo 配置继承与 build.rs 问题，见 C-5），`DESIGN` §7 明确声明由 `mkuser.py --build` + `validate_user_elf()` 覆盖；7d 起再评估独立 clippy 调用。 |

**结论**：评审的 P0 项（A-4、A-8、A-9、A-10、B-1、B-5）与全部 P1 项已在 7.0.1 修复或明确落地方案；未采纳/部分采纳的 3 项（A-3 单参 `kill`、C-2 README 仅改失真事实、C-5 改 `RUSTFLAGS` 方案）均记录理由。ABI 契约现可作为 7a–7f 的唯一依据。

---

## 7.0.2 去矛盾修订（2026-12-24）

7.0.1 补齐过程中引入了 4 处互相矛盾的表述并留下若干语义小缺口；本轮只改 ABI 注释与 `DESIGN.md` §5.7 / `ROADMAP.md` 文字，**不改任何冻结数值、不改测试断言**。

| # | 问题 | 结论与落点 |
| --- | --- | --- |
| 1 | `MAX_ARGS` 差一（`layout.rs` 注释说含尾 NULL 槽，多处按 `argc > MAX_ARGS` 判断） | 保留 `MAX_ARGS = 16` 为“含内核写入的结尾 NULL 槽”，统一为 `argc < MAX_ARGS`（`argc >= MAX_ARGS` → `-E2BIG`）；`layout.rs` 模块文档与常量注释、`syscall.rs::SYS_EXEC`、`DESIGN` C-SYS-1 同步。 |
| 2 | `/dev/console` 读是否阻塞（`DESIGN` 写“无输入不阻塞”，`syscall.rs` 写“Blocking”） | 统一为**阻塞**：无输入时阻塞直到至少 1 字节可用，返回可用字节（短读）；原始字节、无行规程/无回显，行编辑由 `sh` 处理；阶段 7 无 `O_NONBLOCK`，阻塞调用不返回 `EAGAIN`；`DESIGN` C-IO-1/C-SYS-1、`syscall.rs::SYS_READ`、`errno.rs::EAGAIN` 注释同步。 |
| 3 | 栈是否可增长（`C-PROC-2` 列“栈增长”为合法 VMA，`C-USER-1`/`layout.rs` 是固定 64 KiB + guard） | 删除“栈增长”：用户栈固定 `[USER_STACK_BASE, USER_STACK_TOP)` 64 KiB + 下方 4 KiB 不映射 guard，低于 `USER_STACK_BASE` 不属于合法 VMA；合法缺页仅 `MAP_PRIVATE` COW 与 `brk`/`mmap` 按需分页；`DESIGN` C-PROC-2、`ROADMAP` 7b 同步。 |
| 4 | `SYS_BRK` 越界语义与本表 B-4 状态行不一致 | 以 `syscall.rs` 为准：`addr == 0` 仅查询；其余 `addr` 不在 `[initial_brk, USER_BRK_LIMIT]` 返回 `-EINVAL`；`-ENOMEM` 时 brk 保持原值；本表 B-4 行已改为一致表述。 |
| 5 | ramfs 文件数超限 errno 不一致；`EISDIR` 已冻结但无人使用 | 统一为：单文件超 `RAMFS_MAX_FILE_BYTES` → `EFBIG`；总容量或条目数超 `RAMFS_MAX_FILES` → `ENOSPC`；`ENFILE` 标为保留（每进程 FD 表满用 `EMFILE`）；`SYS_OPEN` 打开目录改用已冻结的 `EISDIR`（`DESIGN` C-IO-1/C-IPC-1、`errno.rs` 模块文档、`syscall.rs::SYS_OPEN`、`ROADMAP` 7f 同步）。 |
| 6 | `SYS_MMAP` 的 `MAP_PRIVATE`/`MAP_SHARED` 无行为语义 | 明确 `MAP_ANONYMOUS` 必需且 `MAP_PRIVATE`/`MAP_SHARED` **恰带其一**（都不带或都带 → `-EINVAL`）；`MAP_PRIVATE` 页在 `fork` 后 COW，`MAP_SHARED` 匿名页在父子间共享同一物理页、一侧 `munmap` 不影响另一侧；`syscall.rs::SYS_MMAP`、`types.rs` 注释、`DESIGN` C-PROC-1 同步。 |
| 7 | `SYS_WAIT`/`SYS_KILL` 边界未定义；`kill(1)` 可绕过“PID 1 退出即停机” | `SYS_WAIT`：`pid == -1` 任一子进程，`pid > 0` 必须直接子进程（否则 `-ECHILD`，含非子进程的现存 PID），`pid == 0` 或 `pid < -1` → `-EINVAL`（无进程组）；`SYS_KILL`：`pid <= 0` → `-EINVAL`，`pid == 1` → `-EPERM`，不存在/已回收 → `-ESRCH`，僵尸为成功空操作，`kill(getpid())` 允许并终止调用者；`syscall.rs`、`DESIGN` C-IPC-1 同步。 |
| 8 | `AT_ABI_VERSION` 的键/值歧义 | 明确 `AT_ABI_VERSION = 0x534E_0001` 是 auxv **键**（OS 自定义 tag 空间），配对**值**为 `USER_ABI_VERSION`（`1`）；`layout.rs` 常量注释、`DESIGN` C-USER-1 同步。 |
| 9 | 管道阻塞写与短写、`dup2` 与 `O_CLOEXEC`、`CLOCK_REALTIME` 不可用 | 管道阻塞写在至少 1 字节可写时即写入 `1..=可用空间` 字节并返回该计数（允许短写，不等待整块），读空且有写端时阻塞；`SYS_DUP2` 新 FD 清 `O_CLOEXEC`（标志属于描述符，不属打开文件）；`CLOCK_REALTIME` 在 RTC 不可用时返回 `-ENOSYS`（不再与 1970 混淆）；`syscall.rs` 模块文档与 `SYS_PIPE`/`SYS_DUP2`/`SYS_TIME_MS`、`types.rs::CLOCK_REALTIME`、`DESIGN` C-SYS-1/C-IPC-1 同步。 |

**说明**：`DESIGN.md` 升 v0.2.15；`snake-user-abi` 冻结测试未改（字面值、`ALL` 列表、结构偏移保持原样）。
