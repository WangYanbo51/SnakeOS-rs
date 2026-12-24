# SnakeOS-rs 用户态 ABI 评审（阶段 7.0.3 评审 + 7.0.4 复审 + 7.0.5 复审）

> **处理状态**：7.0.3 评审 13 条（P0-1/P0-2/P1-1..7/P2-1..4）已在 7.0.4 全部收口（见“处理状态（7.0.3 评审）”表）；7.0.4 复审 10 条（R-P1-1/R-P1-2、R-P2-1..6、R-P3-1/R-P3-2）已在 7.0.5 全部收口（见“处理状态（7.0.4 复审）”表）；7.0.5 复审 6 条（S-P3-1..6，均为 P3）已全部收口（S-P3-1 随复审文档更新、其余 5 条在 7.0.6 修复，见文末“处理状态（7.0.5 复审）”表）。

> 评审基线：`HEAD 83872a4`（`docs(abi): auditable docs/abi contract set, Stability levels and check_abi_docs guard (7.0.3)`）
> 评审范围：`src/user-abi`（`layout`/`syscall`/`errno`/`types`/`status`）、`docs/abi/`（`README.md`/`syscalls.md`/`structs.md`/`arch/x86_64.md`）、`scripts/check_abi_docs.py`、`docs/DESIGN.md` §5.7 与 §6、`docs/ROADMAP.md` 阶段 7（7.0.3–7g）、`src/user` 与 `tools/mkuser.py` 相关条目。
> 方法：逐条对照 `docs/abi/` 表格与 `src/user-abi` 常量/测试；审读 `check_abi_docs.py` 的实际校验范围；对照 `DESIGN.md` §5.7、`syscall.rs`、`layout.rs`、`ROADMAP.md` 的重复表述；核对 7c–7f 计划中的用户程序（`sh`/`snake`/`init`）所需能力。
> 级别：**P0** 进入 7c/7e 前必须定（缺语义会让 ABI 表或实现先写死错误假设）；**P1** 对应阶段（7c–7f）落地前必须修；**P2** 加固与文档一致性。
> 说明：上一轮（阶段 7.0）的 A/B/C/D 条目已全部处理完毕，按“只保留当前有效条目”的原则从本文件移除。本文件包含三轮：上半部分为 **7.0.3 评审**（13 条，已在 7.0.4 全部收口，正文保留作为历史证据）；中部“**7.0.4 复审**”10 条已在 7.0.5 全部收口；文末“**7.0.5 复审**”6 条（均为 P3）已在 7.0.6 全部收口。

## 总评

用户态约定的**框架和纪律是顶级的**：单一来源 crate（`snake-user-abi`，`#![forbid(unsafe_code)]`、无依赖、字面值与结构偏移冻结测试）、可审计的 `docs/abi/` 视图（逐 syscall 的 Args/Returns/Errors/Safety/Users/Stability、指针安全前提表、结构体偏移表、errno 表、x86-64 寄存器与地址空间布局）、`check_abi_docs.py` 接入回归、稳定性分级与 `USER_ABI_VERSION`、以及明确的范围限制声明，都说明这套 ABI 已经越过“零散注释”阶段，语义密度明显高于多数 hobby OS。

但 7.0.3 仍是一份**设计定稿、尚未经实现检验**的契约。当前的主要问题不再是“缺常量/缺条目”（7.0.1 已补齐），而是四类：

1. **模型缺口**：阻塞 I/O 只有一种等待方式，没有 `O_NONBLOCK`/`poll`，而 7e 承诺把 `snake` 迁到 ring 3 并保持实时渲染与输入；
2. **语义空白**：`/dev/console` 的字节编码、控制序列与方向键编码未定义，`sh` 无法据此实现行编辑；
3. **单一来源失守**：同一语义在 `DESIGN`/`docs/abi`/`syscall.rs`/`layout.rs`/`ROADMAP` 多处复述，`ROADMAP` 7e 已经与契约矛盾；
4. **治理硬度不足**：ABI 版本未落到 ELF 二进制；守卫实际覆盖小于 README 声明，且 `stability`/常量解析在第一次晋升或新增常量类型时就会失灵。

一句话结论：**框架与写法值得肯定，当前应补的不是更多文档，而是把“非阻塞/多路等待”“TTY 字符语义”“单一来源”“ABI 版本落到二进制”四件事钉死，并让守卫的承诺与实现一致。**

## 做得好的地方

- **唯一来源 + 冻结测试**：`syscall.rs`/`errno.rs`/`types.rs`/`layout.rs`/`status.rs` 的字面值、errno `ALL`、结构体 `size_of`/`align_of`/`offset_of!` 均有宿主单测冻结；`check_abi_docs.py` 把文档常量表、syscall 总表、结构体布局与 crate 互查。
- **逐条契约可读**：`docs/abi/syscalls.md` 每条给出 What/Args/Returns/Errors/Safety/Users/Stability，另有指针参数安全前提表；`structs.md` 给出 C 侧等价声明、偏移表、errno 表与状态编码表。
- **语义密度高**：短读短写、管道阻塞写允许短写、`wait`/`kill` 边界、PID 单调不复用、孤儿重挂 PID 1、PID 1 退出停机、`O_CLOEXEC`/`dup2`、`lseek` 的 `ESPIPE`、`fsync` 作用范围、ramfs 上限、只读策略只约束 FAT32，均已写明。
- **安全默认正确**：所有用户指针 untrusted、`copy_from_user`/`copy_to_user` 逐页校验、SMEP/SMAP、W^X、新映射用户页清零、固定 64 KiB 栈 + 4 KiB guard、NULL 页不映射。
- **诚实的状态声明**：25 个 syscall 全部 `testing` 并给出晋升规则；`DESIGN.md` §6 如实标“未强制/部分强制”；不做 KPTI/PIE/信号/`getdents`/`O_NONBLOCK`/`EINTR` 等限制逐条声明。

## 问题索引

| 编号 | 问题 | 级别 | 影响阶段 |
| --- | --- | --- | --- |
| P0-1 | 阻塞 I/O 模型缺非阻塞/多路等待，交互式用户程序无法按承诺运行 | P0 | 7c / 7e |
| P0-2 | `/dev/console` 输入字节编码与写入控制序列语义未定义 | P0 | 7e / 7f |
| P1-1 | `ROADMAP` 7e 的 `/dev/console` 阻塞语义与契约矛盾 | P1 | 7e |
| P1-2 | 同一语义多处复述、缺唯一来源，已发生漂移 | P1 | 7.0.4 |
| P1-3 | 契约粒度过粗（`C-SYS-1` 等），状态无法逐条跟踪 | P1 | 7a–7f |
| P1-4 | ABI 版本未落到 ELF，`exec` 无法拒绝旧 ABI 二进制 | P1 | 7d |
| P1-5 | `check_abi_docs.py` 覆盖小于 README 声明，`stability`/常量解析脆弱 | P1 | 7.0.4 |
| P1-6 | 剩余 syscall 语义缺口（`unlink` 目录、`lseek` 越 EOF 写、`open` 标志、`exec` 目录、`ENOMEM`、`/dev/input` 短读、`kill` 唤醒） | P1 | 7c–7f |
| P1-7 | 契约状态依赖尚未存在的 selftest，缺编号绑定 | P1 | 7a–7g |
| P2-1 | `int 0x80`“可选兼容入口”表述不适合作为 ABI | P2 | 7c |
| P2-2 | `SYS_MMAP`/`SYS_MUNMAP`/`SYS_BRK` 边界细节未定 | P2 | 7c |
| P2-3 | `CLOCK_REALTIME` 时区/精度/时间源未说明 | P2 | 7c |
| P2-4 | `x86_64.md` §6 落地状态表是第二份进度来源 | P2 | 文档 |

---

## P0

### P0-1 阻塞 I/O 模型缺非阻塞/多路等待，交互式用户程序无法按承诺运行（P0）

**证据**

- `docs/DESIGN.md:427`（C-IO-1）：`/dev/console`、`/dev/input` 无输入时阻塞；`docs/abi/syscalls.md:110`、`src/user-abi/src/syscall.rs:66-73` 同。
- `src/user-abi/src/syscall.rs:39-40`：“Stage 7 has no `O_NONBLOCK`, so blocking calls never return `-EAGAIN`”；`src/user-abi/src/errno.rs:35-37` 把 `EAGAIN` 标为保留；`docs/abi/structs.md:202` 同。
- 号表 `1..=25` 无 `poll`/`select`/`epoll` 类调用（`src/user-abi/src/syscall.rs:55-179`）；无用户线程、无信号（`DESIGN.md:435` 声明阶段 7 不实现信号）。
- `docs/ROADMAP.md:330-336`（7e）：要求 `snake-demo` 迁到 ring 3，完成标准是“shell 与贪吃蛇在 ring 3 运行”；现有 demo 主循环是“每帧 `pop_event` + 渲染 + 睡到下一帧”。

**影响**

- 用户态 `snake` 每帧需要“有输入就处理、没有就继续动画”，但 `read(/dev/input)` 无事件时阻塞，会把游戏循环卡在输入上；没有 timer 信号，也没有 `O_NONBLOCK` 或 `poll`，无法实现 60fps 渲染 + 即时输入。
- 用 `fork` 让子进程阻塞读输入、写管道给父进程也不能解决：父进程读管道同样阻塞，没有 `poll` 就无法同时等“输入或 16ms 超时”。
- `sh` 读控制台时无法同时关注子进程退出/管道状态；`init` 的阻塞 `wait(-1)` 也使它无法做别的回收/清理。
- 这是 ABI 表结构问题：现在补 `O_NONBLOCK` 只需改 `SYS_READ`/`SYS_WRITE` 错误列（`EAGAIN` 从“保留”转正），补 `SYS_POLL` 只占一个新号，都不算破坏性变更；但越晚决定，7e/7f 实现越可能先写死“阻塞读”的假设。

**建议**

二选一或都做，并在 7c 定表前写入 `snake-user-abi`、`docs/abi/`、`DESIGN.md` §5.7 与 `ROADMAP` 7e/7f：

1. **最小方案（非阻塞）**：定义 `O_NONBLOCK`（建议 `1 << 12`），`SYS_OPEN` 可带；`/dev/console`、`/dev/input`、管道在无数据/写满时返回 `-EAGAIN`（`EAGAIN` 转为正式错误码，删除“保留”说明）。`snake` 用 `read` + `SYS_SLEEP_MS(16)` 轮询。
2. **完整方案（多路等待）**：新增 `SYS_POLL(fds: *mut PollFd, nfds, timeout_ms)`（或 `SYS_SELECT`），支持 `/dev/console`、`/dev/input`、管道读写端与子进程退出；`timeout_ms == 0` 轮询、`-1` 阻塞；定义 `PollFd` 的 `#[repr(C)]` 布局与事件位（`POLLIN`/`POLLOUT`/`POLLHUP`/`POLLERR`）并冻结测试。

同时补回归：7e 链路加“贪吃蛇在无输入时仍持续渲染、有输入时即时响应”的断言；`sh` 的前台命令回收用 `poll` 或非阻塞 `wait` 方案写明。

### P0-2 `/dev/console` 输入字节编码与写入控制序列语义未定义（P0）

**证据**

- `docs/DESIGN.md:427`（C-IO-1）：“`/dev/console`（TTY 读写 + `IOCTL_TTY_GETSIZE`；读返回原始输入字节，无行规程、无回显，无输入时阻塞……行编辑与回显由 `sh` 自己处理）”；`docs/abi/syscalls.md:110`、`src/user-abi/src/syscall.rs:66-72` 同。
- “原始输入字节”未说明是 **ASCII/UTF-8 字符**还是 **HID usage 原始键码**：`input` 层事件是 `InputEvent { kind, code, value, min, max, source }`，键盘 `code` 为 USB HID usage page 0x07（`src/user-abi/src/types.rs:124-126,160-163`），修饰键在 `input` 层另有状态（`DESIGN.md:500` 声明 `Key` 覆盖完整 usage page 与修饰键）。
- `SYS_WRITE` 到 `/dev/console` 的控制字符处理未定义：`\n` 是否回车+换行、`\r`、`\t`、退格（`0x08`/`0x7F`）、ANSI CSI（清屏/移动光标/颜色）是否支持；现有内核 console 是字符网格（`ui/console.rs`）。
- 非字符键（方向键、F1、Home/End、Ctrl-C）在 `/dev/console` 上如何呈现给 `sh`（Escape 序列？丢弃？）未定义。

**影响**

- 若 `/dev/console` 返回 HID usage 原始字节，`sh` 必须自己实现完整 HID→字符映射（含 Shift/CapsLock 与键盘布局），与内核 `input` 层重复；若返回 ASCII，则内核要实现修饰键翻译，而方向键/F1 等无字符键需要固定转义序列，否则 `sh` 的行编辑/历史/补全和 `snake` 的方向控制无法统一。
- `sh` 的提示符、回显、退格、清行完全依赖 `SYS_WRITE` 的控制序列语义；不定义，7f 只能临时发明，回归锁定的将是实现偶然行为。
- 这是 7e `/dev/console` 与 7f `sh` 的前置契约，属于实现前必须钉死的空白。

**建议**

- 明确 `/dev/console` 读返回 **ASCII/UTF-8 字符流**（推荐）：内核按当前修饰键（Shift/CapsLock）把 `EV_KEY` 翻译成字符；不可打印键给出固定映射表（例如方向键 `ESC [ A/B/C/D`、F1 `ESC O P`、Enter `\n`、Backspace `0x7F`、Ctrl-C `0x03`），或明确“只返回可打印 ASCII 与基本控制字符，其余键丢弃”，并把 `/dev/input` 作为原始键码路径。
- 明确 `/dev/console` 写入支持的最小控制序列集合（如 `\n`→CRLF、`\r`、`\t`、`\x08`、`ESC [ K`）或声明“仅支持 `\n`/`\r`/`\x08`，不支持 ANSI”，并给出 `sh` 可用的行编辑方案。
- 在 `types.rs`/`syscalls.md` 中写清“HID usage → 字符”的翻译归属（内核 console 层 vs 用户 `sh`），并加对应宿主/整机测试。

---

## P1

### P1-1 `ROADMAP` 7e 的 `/dev/console` 阻塞语义与契约矛盾（P1）

**证据**

- `docs/ROADMAP.md:331`（7e）：“`/dev/console`（TTY 读写 + `IOCTL_TTY_GETSIZE`；读返回原始字节，无行规程/回显，**无输入不阻塞**）”。
- `docs/DESIGN.md:427`（C-IO-1）：“无输入时阻塞直到至少 1 字节可用后返回可用字节（短读）”；`docs/abi/syscalls.md:110`、`src/user-abi/src/syscall.rs:66-73` 同。
- 7.0.2 的去矛盾修订只同步了 `DESIGN.md`、`syscall.rs`、`errno.rs`，漏改 `ROADMAP.md`。

**影响**

- 7e 实现者若按 ROADMAP 写会实现非阻塞，与 7f `sh`（按阻塞读编写）及回归契约冲突；同一语义两份文档相反，正是“单一来源失守”的实证。

**建议**

- 把 `ROADMAP.md:331` 改为“无输入时阻塞直到至少 1 字节可用（短读）；行编辑/回显由 `sh` 处理”，全仓 grep“无输入不阻塞”确认清零；并把 7e 该句改为引用 `C-IO-1`/`syscalls.md`，不再复述语义。

### P1-2 同一语义多处复述、缺唯一来源，已发生漂移（P1）

**证据**

- `/dev/console` 阻塞语义同时写在 `docs/DESIGN.md:427`、`docs/abi/syscalls.md:110`、`src/user-abi/src/syscall.rs:66-73`、`docs/ROADMAP.md:331`，且已出现 P1-1 的矛盾。
- `SYS_EXEC` 的 `argv`/`MAX_ARGS`/`MAX_ARG_BYTES`/初始栈同时写在 `DESIGN.md:403,419`、`syscalls.md:53,184-186`、`syscall.rs:112-121`、`layout.rs:30-50`、`x86_64.md:66-86`。
- `MAX_PATH` 与路径规则写在 `syscall.rs:24-29`、`errno.rs` 模块文档、`structs.md:190`、`DESIGN.md:403`。
- 7.0.2 的“去矛盾修订”本身就是重复表述导致的返工（修改一处语义要同步 4–5 个文件）。

**影响**

- 守卫只校验表格中的数字，无法发现正文语义漂移；每次改语义都可能漏一处（P1-1 已发生）。

**建议**

- 确立分层：**语义唯一来源 = `src/user-abi/src/syscall.rs` 文档注释 + `docs/abi/syscalls.md` 逐条条目**（两者由守卫互查，见 P1-5）；`DESIGN.md` §5.7 只保留契约级承诺与编号，细节写“见 `docs/abi/syscalls.md`”；`layout.rs` 只写布局与常量，不重复 syscall 语义；`ROADMAP.md` 只列任务与完成标准，不抄语义。
- 删除 `DESIGN.md` C-SYS-1/C-IO-1/C-IPC-1 中与 `syscalls.md` 重复的细节句，改成引用；C-PROC-1 保留进程生命周期承诺，不重复 `wait`/`kill` 参数细节。

### P1-3 契约粒度过粗（`C-SYS-1` 等），状态无法逐条跟踪（P1）

**证据**

- `docs/DESIGN.md:403`（C-SYS-1）单条“承诺”包含：调用约定（`SYSCALL`/寄存器/`DF`/`IF`/`fs`/`gs`/fd 符号扩展/`SYS_WAIT` 首参）、路径规则、短读短写、管道阻塞写、`argv`/`MAX_ARGS`/`MAX_ARG_BYTES`/初始栈、`SYS_BRK`、`SYS_MMAP`、`SYS_TIME_MS`、未知号 `ENOSYS` 等十余个主题。
- `DESIGN.md:387`（C-PROC-1）单条包含 fork/COW、`MAP_SHARED`、exec/`CLOEXEC`、exit、PID、状态编码、孤儿重挂、PID 1、抢占、`SLEEP_MS` 等。
- `DESIGN.md:427`（C-IO-1）单条包含 `/dev/console`、`/dev/input`、`/dev/null`、`/dev/fb0`、FAT32/ramfs/devfs 挂载、FD 表、只读策略、ramfs 上限、`fsync`/`unlink` 等。
- §6 状态表（`DESIGN.md:480-484`）只能整体标“部分强制/未强制”，没有子项状态。

**影响**

- 无法区分“哪一条已经实现/有测试、哪一条还是空白”；7a–7f 完成时状态只能整条翻绿或整条保持未强制；测试/代码也无法引用具体条款（`C-SYS-1` 太大，引用无意义）。

**建议**

- 拆成可独立判定的子项，例如 `C-SYS-1.1` 调用约定、`C-SYS-1.2` 路径规则、`C-SYS-1.3` 短读写、`C-SYS-1.4` argv/初始栈、`C-SYS-1.5` brk/mmap、`C-SYS-1.6` 未知号；或直接以 `docs/abi/syscalls.md` 的 25 条 syscall 作为契约单元（每条自带状态列），`DESIGN.md` §5.7 只保留 8 条边界级承诺并指向逐条条目。
- §6 状态汇总按子项列，而不是按大契约整体列。

### P1-4 ABI 版本未落到 ELF，`exec` 无法拒绝旧 ABI 二进制（P1）

**证据**

- `USER_ABI_VERSION = 1`（`src/user-abi/src/lib.rs`；`docs/abi/arch/x86_64.md:26-31`）；`AT_ABI_VERSION` 作为 auxv 键把版本告诉用户程序（`layout.rs:103-107`；`x86_64.md:86`）。
- 用户 ELF 由 `tools/mkuser.py` 构建并经 `validate_user_elf()` 校验（`DESIGN.md:419`、`ROADMAP` 7d），但该校验只覆盖 ELF64/`ET_EXEC`/x86-64/段窗口/W^X/对齐/重叠，**没有 ABI 版本 note/字段**；`SYS_EXEC` 错误列（`syscalls.md:30,186`）没有“ABI 版本不匹配”的判定依据。
- `x86_64.md:31` 只说“任何破坏性变更必须 bump `USER_ABI_VERSION` 并重建全部用户二进制”，这是流程约定，不是可检验契约。

**影响**

- 一旦 bump 到 2，旧二进制仍能被 `exec` 加载，内核按新语义解释旧调用/结构体，失败模式不可预测；版本号只对“读了 auxv 的新程序”有意义，对内核加载器没有约束。
- “重建全部用户二进制”靠人记，回归里也没有“旧 ABI 二进制被拒绝”的用例。

**建议**

- 在用户 ELF 中固定一个 ABI 版本标记：例如 `.note.snakeos.abi`（`NT_SNAKEOS_ABI`，desc 为 `USER_ABI_VERSION` 的 u32），由 `user.ld`/`mkuser.py` 生成，`validate_user_elf()` 校验存在且值等于当前版本。
- `SYS_EXEC` 加载器读取并校验 `== USER_ABI_VERSION`（或 `<=` 兼容上限），不匹配返回 `ENOEXEC` 并在日志/report 记录。
- `docs/abi/arch/x86_64.md` 增加“ELF ABI note”小节，`DESIGN.md` C-USER-1 增加对应承诺；`check_fixtures.py` 校验占位 ELF 的 note 值；回归加一条“改错 note 版本的测试 ELF 被 `exec` 拒绝（`ENOEXEC`）”。

### P1-5 `check_abi_docs.py` 覆盖小于 README 声明，`stability`/常量解析脆弱（P1）

**证据**

- `docs/abi/README.md:5` 称“解析本目录所有表格中的数字……文档里写的每个数字都有测试背书”；实际 `scripts/check_abi_docs.py`：
  - 只收集 `| `NAME` | value |` 形式的常量行（`128-155`）、只校验 syscall 总表行（`157-196`）与 `structs.md` 的 `###` 结构体节（`198-260`）。
  - **不校验**正文/ASCII 图中的数字：`docs/abi/README.md:25` “所有 25 个系统调用”、`structs.md:4` “errno 表覆盖 `ALL` 的全部 32 项”、`syscalls.md:52` “`Stat`（24 B）”、`x86_64.md:46,59` “64 KiB/16 页”、`x86_64.md:12` “`SYSCALL_ARG_COUNT = 6`”、`x86_64.md:37-49` 地址图，均不在校验范围。
  - `structs.md:4` 的“32 项”在 7b–7f 新增 errno 后即漂移（`docs/abi/README.md:27` 自己说会增补错误码），守卫仍会 PASS。
- 解析脆弱：
  - `check_abi_docs.py:110-113` 用 `re.search(r"Some\(Stability::(\w+)\)", syscall_text)` 取**第一个**匹配作为全局 stability，再要求总表所有行等于它；一旦按晋升规则把某个 syscall 改成 `Stable`，要么全表误报、要么需同时改所有行，恰好卡在稳定性分级开始生效时。
  - `check_abi_docs.py:30-32` 的 `CONST_RE` 只匹配 `u64|u32|usize|i32|Errno`；以后新增 `u16`/`i64`/`&str` 常量会被静默跳过，不会报“未登记”。
  - 逐条契约节（`syscalls.md:60-294`）与总表不互查：Errors/Returns/Args 可以在总表和逐条条目各写一份并漂移。
  - `syscall_name` 只校验存在 arm（`check_abi_docs.py:182-183` 仅查 `None`），不校验 arm 返回的名称与表中 `名称` 列一致。

**影响**

- “每个数字都有测试背书”的承诺不成立，读者会误以为正文数字也受保护；第一次新增 errno/syscall 或第一次晋升 `stable` 时，守卫会漏报或误报。
- 稳定性晋升是文档明确承诺的流程（7d 起），当前守卫实现与该流程冲突。

**建议**

- 要么把守卫做扎实：
  - `syscall_stability` 改为逐项表（`match nr` 或 `[Stability; N]`），守卫逐行解析并与 `syscalls.md` 每行 stability 比对，而不是取第一个 `Some(...)`；
  - `CONST_RE` 覆盖所有整数/字符串类型，并对未识别的 `pub const` 报错；
  - 校验逐条契约节的 Errors 与总表错误列一致，并核对 `syscall_name` 返回值；
  - 正文计数（25/32）改为脚本生成，或从正文删掉计数（推荐，符合 `C-DOC-1` 不写死易变数字）。
- 要么把 `docs/abi/README.md:5` 的承诺改成实际覆盖范围（“常量表、syscall 总表、结构体布局由脚本核对；正文叙述不自动校验”），并删除正文中的“25 个”“32 项”等计数。

### P1-6 剩余 syscall 语义缺口（P1）

**证据与缺口**

- **`SYS_UNLINK` 对目录**：总表错误列有 `ENOTEMPTY`（`syscalls.md:39`），正文与 `syscall.rs:171-174` 说“Remove a file / 删除文件”“Non-empty directory -> `-ENOTEMPTY`”，但空目录是删除（rmdir 语义）还是 `EISDIR`/`EPERM` 未定义；号表无 `SYS_RMDIR`。
- **`SYS_LSEEK` 越过 EOF 后写**：`syscall.rs:161-166`、`syscalls.md:248-255` 只定义“seek 过 EOF 允许、随后读返回 0”，未定义随后 `SYS_WRITE` 在 FAT32/ramfs 上是否补零（稀疏/空洞）以及文件大小如何变化。
- **`SYS_OPEN` 标志组合**：`syscall.rs:74-78`、`syscalls.md:119-121` 定义 `O_TRUNC`“写打开时截断”、`O_CREATE`“不存在则创建”，但 `O_TRUNC|O_RDONLY`、`O_CREATE|O_RDONLY` 打开不存在文件、对 `/dev/*` 使用 `O_CREATE/O_TRUNC` 的行为未定义（`O_RDONLY` 是默认访问模式）。
- **`SYS_EXEC` 路径为目录**：错误列（`syscalls.md:30,186`）无 `EISDIR`，按现有列会落到 `ENOEXEC`（还是 `EACCES`？）；`exec` 是否只接受 `/BIN/*.ELF` 还是任意绝对路径，正文写“路径约定 `/BIN/*.ELF`”，未写成强制校验。
- **`ENOMEM` 缺失**：`SYS_PIPE`（`syscalls.md:33,215`）创建管道需要内核内存但错误列无 `ENOMEM`；`SYS_OPEN`/`SYS_STAT`/`SYS_EXEC` 等需要内核缓冲（路径拷贝/argv 拷贝）也可能失败，错误列未统一。
- **`/dev/input` `len < 24`**：`syscalls.md:50` 与 `types.rs:160-163` 说“`len` 向下取整到 24 的倍数”，则 `1..=23` 返回 0，与 EOF（0）无法区分；对设备读返回 0 通常被解释为 EOF。
- **`SYS_KILL` 对阻塞中的进程**：`syscall.rs:130-135`、`syscalls.md:201-208` 定义“终止目标进程并以 `killed` 状态退出”，未定义目标阻塞在 `SYS_READ`（console/input/pipe）或 `SYS_WAIT` 时是立即唤醒退出还是等系统调用返回；`sh` 的 Ctrl-C 体验取决于此。
- **`SYS_WAIT` 细节**：`syscall.rs:122-128` 说“Blocks while the child runs, reaps it”，未明写子进程已退出时立即返回（可推断但未写）；`status` 写入失败（`EFAULT`）与回收的原子性（是否先回收再写 `status`）未定义。

**影响**

- 7c 实现者必须临时决定，7e/7f 用户程序按实现而非契约编写，回归锁定的是实现偶然行为；后续改契约变成 ABI 变更。

**建议**

逐条在 `syscall.rs` 与 `syscalls.md` 补语义并同步错误列：

- `unlink`：明确“对目录：空目录删除、非空 `ENOTEMPTY`”（rmdir 语义）或“目录一律 `EISDIR`”；若不提供 rmdir 建议后者并删除 `ENOTEMPTY` 或另加 `SYS_RMDIR`。
- `lseek`：补“越过 EOF 后写入：补零至 offset（ramfs/FAT32 均不产生空洞；受单文件上限约束，超限 `EFBIG`）”，或声明“不允许写越界（返回 `EINVAL`/`EFBIG`）”。
- `open`：补标志组合表（访问模式 × `O_CREATE`/`O_TRUNC` × 文件类型）。
- `exec`：错误列补 `EISDIR`（目录）或明确 `ENOEXEC`；明确是否强制 `/BIN` 前缀。
- `pipe`/`open`/`stat`/`exec`：错误列补 `ENOMEM`（如适用）。
- `/dev/input`：读 `len < 24` 改返回 `EINVAL`，或明确返回 0 的含义（不推荐）。
- `kill`：补“目标在可中断阻塞中：唤醒并以 `killed` 退出；在不可中断内核路径中：置 pending，返回用户态前生效”。
- `wait`：补“子进程已退出时立即回收返回；`status` 写失败不阻止回收（回收后返回 `EFAULT`）”。

### P1-7 契约状态依赖尚未存在的 selftest，缺编号绑定（P1）

**证据**

- `docs/DESIGN.md:455,478-484`：C-MEM-5/C-PROC-1/2/C-IO-1/C-IPC-1 状态“未强制”；C-SYS-1/2/C-USER-1 “部分强制”。
- 强制列写的是“阶段 7a 的 `paging`/`vmm` selftest”“阶段 7b 的 `process` selftest”“阶段 7c 的分发器 selftest”“阶段 7d 加载器 selftest”“阶段 7e devfs/ramfs selftest”等，这些测试尚不存在。
- `DESIGN.md` §5.7 的 8 条契约没有子项编号，`docs/abi/` 也没有“实现状态”列；`ROADMAP` 7a–7g 清单未逐条引用契约编号（仅完成标准括号里有 `C-xxx`）。

**影响**

- 实现阶段容易只按 `ROADMAP` 清单写代码/测试，漏掉契约里的某条语义；评审时也无法快速判断“哪条已落地、哪条没有”。
- “未强制”状态会持续很久，容易变成永久状态。

**建议**

- 在 7a–7g 的每个 selftest 名称/注释里标注契约编号（如 `// C-PROC-1`），并在 `docs/abi/syscalls.md` 每条增加 `Implemented/Stage` 列（或 `docs/abi/README.md` 状态表），由守卫检查“已实现阶段”与 `syscall_stability` 的对应关系（如 `stable` 必须已实现）。
- 7a 起每完成一个阶段，同步更新 `DESIGN.md` §6 与 `docs/abi/` 状态表，避免“未强制”长期挂账。

---

## P2

### P2-1 `int 0x80`“可选兼容入口”表述不适合作为 ABI（P2）

**证据**：`docs/abi/arch/x86_64.md:10`：“`SYSCALL` 进入内核，`SYSRET` 返回用户态（阶段 7c 落地）；`int 0x80` 可选兼容入口”。`syscall.rs` 文档只描述 `SYSCALL`；号表无 compat 入口说明。

**影响**：ABI 文档里“可选”意味着用户程序不能依赖；若 7c 实现了它，会变成事实 ABI 但无契约；若不实现，文档应删。留给实现者自由裁量，回归无法断言。

**建议**：明确二选一：阶段 7 不提供 `int 0x80`（删除该短语，调用它是未定义/#UD），或定义其固定入口/号表/寄存器约定并加测试。推荐阶段 7 不提供，保持最小面。

### P2-2 `SYS_MMAP`/`SYS_MUNMAP`/`SYS_BRK` 边界细节未定（P2）

**证据**：

- `SYS_MMAP`（`syscall.rs:90-103`、`syscalls.md:157-159`）：无 `MAP_FIXED` 时 `addr` 是否必须为 0/是否必须页对齐未写（只说 kernel picks free range）；`prot = 0`（`PROT_NONE`）是空子集，是否允许未明说；`MAP_FIXED` 与已有映射部分重叠时“replaces existing mappings”是否允许跨多个映射未写。
- `SYS_MUNMAP`（`syscall.rs:104-106`）：`addr` 在窗口内但 `addr + len` 越过 `USER_MMAP_TOP` 时是否 `EINVAL` 未写。
- `SYS_BRK`（`syscall.rs:83-89`）：初始 break 为映像末尾向上取整；`addr` 非页对齐时是向上/向下取整还是 `EINVAL` 未写；初始 break 恰等于 `USER_BRK_LIMIT` 时能否查询/收缩未写。

**影响**：7c 实现时需临时决定，用户 libc 分配器按实现编写；`brk` 的非对齐语义尤其容易与 libc 约定不一致。

**建议**：在 `syscall.rs`/`syscalls.md` 补：`mmap` 无 `MAP_FIXED` 时忽略 `addr`（或要求 `addr == 0`）、`len` 向上取整、`prot` 是否允许 0、`MAP_FIXED` 重叠规则；`munmap` 越界 `EINVAL`；`brk` 非页对齐向上取整或 `EINVAL`（选一），`addr == 0` 仅查询。

### P2-3 `CLOCK_REALTIME` 时区/精度/时间源未说明（P2）

**证据**：`syscalls.md:230-236`、`syscall.rs:148-152`、`structs.md:114-119` 只说“Unix 纪元以来毫秒”；`DESIGN.md:502` 已声明 FAT 时间戳取 CMOS RTC，但 RTC 是本地时间还是 UTC、是否处理时区/闰秒、秒精度到毫秒如何填充（×1000？）、RTC 不可用的判定（CMOS 无效位）未写。

**影响**：`SYS_TIME_MS(CLOCK_REALTIME)` 在不同机器/时区下结果不一致；`Stat.mtime` 与 `TIME_MS` 是否同一时钟源不明确。

**建议**：在 `SYS_TIME_MS` 条目补“RTC 按 UTC 解释（或声明本地时间，不提供时区）；毫秒 = 秒 × 1000（RTC 只有秒精度）；RTC 无效/不可用 → `-ENOSYS`；`Stat.mtime` 使用同一时钟源”。若 RTC 驱动按本地时间读，应明确写出，避免与 Unix 纪元假设混淆。

### P2-4 `x86_64.md` §6 落地状态表是第二份进度来源（P2）

**证据**：`docs/abi/arch/x86_64.md:103-111` 列出 7a/7c/7d 能力“未实现”；`DESIGN.md` §6 与 `ROADMAP` 7a–7g 也各有状态；三处独立维护。

**影响**：实现推进后容易只更新 `ROADMAP` 而漏掉 `x86_64.md`，再次产生文档漂移（7.0.2 已发生过）。

**建议**：删除 `x86_64.md` §6 的状态表，改为一句“落地状态见 `docs/ROADMAP.md` 阶段 7 与 `docs/DESIGN.md` §6”；或由脚本从 `ROADMAP`/`DESIGN` 生成。ABI 文档只描述契约，不承载进度。

---

## 建议修复顺序

1. **P0-1、P0-2**：7c 定表前决定非阻塞/多路等待方案与 `/dev/console` 字符语义（直接影响 7e/7f）。
2. **P1-1、P1-2**：先修 `ROADMAP` 矛盾，再把语义收敛到 `syscall.rs` + `syscalls.md` 单一来源，删除 `DESIGN`/`ROADMAP` 的重复细节。
3. **P1-4**：ELF ABI note + `exec` 校验 + 夹具/回归（7d 前）。
4. **P1-5**：加固 `check_abi_docs.py`（逐 syscall stability、const 类型、逐条一致性、正文计数删除或生成），同步 README 承诺。
5. **P1-6、P2-2、P2-3**：补 syscall 语义缺口（7c 前）。
6. **P1-3、P1-7**：拆细契约编号，并在 7a 起把契约编号写进 selftest/状态表。
7. **P2-1、P2-4**：清理 `int 0x80` 表述、删除 `x86_64.md` §6 状态表。

## 非缺陷（已声明的范围限制，不计入问题）

- 不做 KPTI/用户态页表隔离：用户地址空间共享高半区内核映射，仅靠 U/S 位与 SMEP/SMAP 隔离。
- 仅静态非 PIE 的 ELF64 `ET_EXEC`，不做 PIE/ASLR/动态链接。
- 无完整 POSIX 信号、作业控制与进程组；`kill` 单参仅终止进程，不投递用户信号处理器。
- 无目录枚举 `getdents`；`SYS_OPEN` 打开目录返回 `EISDIR`。
- 阶段 7 无 `EINTR`；`O_NONBLOCK` 属已声明限制，但 P0-1 指出其与 7e 交互式目标冲突，需重新决策，不计作单纯范围限制。
- FAT32：512 B 扇区、8.3 短名、无 LFN 创建、单文件 ≤ 4 GiB−1；只挂载首个 FAT32 卷、不卸载。
- 单核、内核 ring 0 + 用户 ring 3，无 SMP、无 POSIX 兼容层（仅 §5.7 声明的子集）。

## 处理状态（7.0.3 评审）

> 本表只跟踪本轮条目；上一轮（7.0）条目已处理并从本文件移除。状态更新时同步 `docs/abi/README.md` 与 `docs/DESIGN.md` 相关条目。
> 处理结论：**全部 13 条已在 7.0.4 收口**（提交见 `git log --grep 7.0.4`）；下方正文保留评审时的证据与建议，作为历史记录，不再代表当前契约。当前契约以 `docs/abi/` 与 `docs/DESIGN.md` §5.7/§6 为准。

| 编号 | 级别 | 状态 | 备注（7.0.4 处理方式） |
| --- | --- | --- | --- |
| P0-1 | P0 | 已修复（7.0.4） | 采用 `O_NONBLOCK`（`1 << 12`）+ `SYS_POLL = 26` + `PollFd`/`POLL*`；`EAGAIN` 转正；不报告子进程退出；`/dev/console` 写端恒 `POLLOUT` |
| P0-2 | P0 | 已修复（7.0.4） | 内核翻译为最小 ASCII 字符流：US 布局 + Shift/CapsLock/Ctrl、Enter/Backspace/Tab/Esc、方向/Home/End/Ins/Del/PgUp/PgDn 固定转义序列，其余丢弃；写接受 `\n`/`\r`/`\t`/`0x08`/可打印 ASCII，其余忽略，不支持 ANSI/CSI/UTF-8；`/dev/input` 保留原始事件 |
| P1-1 | P1 | 已修复（7.0.4） | `ROADMAP.md` 7e 改为“无输入时阻塞（`O_NONBLOCK` 下 `-EAGAIN`）”并引用 `C-SYS-1.4`/`docs/abi/syscalls.md`；全仓“无输入不阻塞”清零 |
| P1-2 | P1 | 已修复（7.0.4） | `docs/abi/` 为逐条语义唯一细节来源；`DESIGN.md` §5.7 收缩为边界级承诺，不再复述逐条语义；`ROADMAP` 只引用契约编号 |
| P1-3 | P1 | 已修复（7.0.4） | 拆分 `C-SYS-1.1..1.6`、`C-PROC-1.1/1.2`、`C-IO-1.1..1.3`；`C-IPC-1` 收缩为管道语义，`wait`/`kill` 归 `C-PROC-1.2`；§6 同步 |
| P1-4 | P1 | 已修复（7.0.4） | ABI note 做成 `PT_NOTE` 段（`user.ld` 的 `.note.snakeos.abi`，24 字节：name `SnakeOS\0`、type 1、desc `u32` 版本）；`mkuser.py` 占位 ELF 与 `validate_user_elf()` 校验；`exec` 拒绝缺失/多条/不符（`ENOEXEC`）写入 `C-SYS-1.3`/`C-USER-1` |
| P1-5 | P1 | 已修复（7.0.4） | `check_abi_docs.py` 逐项解析稳定性、核对 `errno::ALL`、`syscall_name` 返回名、逐条 `Stability`/`Errors` 互查、常量类型与归属、重复行冲突、结构体布局；README 覆盖声明与实现一致 |
| P1-6 | P1 | 已修复（7.0.4） | 补齐：`unlink` 目录一律 `EISDIR`（`ENOTEMPTY` 保留）；`lseek` 越 EOF 写补零无稀疏；`open` 标志非法 `EINVAL`；`exec` 目录 `EISDIR`；`SYS_PIPE` `ENOMEM`；`/dev/input` 读 `len < 24` 为 `EINVAL`；`wait` 先写 status 再回收；`kill` 唤醒可中断阻塞目标 |
| P1-7 | P1 | 已修复（7.0.4） | 采用 P2-4 方案：进度唯一来源为 `ROADMAP` + `DESIGN.md` §6；`ROADMAP` 7a–7g 逐项引用契约子项编号，`x86_64.md` §6 状态表删除 |
| P2-1 | P2 | 已修复（7.0.4） | 明确不提供 `int 0x80`：不安装 DPL=3 门，执行触发 `#GP` → `faulted(13)`；`C-SYS-1.2`、`C-PROC-2`、`docs/abi/arch/x86_64.md` 与 `docs/abi/syscalls.md` 同步 |
| P2-2 | P2 | 已修复（7.0.4） | `C-SYS-1.5` 与 `docs/abi/syscalls.md` 明确 `brk`/`mmap`/`munmap`/`fork` 内存语义：窗口与对齐、`addr == 0` 查询、`MAP_ANONYMOUS` + `MAP_PRIVATE`/`MAP_SHARED` 恰带其一、`PROT_NONE` 合法、W^X、`MAP_FIXED` 替换重叠、COW 与共享页、新页清零 |
| P2-3 | P2 | 已修复（7.0.4） | `CLOCK_REALTIME` 把 RTC 按 UTC 解释（无时区、秒精度，毫秒 = 秒 × 1000，与 `Stat.mtime` 同一时钟源），RTC 不可用 `-ENOSYS`；`C-SYS-1.6` 与 `syscalls.md` 同步 |
| P2-4 | P2 | 已修复（7.0.4） | 删除 `docs/abi/arch/x86_64.md` §6 状态表，改为指向 `ROADMAP`/`DESIGN.md` §6 |

---

## 7.0.4 复审（阶段 7.0.4）

> 复审基线：`HEAD 1e31204`（`docs(abi): resolve 7.0.3 review findings (non-blocking/poll, console semantics, ABI note, guard hardening) (7.0.4)`）
> 评审范围：7.0.4 全部 18 个改动文件；实测 `python scripts/check_abi_docs.py`（`26 syscalls (testing=26), 32 errno, 115 constants, 5 struct layouts`）与 `python scripts/check_fixtures.py`（14 项用户夹具）均 PASS。
> 方法：逐条核对 7.0.3 的 13 条是否真实落地；重点评价 7.0.4 与评审建议不一致的自主取舍；检查新契约在 ABI 内是否可达、守卫是否有盲区、四份 `docs/abi/` 文档是否自洽。
> 级别：**P1** 在 7a/7c 定实现前必须定（契约不可达或行为两可）；**P2** 守卫与文档一致性；**P3** 可顺手改。

### 总评

7.0.4 对 7.0.3 评审的处理是**真实落地**而非文档应付：13 条均有对应的 crate 常量/断言、`docs/abi/` 表格或守卫逻辑，两个守卫脚本实测通过；守卫的逐项稳定性、`errno::ALL`、`syscall_name`、逐条 `Errors`/`Stability` 互查、常量类型报错与结构体布局校验都是实打实加进去的。多数与评审建议不同的取舍（`SYS_POLL` 不报告子进程退出、`wait` 先写 `status` 再回收、`unlink` 目录一律 `EISDIR`、`int 0x80` 触发 `#GP`）贴合“无信号、无作业控制、单核”的现状，判断合理甚至优于原建议。

本轮复审的主要发现不是“没做”，而是**新增契约的可达性与边界**：管道在 ABI 内拿不到 `O_NONBLOCK`，控制台“转义序列不拆开”与小缓冲区短读冲突；另有 6 条守卫/文档一致性问题和 2 条可顺手补的小缺口。

### 7.0.4 未照搬评审、但判断合理的取舍

- **`SYS_POLL` 不报告子进程退出**（`docs/abi/syscalls.md:331`）：评审建议列了“子进程退出”，7.0.4 明确不做，`sh` 前台命令用阻塞 `SYS_WAIT`。阶段 7 无作业控制/无信号/无后台并发回收，收缩合理；代价是将来 `sh` 若要同时等控制台与子进程则无法用 poll（若真有需要再扩展）。
- **`wait` 先写 `status` 再回收**（`docs/abi/syscalls.md:228`）：评审原建议是“回收后返回 `EFAULT`”，7.0.4 反过来做——写失败时子进程保持僵尸、可用有效指针重试。比原建议好，不丢退出状态。
- **`unlink` 目录一律 `EISDIR`、`ENOTEMPTY` 保留**：不提供 rmdir 就不做半套 rmdir 语义；保留编号避免将来重号，合理。
- **`kill` 只唤醒可中断等待，不可中断路径置 pending**：与“无信号、无 `EINTR`”自洽。
- **`/dev/console` 丢弃 F1–F12、读 Backspace 为 `0x7F`、写接受 `0x08`**：范围收得干净；读写非对称在文档中写明，`sh` 一次映射即可；`Ctrl+C=0x03` 作为数据字节交给 `sh` 自己调 `kill`，与无信号模型一致。
- **ABI note 用 `PT_NOTE` 24 字节**（`docs/abi/arch/x86_64.md:38-56`、`src/user/user.ld`、`tools/mkuser.py`）：与建议一致，占位 ELF 与 `--build` 产物都过 `validate_user_elf()`。
- **`int 0x80` 明确不提供 → `#GP` → `faulted(13)`**：干脆、可断言，优于“可选兼容入口”。
- **P1-7 采用 P2-4 方案**（进度只留 `ROADMAP` + `DESIGN.md` §6，`x86_64.md` §6 删除，7a–7g 引用契约子项编号）：当前尚无任何实现，逐 syscall 实现状态列会全是“未实现”，暂缓可接受；但“`stable` ⇒ 已实现”仍无守卫，等 7d 第一次晋升时需要补。

### 问题索引（7.0.4 复审）

| 编号 | 问题 | 级别 | 影响阶段 |
| --- | --- | --- | --- |
| R-P1-1 | 管道在 ABI 内无法获得 `O_NONBLOCK`，契约中的管道非阻塞语义不可达 | P1 | 7c / 7f |
| R-P1-2 | `/dev/console` 转义序列“不拆开”与短缓冲读冲突，行为两可 | P1 | 7c / 7e / 7f |
| R-P2-1 | `validate_user_elf` 要求整个 ELF 恰好一条 `PT_NOTE` note（过严）；`p_align` 文档与实现不符 | P2 | 7d |
| R-P2-2 | `user.ld` 的 note 数值无守卫，`USER_ABI_VERSION` 三处硬编码只查两处 | P2 | 7d |
| R-P2-3 | 守卫在 `offset_of!`/`align_of!` 断言缺失时静默跳过；未校验 syscall 号连续；`CONST_RE` 只认大写常量 | P2 | 7.0.5 |
| R-P2-4 | `SYS_POLL` 逐条契约 What 与 Users 自相矛盾（子进程回收） | P2 | 7f |
| R-P2-5 | `/dev/input` 的 `len == 0` 与 `len < 24 → EINVAL` 优先级未定 | P2 | 7c / 7e |
| R-P2-6 | errno 集合措辞“只包含实际会产生的错误”与保留项 `ENFILE`/`ENOTEMPTY` 冲突 | P2 | 7.0.5 |
| R-P3-1 | P1-2 只部分达成：`DESIGN` §5.7 仍复述细节，权威表述两套 | P3 | 7.0.5 |
| R-P3-2 | 小缺口：`MAP_FIXED` 失败原子性、`O_APPEND` 无写权限、`SYS_POLL` 超时精度未写 | P3 | 7c |

### R-P1-1 管道在 ABI 内无法获得 `O_NONBLOCK`（P1）

**证据**

- `docs/abi/syscalls.md:12`：“`/dev/console`、`/dev/input` 与管道在无数据（或管道写满）时阻塞；若描述符带 `O_NONBLOCK`，这些调用返回 `-EAGAIN`”；`:143`（`SYS_READ`）、`:247`（`SYS_PIPE`）、`src/user-abi/src/syscall.rs:188-196` 同。
- `O_NONBLOCK` 只能在 `SYS_OPEN` 设置并记在打开文件上（`docs/abi/syscalls.md:152-153`、`docs/abi/structs.md:124`）；`SYS_PIPE` 只有 `*mut [i32; 2]` 参数、无 flags（`docs/abi/syscalls.md:243-247`）；号表 1..=26 无 `fcntl`/`pipe2`；`SYS_DUP2` 只共享打开文件并清 `O_CLOEXEC`，不能改 `O_NONBLOCK`。

**影响**

- 管道端永远带不上 `O_NONBLOCK`：`O_NONBLOCK` 只对经 `open` 打开的 `/dev/console`、`/dev/input` 可达，契约中管道的非阻塞读写（`-EAGAIN`）、`C-SYS-1.4`/`C-IPC-1` 的对应承诺，以及 `sh` 管道可能的非阻塞用法全部不可达。实现者要么发明未登记入口，要么把管道写死为阻塞，回归锁定的将与文档不一致。

**建议**

二选一写入 `snake-user-abi`、`docs/abi/` 与 `DESIGN` §5.7：

1. `SYS_PIPE` 增加 flags 参数（或新增 `SYS_PIPE2`），允许 `O_NONBLOCK` 设在管道端上；
2. 明确阶段 7 管道恒阻塞，`O_NONBLOCK` 仅对 `/dev/console`、`/dev/input` 生效，删除管道相关的 `-EAGAIN` 表述（`syscalls.md`、`syscall.rs`、`C-SYS-1.4`、`C-IPC-1`、`structs.md:124`）。

### R-P1-2 `/dev/console` 转义序列“不拆开”与短缓冲读冲突（P1）

**证据**

- `docs/abi/syscalls.md:65`：“每次按键产生的全部字节作为一个整体入队，读取不会拆开一条转义序列”；`src/user-abi/src/syscall.rs:88-102`（“each key's bytes are queued as one unit”）。
- `docs/abi/syscalls.md:143`、`:10`、`:52` 同时规定 `SYS_READ` 允许短读、返回可用字节数。
- 固定序列长度为 3 字节（`ESC [ A` 等方向键）或 4 字节（`ESC [ 2 ~`、`ESC [ 3 ~`、`ESC [ 5 ~`、`ESC [ 6 ~`）。

**影响**

- 调用方 `len < 3`（或 `< 4`）时，“不拆开”和“返回 `0..=len` 字节”不能同时成立；逐字节读的 `sh` 行编辑会直接撞上。行为未定义，实现只能各自发明（阻塞等大缓冲 / `EINVAL` / 拆开），回归锁定的仍是偶然行为。

**建议**

定一条规则并同步 `syscall.rs`、`syscalls.md`、`C-SYS-1.4`：

- 推荐：允许短读、可拆开序列，由 `sh` 用状态机组包（与 POSIX 终端一致，去掉“不拆开”表述）；
- 或：坚持不拆开，明确“`len` 小于下一条待读单元时返回 `-EINVAL` 且不消费该按键”。同时明确 `len == 0` 优先返回 0（见 R-P2-5）。

### R-P2-1 `validate_user_elf` 的 note 校验过严且 `p_align` 与文档不一致（P2）

**证据**

- `tools/mkuser.py:160-176` 把每个 `PT_NOTE` 段里的每条 note 都加入 `found`，要求 `len(found) == 1`；而 `docs/abi/arch/x86_64.md:40-51` 与 `C-USER-1` 的意图是“恰好一条 SnakeOS ABI note”。
- `tools/mkuser.py:119` 接受 `p_align ∈ {0, 1, 4, 8}`；`docs/abi/arch/x86_64.md:44` 写“note 按 4 字节对齐（`p_align` 为 4 或 1）”。

**影响**

- 将来工具链或链接脚本附带 `.note.gnu.build-id` / `.note.gnu.property` 等无关 note 时，合法映像会被判“expected exactly one PT_NOTE ABI note, found 2”拒绝；文档与实现对 `p_align` 的接受范围不一致。

**建议**

- 只把 `name == ABI_NOTE_NAME && type == ABI_NOTE_TYPE` 的 note 计入并要求恰好一条（其他 note 忽略，或在文档明确“不得含其他 note”并说明理由）；`p_align` 收窄到文档值或更新文档。

### R-P2-2 `user.ld` 的 note 数值无守卫，`USER_ABI_VERSION` 三处硬编码（P2）

**证据**

- `src/user/user.ld:41-48` 直接写死 `LONG(8)`/`LONG(4)`/`LONG(1)`、两个 name `LONG`、`LONG(1)`（desc）；版本号 1 在 `src/user-abi/src/lib.rs`、`tools/mkuser.py:47`、`user.ld` 三处各写一份。
- `scripts/check_fixtures.py:201-214` 只比对 crate 与 `mkuser.py` 的 `USER_ABI_VERSION`/`ABI_NOTE_*`；`:230` 只正则检查 `user.ld` 含 `note PT_NOTE` 与 `.note.snakeos.abi`，不核对任何 `LONG` 值。
- `docs/DESIGN.md:465` 与 §6 `C-USER-1` 却称 `check_fixtures.py` 核对 `user.ld` 常量与 ABI note。

**影响**

- bump `USER_ABI_VERSION` 或改 note 名/类型时，`check_fixtures` 不会因 `user.ld` 漏改而失败；只有 `mkuser.py --build` 对构建产物跑 `validate_user_elf` 才能兜住（占位 ELF 由 `mkuser.py` 自己生成，不经过 `user.ld`）。文档对守卫覆盖面的描述偏乐观。

**建议**

- `check_fixtures.py` 解析 `user.ld` 的 `LONG(...)` 值并核对 namesz/descsz/type/name/desc 与 crate、`mkuser.py` 一致（或让 `user.ld` 引用生成值）；否则把 `DESIGN.md:465`/§6 的措辞收回到“`user.ld` 存在 `PT_NOTE` 段与 `.note.snakeos.abi`”。

### R-P2-3 守卫在断言缺失时静默跳过、未校验编号连续、`CONST_RE` 只认大写（P2）

**证据**

- `scripts/check_abi_docs.py:362`：`if name in aligns and sec["align"] != aligns[name]`；`:376`：`if name in offsets:`。`aligns`/`offsets` 由 `:322-328` 的正则从 `types.rs` 抓取，断言被删或改写格式就变成空 dict，偏移核对静默不做；字段连续性（`:364-375`）只核对文档自身。
- `:38-40` 的 `CONST_RE` 只匹配大写开头的 `pub const`；小写 `pub const`/`pub static` 不会报“未识别”，静默漏登记。
- 未校验 `SYS_*` 号在 `1..=SYSCALL_MAX` 内连续、无重复。

**影响**

- 回归仍 PASS 但结构偏移已不受保护；新增常量命名不规范会漏登记；号表若留空洞，`syscalls.md:8` 的“连续、无空洞”无人核对。

**建议**

- 对每个有 `size_of` 断言的结构体，要求 `offset_of!` 覆盖全部字段且存在 `align_of!` 断言（`PipeFds` 别名除外）；补 `sorted(syscall_consts.values()) == list(range(1, SYSCALL_MAX + 1))`；`CONST_RE` 对任意 `pub const` 名字都匹配，类型不在白名单时统一报错。

### R-P2-4 `SYS_POLL` 逐条契约 What 与 Users 自相矛盾（P2）

**证据**

- `docs/abi/syscalls.md:331`：“子进程退出不是可 poll 事件（前台命令用阻塞 `SYS_WAIT`）”。
- `docs/abi/syscalls.md:337`：`Users` 写“`sh`（控制台输入与子进程回收，7f）”。

**影响**

- `sh` 实现者会以为能用 `SYS_POLL` 等子进程退出，与 `C-PROC-1.2`、`C-IPC-1` 的“前台命令用阻塞 `SYS_WAIT`”冲突。

**建议**

- `Users` 改为“`sh`（控制台输入，7f；子进程回收用阻塞 `SYS_WAIT`）”。

### R-P2-5 `/dev/input` 的 `len == 0` 与 `len < 24 → EINVAL` 优先级未定（P2）

**证据**

- `docs/abi/syscalls.md:52` 同一行既写“`/dev/input` 只返回整条 `InputEvent`（`len < 24` 为 `EINVAL`，否则向下取整到 24 的倍数）”，又写“`len == 0` 返回 0”；`:143` 与 `docs/abi/structs.md:88` 同样并列。

**影响**

- `read(fd, buf, 0)` 返回 0 还是 `EINVAL` 两可；libc/`sh` 的零长度探测可能按 0 成功编写，而实现按 `< 24` 返回 `EINVAL`。

**建议**

- 明确“`len == 0` 一律返回 0（不触碰设备），其余 `len < 24` 返回 `-EINVAL`”，并同步 `syscall.rs`、`syscalls.md`、`structs.md`。

### R-P2-6 errno 集合措辞与保留项冲突（P2）

**证据**

- `docs/abi/structs.md:220`：“集合只包含内核实际会产生的错误”；但 `:241` `ENFILE`、`:252` `ENOTEMPTY` 都在 `errno::ALL` 中且阶段 7 永不返回（标“保留”）。

**影响**

- 文档对 `ALL` 的语义描述与冻结测试/实际内容不一致；读者会误以为 `ALL` 中每个错误码都有触发路径。

**建议**

- 措辞改为“集合包含内核实际会产生或明确保留的错误码”，并同步 `src/user-abi/src/errno.rs` 的模块/`ALL` 注释。

### R-P3-1 P1-2 只部分达成：`DESIGN` 仍复述细节、权威表述两套（P3）

**证据**

- `docs/DESIGN.md:374` 称 §5.7 “只保留边界级承诺……本节不复述”，但 `:433`（`C-SYS-1.4` 复述字符映射与控制字符）、`:440`（`C-SYS-1.5` 复述 `brk`/`mmap` 规则）、`:447`（`C-SYS-1.6` 复述 `unlink`/`lseek`/`open`/`CLOCK_REALTIME`）仍与 `docs/abi/syscalls.md` 重复。
- `docs/abi/README.md:4` 说“唯一事实来源仍是 `src/user-abi` 与 `docs/DESIGN.md` §5.7；本目录是审计视图”，`docs/DESIGN.md:374` 又说 `docs/abi/` 是“唯一细节来源”。

**影响**

- 改语义仍需同步两处，漂移风险降低但未消除；读者不清楚语义以 `syscalls.md` 还是 `DESIGN` 为准。

**建议**

- 统一表述为“编码以 `snake-user-abi` 为准，语义细节以 `docs/abi/` 为准，`DESIGN` §5.7 只留边界承诺与失败语义”；把 `:433`/`:440`/`:447` 的细节句压成引用（保留边界承诺、失败语义与强制方式）。

### R-P3-2 小缺口（P3）

- `docs/abi/syscalls.md:191`：`MAP_FIXED` 替换多个既有映射时若中途 `ENOMEM`，是否回滚旧映射未定义。
- `docs/abi/syscalls.md:154` / `docs/abi/structs.md:122`：`O_TRUNC` 无写权限已定 `EINVAL`，但 `O_APPEND` 与 `O_RDONLY` 组合未定义。
- `docs/abi/syscalls.md:332`：`SYS_POLL` 正超时的计时精度未写（是否与 `SYS_SLEEP_MS` 一样为 `TICK_HZ` tick 精度）。

**建议**：7c 前在对应条目各补一句即可。

## 处理状态（7.0.4 复审）

> 本表跟踪 7.0.4 复审条目；修复时同步 `docs/abi/`、`snake-user-abi` 与 `docs/DESIGN.md` 对应条目，并在备注中写明提交。
> 处理结论：**全部 10 条已在 7.0.5 收口**（提交见 `git log --grep 7.0.5`）；下方正文保留复审时的证据与建议，作为历史记录，不再代表当前契约。当前契约以 `docs/abi/` 与 `docs/DESIGN.md` §5.7/§6 为准。

| 编号 | 级别 | 状态 | 备注（7.0.5 处理方式） |
| --- | --- | --- | --- |
| R-P1-1 | P1 | 已修复（7.0.5） | 采用“`SYS_PIPE` 增加 flags 参数”：签名 `pipe(*mut [i32; 2], flags)`，允许 `O_NONBLOCK`（设在两端打开文件描述上）与 `O_CLOEXEC`（设在两个描述符上），未知位 `EINVAL`；`syscalls.md`/`structs.md`/`syscall.rs`/`C-IPC-1`/`C-SYS-1.4`/`ROADMAP` 同步；ABI 尚未实现，`USER_ABI_VERSION` 保持 1 |
| R-P1-2 | P1 | 已修复（7.0.5） | 采用“允许短读、可拆开”：删除“按键字节整体入队、不拆开转义序列”，`/dev/console` 读为字节流（返回值可小于 `len`、可只含转义序列前缀，调用方用增量状态机拼装；`len == 0` 返回 0 且不消费；无行规程/规范模式/termios）；写方向无输出转义状态机（字节逐个按表处理，`0x1B` 忽略） |
| R-P2-1 | P2 | 已修复（7.0.5） | `validate_user_elf()` 按 name+type 只统计 SnakeOS ABI note 并要求恰好一条（其他 note 忽略，头/体仍越界检查）；`arch/x86_64.md` 的 `p_align` 改为 `0/1/4/8` 之一（链接器产物 1，占位 ELF 4），与实现一致 |
| R-P2-2 | P2 | 已修复（7.0.5） | `check_fixtures.py` 解析 `user.ld` 的 `.note.snakeos.abi` 中 `LONG(...)` 值并与 crate/`mkuser.py` 的 namesz/descsz/type/name/desc 逐项比对（用户夹具 14→15 项）；`DESIGN` 措辞与实现一致 |
| R-P2-3 | P2 | 已修复（7.0.5） | `check_abi_docs.py` 强制每个 `pub struct` 具备 `size_of!`、`align_of!` 与覆盖全部文档字段的 `offset_of!` 断言（缺失报错；`PipeFds` 别名仅核对大小与字段连续性）；校验 `SYS_*` 编号在 `1..=SYSCALL_MAX` 连续无重复；`CONST_RE` 匹配任意拼写 `pub const`，非整数类型统一报错；负向测试（缺 `offset_of!`/缺 `align_of!`/号表留空洞/小写常量未登记/非整数常量类型/`user.ld` desc 改动）全部捕获 |
| R-P2-4 | P2 | 已修复（7.0.5） | `SYS_POLL` 的 `Users` 行改为“`sh`（控制台输入，7f；子进程回收用阻塞 `SYS_WAIT`）”，与 What/C-PROC-1.2 一致 |
| R-P2-5 | P2 | 已修复（7.0.5） | 明确 `len == 0` 一律返回 0（不消费、不触碰设备），其余 `/dev/input` 读 `len < 24` 返回 `EINVAL`；`syscall.rs`/`syscalls.md`/`structs.md`/`C-SYS-1.4` 同步 |
| R-P2-6 | P2 | 已修复（7.0.5） | 措辞改为“集合包含内核实际会产生或明确保留的错误码（保留项在表中注明）”，`structs.md` 与 `errno.rs` 模块/`ALL` 注释同步 |
| R-P3-1 | P3 | 已修复（7.0.5） | 权威划分统一为：编码以 `snake-user-abi` 为准、逐条语义以 `docs/abi/` 为准、`DESIGN.md` §5.7 只留边界承诺/失败语义/强制方式（`DESIGN` 引言、`docs/abi/README.md`、`syscalls.md` 同步）；`C-SYS-1.4/1.5/1.6` 细节句压缩为引用 |
| R-P3-2 | P3 | 已修复（7.0.5） | `MAP_FIXED` 替换原子化（中途 `ENOMEM` 时原有映射全部不变）；`O_APPEND` 未带写权限 `EINVAL`；`SYS_POLL` 正超时按 `TICK_HZ` tick 计时（与 `SYS_SLEEP_MS` 同粒度，可能多等至多一个 tick）；`syscalls.md`/`syscall.rs`/`structs.md`/`DESIGN` 同步 |

---

## 7.0.5 复审（阶段 7.0.5，收口确认）

> 复审基线：`HEAD fc3b2bf`（`docs(abi): resolve 7.0.4 re-review (pipe flags, console byte stream, ABI note/guard hardening) (7.0.5)`）
> 评审范围：7.0.5 全部 15 个改动文件；实测 `python scripts/check_abi_docs.py`（`26 syscalls (testing=26), 32 errno, 115 constants, 5 struct layouts`）与 `python scripts/check_fixtures.py`（15 项用户夹具）均 PASS；抽查 `build/user/*.ELF` 的 `PT_NOTE p_align`（`INIT`/`SH`/`SNAKE` 为 1、占位 `HELLO.ELF` 为 4），与 `docs/abi/arch/x86_64.md` 一致。
> 方法：逐条核对 7.0.4 复审 10 条的落地质量；核对新增语义与守卫是否自洽、是否有新引入的空白；检查文档状态文字与实现/契约是否同步。
> 级别：同前；本轮**无 P0–P2 级新问题**，仅 6 条 P3（文档残留、实现前可补的边界细节、守卫健壮性）。

### 总评

7.0.5 把 7.0.4 复审的 10 条全部真实收口，且处理方式合理：`SYS_PIPE` 增加 `flags` 让管道非阻塞/`CLOEXEC` 在 ABI 内可达（`testing` 级、尚无实现，`USER_ABI_VERSION` 保持 1 与稳定性规则自洽）；`/dev/console` 读改为可拆分的字节流（与 POSIX 终端一致，消除了“不拆开”与短读的矛盾）；`validate_user_elf()` 只统计 SnakeOS note、`p_align` 与实现统一；`check_fixtures.py` 真正解析 `user.ld` 的 `LONG(...)` 值；`check_abi_docs.py` 强制 `align_of!`/`offset_of!` 断言齐全、校验号表连续、`CONST_RE` 识别任意拼写；`DESIGN` §5.7 复述压缩、权威划分统一。按代码路径逐项核对，守卫声称捕获的负向情形（缺 `offset_of!`/缺 `align_of!`/号表空洞/小写常量/非整数常量/`user.ld` desc 改动）均会报错。

本轮仅剩文档状态残留与几处实现前值得写清的边界，均不阻塞进入 7a。

### 问题索引（7.0.5 复审）

| 编号 | 问题 | 级别 | 影响阶段 |
| --- | --- | --- | --- |
| S-P3-1 | 文档状态残留：`docs/abi/README.md:25` 仍写“阶段 7.0.4”；`docs/ABI-REVIEW.md:9` 原写“7.0.4 复审为当前待处理条目（10 条）”（两处均已随本次追加修正） | P3 | 7.0.6 |
| S-P3-2 | `docs/ROADMAP.md:350`（7e）的 `/dev/input` 仍写 `len < 24` 返回 `EINVAL`，漏了 `len == 0` 返回 0 的例外 | P3 | 7e |
| S-P3-3 | `SYS_OPEN` / `SYS_PIPE` 的 `flags` 位宽未定义（按 `u32` 低 32 位还是 64 位全检） | P3 | 7c |
| S-P3-4 | `SYS_PIPE` 失败原子性与校验顺序未写；`SYS_READ`/`SYS_WRITE` 的 `len == 0` 与 `EBADF` 优先级未写 | P3 | 7c / 7f |
| S-P3-5 | `check_fixtures.py` 的 note 期望值硬编码 `namesz=8`/`descsz=4`，name padding 却动态计算 | P3 | 7.0.6 |
| S-P3-6 | 守卫负向行为无自动化自测（仅人工验证），仓库内无守卫自测入口 | P3 | 7a 可选 |

### S-P3-1 文档状态残留（P3）

**证据**

- `docs/abi/README.md:25`：“**当前策略（阶段 7.0.4，`USER_ABI_VERSION = 1`）**”，7.0.5 后阶段号已过期。
- `docs/ABI-REVIEW.md:9`（本轮追加前）：“文末‘**7.0.4 复审**’为当前待处理条目（10 条）”，而第 3 行与文末表已改为 7.0.5 全部收口。

**影响**

- 读者/后续评审按阶段号或“待处理”字样会误判当前状态；不影响契约数值。

**建议**

- `docs/abi/README.md:25` 改为“阶段 7.0.5”或去掉阶段号只留 `USER_ABI_VERSION = 1`；`docs/ABI-REVIEW.md:9` 已随本次追加改为三轮说明。**两处已在本次追加中同步修正**（`docs/abi/README.md:25` → 阶段 7.0.5，`:70` 同步补 7.0.5 复审）。

### S-P3-2 `ROADMAP` 7e 的 `/dev/input` 表述落后于契约（P3）

**证据**

- `docs/ROADMAP.md:350`（7e 清单）：“`/dev/input`（读返回整条 `InputEvent`，`len < 24` 返回 `EINVAL`，无事件阻塞/`-EAGAIN`）”。
- 现行契约：`docs/abi/syscalls.md:143`、`docs/abi/structs.md:88`、`src/user-abi/src/syscall.rs:88-102` 均为“`len == 0` 返回 0；其余 `len < 24` 返回 `EINVAL`”。

**影响**

- 7e 按 `ROADMAP` 清单实现时容易把 `len == 0` 也写成 `EINVAL`，与契约/`sh` 的零长度探测冲突（契约文档本身正确，属清单同步遗漏）。

**建议**

- 改为“读返回整条 `InputEvent`，`len == 0` 返回 0，其余 `len < 24` 返回 `EINVAL`，无事件阻塞/`-EAGAIN`”。

### S-P3-3 `SYS_OPEN` / `SYS_PIPE` 的 `flags` 位宽未定义（P3）

**证据**

- `docs/abi/syscalls.md:152`（`SYS_OPEN` 的 `flags`）、`:246`（`SYS_PIPE` 的 `flags`）、`:190`（`SYS_MMAP` 的 `prot`/`flags`）只写“未知位返回 `EINVAL`”，未写参数取寄存器低 32 位（`u32`，与 `types.rs` 的 `O_*` 类型一致）还是按 64 位全检。
- `docs/DESIGN.md:419`（`C-SYS-1.2`）只规定了 fd 按 `i32` 符号扩展、`SYS_WAIT` 首参按 `i64`、`SYS_POLL` 的 `timeout_ms` 按 `i64`，未提 `flags`。

**影响**

- 7c 分发器需临时决定：用户传 `0x1_0000_1000` 时是按 `O_NONBLOCK` 接受（截断）还是按未知位 `EINVAL`；不同选择会变成事实 ABI。

**建议**

- 在 `C-SYS-1.2` 与 `syscalls.md` 总览各补一句：“`flags`/`prot` 参数按 `u32` 取低 32 位，高 32 位不参与检查（或高 32 位非零返回 `EINVAL`，二选一）”。

### S-P3-4 `SYS_PIPE` 失败原子性、错误优先级与 `len == 0` 校验顺序（P3）

**证据**

- `docs/abi/syscalls.md:246-249`（`SYS_PIPE`）：未写 `flags` 非法且 `fds` 指针非法时的报错顺序；未写 FD 表只剩一个空位或环形缓冲 `ENOMEM` 时是否保证不安装任何 fd（整体失败）。
- `docs/abi/syscalls.md:143`（`SYS_READ`）与 `:133`（`SYS_WRITE`）：`len == 0` 返回 0（读侧写“不触碰设备”），但未写 `fd` 无效时返回 0 还是 `EBADF`（是否先做 fd 校验）。

**影响**

- 7c/7f 实现可能留下半分配的 fd 或对 `read(badfd, buf, 0)` 返回不一致；`sh`/libc 的探测路径可能依赖其中一种。

**建议**

- 补：“`SYS_PIPE` 失败不安装任何 fd（FD 表不足 `EMFILE` 时不占用槽位）；`flags` 校验先于指针拷贝”或相反顺序；`len == 0` 仍先校验 `fd`（无效返回 `EBADF`）再返回 0，或明确“`len == 0` 不检查 fd 直接返回 0”。

### S-P3-5 `check_fixtures.py` 的 note 期望值硬编码（P3）

**证据**

- `scripts/check_fixtures.py` 的 note 检查：`padded = note_name + ...` 动态计算 name 的 4 字节对齐长度，但 `expected_longs = [8, 4, note_type, *struct.unpack(f"<{len(padded) // 4}I", padded), abi_version]` 把 `namesz`/`descsz` 写死为 8/4。

**影响**

- 若 `ABI_NOTE_NAME` 长度变化（crate/mkuser/`user.ld` 同步修改时），守卫会因期望的 `namesz=8` 误报失败（属于误报，不会漏报）。

**建议**

- 改为 `expected_longs = [len(padded), 4, note_type, ...]`（`descsz` 仍为 4），或同时校验 `len(note_name) == 8` 并保留硬编码。

### S-P3-6 守卫负向行为缺少自动化自测（P3，可选）

**证据**

- `docs/ABI-REVIEW.md`（7.0.4 复审处理表）与 `docs/ROADMAP.md`（7.0.5 完成标准）称“负向测试（缺 `offset_of!`/缺 `align_of!`/号表留空洞/小写常量未登记/非整数常量类型/`user.ld` desc 改动）全部捕获”，但仓库内没有对应的守卫自测脚本，`scripts/check.ps1` 只运行正向守卫。

**影响**

- 守卫逻辑后续改动（如正则或分支重构）可能悄悄退化，人工验证结论无法在回归中复现。

**建议**

- 可选：给 `check_abi_docs.py`/`check_fixtures.py` 加 `--selftest`（在临时目录复制 `src/user-abi` 与 `docs/abi`，逐项注入上述 6 种破坏并断言非零退出），或由 `check.ps1` 增加一步负向检查。

## 处理状态（7.0.5 复审）

> 本表跟踪 7.0.5 复审条目；修复时同步对应文档并在此写明。均为 P3，不阻塞 7a。
> 处理结论：**全部 6 条已收口**（S-P3-1 随复审文档更新，S-P3-2..S-P3-6 在 7.0.6 修复，提交见 `git log --grep 7.0.6`）；下方正文保留复审时的证据与建议，作为历史记录，不再代表当前契约。

| 编号 | 级别 | 状态 | 备注（7.0.6 处理方式） |
| --- | --- | --- | --- |
| S-P3-1 | P3 | 已修复（复审文档更新） | `docs/ABI-REVIEW.md:9` 改为三轮说明；`docs/abi/README.md` 阶段号改为 7.0.5（7.0.6 再同步为 7.0.6）、关系节补 7.0.5 复审 |
| S-P3-2 | P3 | 已修复（7.0.6） | `docs/ROADMAP.md` 7e `/dev/input` 改为“读返回整条 `InputEvent`，`len == 0` 返回 0，其余 `len < 24` 返回 `EINVAL`，无事件阻塞/`-EAGAIN`”，与 `docs/abi/` 契约一致 |
| S-P3-3 | P3 | 已修复（7.0.6） | 采用“取低 32 位、高位忽略”：`C-SYS-1.2` 与 `syscalls.md` 总览新增“参数位宽”条（`flags`/`prot`/`request`/`whence`/`clock_id` 按 `arg as u32` 取低 32 位；fd 取低 32 位按 `i32`；`SYS_WAIT` 首参/`timeout_ms`/`offset` 按完整 64 位 `i64`），`structs.md` 标志节与 `syscall.rs` 模块文档同步 |
| S-P3-4 | P3 | 已修复（7.0.6） | `SYS_READ`/`SYS_WRITE` 的 `len == 0` 仍先校验 `fd`（无效或方向不符 `EBADF` 优先），有效则返回 0 且不触碰缓冲区或设备；`SYS_PIPE` 校验顺序定为 `flags`（`EINVAL`）→ FD 表空位（`EMFILE`）→ 缓冲分配（`ENOMEM`）→ 写出 `[read_end, write_end]`（`EFAULT`），任一失败不安装任何 fd、不占槽位、不泄漏缓冲（写出失败回滚）；`C-SYS-1.4`/`C-IPC-1`、`syscalls.md` 指针表与逐条契约、`syscall.rs` 同步 |
| S-P3-5 | P3 | 已修复（7.0.6） | `check_fixtures.py` 的 note `namesz` 改为 `len(padded)`（由 `ABI_NOTE_NAME` 推导），仅 `descsz` 保留 4 |
| S-P3-6 | P3 | 已修复（7.0.6） | `check_abi_docs.py` 与 `check_fixtures.py` 新增 `--root`/`--selftest`：临时目录复制最小输入集，基线须通过，再注入缺 `offset_of!`/缺 `align_of!`/`SYS_*` 号表空洞/小写常量未登记/非整数常量类型/`user.ld` desc 改动 6 种破坏并断言非零退出与预期报错；`check.ps1` 在两个正向守卫后各运行一步 `--selftest` |
