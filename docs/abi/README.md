# SnakeOS-rs 用户态 ABI 文档（可审计契约）

> 本目录把“内核承诺给用户态什么”从代码里的隐式约定变成可审计、可测试、可演进的显式契约。
> **权威划分**：编码（syscall 号、errno 值、结构体布局、标志位、常量、稳定性函数）以 `src/user-abi`（`snake-user-abi`）为准；逐条语义（契约、字符语义、错误条件、指针安全前提）以本目录（`syscalls.md`/`structs.md`/`arch/x86_64.md`）为准；`docs/DESIGN.md` §5.7 只保留边界级承诺（编号 `C-xxx`）、失败语义与强制方式。本目录同时是面向调用方与评审者的**审计视图 + 稳定性声明**。
> **文档不脱节**：`scripts/check_abi_docs.py` 在每次 `scripts/check.ps1` 回归里解析本目录**表格与逐条契约**，与 `src/user-abi` 逐项比对：常量表的每个数值对应 crate 的整数 `pub const`（未知常量、未登记常量、冲突值都报错）；`syscalls.md` 总表的编号/名称/稳定性/签名/错误码与 `syscall.rs` 常量、`syscall_name()`、`syscall_stability()`（由同一张 `define_syscalls!` 表生成，含参数顺序和类型）一致，且 `SYS_*` 编号在 `1..=SYSCALL_MAX` 连续、无重复；逐条契约的标题名称、`Stability`、`Errors` 与总表互查；`structs.md` 的每个结构体大小/对齐/字段偏移与 `size_of`/`align_of`/`offset_of!` 断言一致且字段连续（无隐式 padding），每个 `pub struct` 必须存在 `align_of!` 断言且 `offset_of!` 覆盖全部字段（缺失直接报错，不再静默跳过）。两个守卫都带 `--selftest` 负向自测并由 `check.ps1` 在正向检查后运行：`check_abi_docs.py` 在临时目录注入 9 个负向用例（缺 `offset_of!`、缺 `align_of!`、号表空洞、小写常量未登记、非整数常量类型、共享按键判别值漂移、指针截断、遗漏偏移溢出错误、缺失 `repr(C)`）并断言全部拒绝；`check_fixtures.py` 注入 `user.ld` ABI note desc 改动并断言拒绝。此外 `check_abi_docs.py` 交叉核对 `types/input.rs` 的 120 个 `KEY_*` 与 `src/logic/src/input.rs` 的 `#[repr(u8)]` `Key` 显式判别值（双向集合与数值完全一致），`check_fixtures.py` 比对 `MAX_USER_IMAGE`/`MAX_USER_VM_PAGES` 与 `tools/mkuser.py` 同名常量并检查用户 ELF 配额。**正文叙述性文字不在自动校验范围内**，因此正文不写易变计数（契约文档不写死易变事实，C-DOC-1）。

## 目录

| 文件 | 内容 |
| --- | --- |
| [`syscalls.md`](syscalls.md) | 系统调用总表（编号 / 名称 / 稳定性 / 签名 / 返回 / 错误码）、指针参数安全前提表、逐条契约（What / 参数 / 返回 / 错误码 / Safety / Users） |
| [`structs.md`](structs.md) | 跨边界结构体精确布局（偏移 / 大小 / 对齐 / 字段，含 `PollFd`）、标志与常量表、退出状态编码表、errno 表 |
| [`arch/x86_64.md`](arch/x86_64.md) | x86-64 寄存器 ABI、`SYSCALL`/`SYSRET` 语义、用户地址空间布局、初始栈与 auxv、资源上限、ABI 版本 |

## 稳定性分级

每个接口都必须能回答“用户态程序能不能依赖它”。分级与 `snake_user_abi::syscall::Stability` 一一对应：

| 等级 | 含义 | 变更规则 |
| --- | --- | --- |
| `stable` | 承诺向后兼容，用户态可以依赖 | 只能新增接口或 bump `USER_ABI_VERSION`；不得改数字、布局或语义 |
| `testing` | 已定义、可实现，但仍可能调整 | 用户态使用需自担风险；任何调整必须在同一提交更新本目录与 `snake-user-abi` |
| `deprecated` | 仍可用，已计划移除 | 条目必须写明**替代路径**与**移除条件**；不得新增调用方 |

**当前策略（阶段 7.1.8，`USER_ABI_VERSION = 1`）**：所有已定义的系统调用都是 `testing`（`snake_user_abi::syscall::syscall_stability(nr)` 为每个编号单独给出 `Some(Testing)`，未定义号为 `None`），因为尚无真实用户态负载。**提升规则**：阶段 8.7 起，一旦某个常驻用户程序（`init`/`sh`/`snake` 或 `libc` 封装）真实依赖某个 syscall，就在同一提交里把它在 `syscalls.md` 标为 `stable` 并把 `define_syscalls!` 的对应条目改为 `Stable`（守卫逐行核对两者）；此后对该调用的破坏性变更必须走 `USER_ABI_VERSION` 升级。

错误码（`errno`）、结构体布局、标志位与地址空间常量属于**编码层契约**：它们与 `USER_ABI_VERSION` 绑定，任何改动都是 ABI 破坏（bump 版本 + 重建全部用户二进制），不按 syscall 单独分级；本目录把它们统一登记为 `testing`（数值已冻结、集合仍可能随 8–9.9 增补新错误码——**新增**错误码不算破坏，**改值**才算）。

### 7.1.8 修订标准

1. 先确定硬件能实现的权限与返回路径，再承诺用户可观察的行为。
2. 每个调用写清参数位宽、失败时的副作用、可否短传输及重试条件。数值、布局、稳定性和原有 Rust 导入路径保持兼容。
3. 每项规则标明验证层次。宿主测试冻结纯规则，文档守卫核对声明，只有运行真实用户程序后才能证明内核兑现了契约。

本次保留版本 1。修订涉及尚未实现的 `testing` 语义，未更改已有二进制编码。阶段 7 继续要求 ELF note 精确匹配，尚不提供跨版本兼容层。

### 为什么暂时没有 `stable/` 与 `testing/` 子目录

Linux 用 `stable/`、`testing/`、`obsolete/`、`removed/` 分目录，是因为它有几十年累积、数千个接口、且同一时刻混着四种状态。SnakeOS 阶段 7 的 syscall 数量很少且**全部**是 `testing`：按状态拆目录只会得到空目录。这里改为“单文件 + 每行一个稳定性列”，等第一批接口晋升 `stable` 时再按状态拆目录（`check_abi_docs.py` 只依赖表格的列语义，拆目录不需要改守卫）。

## syscall 条目字段（`syscalls.md`）

| 字段 | 含义 |
| --- | --- |
| **What** | 一句话描述该调用做什么 |
| **Args** | 参数顺序与寄存器（`rdi`、`rsi`、`rdx`、`r10`、`r8`、`r9`），以及类型/范围约束 |
| **Returns** | 成功返回值；永不返回的调用要注明 |
| **Errors** | 契约明确列出的 `-errno` 集合及触发条件（错误码本身就是 ABI，用户态会按它分支） |
| **Safety** | 指针参数的归属、内核校验方式、不满足时的错误码（对应内核侧 `copy_from_user`/`copy_to_user` 的安全前提） |
| **Users** | 计划或实际依赖它的用户态组件（便于变更时知道要通知/重建谁） |
| **Stability** | `stable` / `testing` / `deprecated` |

Linux `Documentation/ABI/` 里的 `Date`/`KernelVersion`/`Contact` 字段本目录不逐条记录：SnakeOS 尚未发布版本号，提交历史（`docs/HISTORY.md`）与 `USER_ABI_VERSION` 已能定位引入点。

## 跨边界类型的 Rust 规则（`structs.md` 的前提）

1. **`#[repr(C)]` 是硬性前提**：任何跨内核/用户边界的结构体必须标注 `#[repr(C)]`（当前 `Stat`、`TtySize`、`PollFd`、`InputEvent`；`PipeFds` 是 `[i32; 2]` 别名）。没有 `#[repr(C)]` 的 Rust 类型（`&str`、`Vec<T>`、`Option<T>`、`Result<T, E>`、普通 `enum`）不得出现在 syscall 参数或返回结构中。
2. **字段类型只用定宽整数与裸指针**：`u8`/`u16`/`u32`/`u64`/`i32`/`i64`/`usize` 与 `*mut`/`*const`；C 侧等价声明写在 `structs.md` 的每个结构体条目里。
3. **padding 规则**：当前所有跨边界结构体字段自然对齐、无隐式 padding（`structs.md` 的偏移表连续，`check_abi_docs.py` 核对偏移与 `offset_of!` 断言）。若未来引入 padding：内核写出前必须整体 `zeroed` 再填充（不得把内核栈/堆的未初始化字节拷给用户态），用户传入的结构体中的 padding 不得被内核读取；padding 永不具有语义。
4. **所有权**：`Stat`、`TtySize`、`PipeFds`、`InputEvent` 是**内核写出**（内核整体写入，不读调用方旧内容）；`PollFd` 是唯一的**用户传入**结构体（调用方填 `fd`/`events`，内核只读这两个字段、只写回 `revents`）。其余输入只经标量参数、`(ptr, len)` 缓冲区与嵌套 `argv` 指针数组。

## 指针参数与 untrusted 数据

- 内核按 [用户复制与传输提交规则](syscalls.md#指针参数安全前提表) 检查地址范围、VMA 访问方向和各级页表权限。合法的按需零页和 COW 写入须先解析。不得直接解引用不可信的用户指针。
- 非法地址依调用返回 `EFAULT` 或已完成的传输量。零长度、不使用的指针、错误优先级及物化失败分别按对应契约处理。

## 维护流程（改 ABI 时按顺序）

1. 改 `src/user-abi`（常量/布局/文档注释）与对应的冻结测试（`*_are_frozen` 等）；需要破坏兼容时 bump `USER_ABI_VERSION`。
2. 同步本目录表格与条目（`syscalls.md` / `structs.md` / `arch/x86_64.md`）；稳定性变化同时改 `define_syscalls!` 的对应条目，新增/修改错误码时同步总表错误列与逐条契约的 `Errors` 行。
3. 同步 `docs/DESIGN.md` §5.7 与 `docs/ROADMAP.md` 对应阶段清单。
4. 跑 `scripts/check.ps1`：`scripts/check_abi_docs.py` 失败即回归失败，说明文档、crate、断言三者有漂移。

## 与其它文档的关系

- `docs/DESIGN.md` §5.7：**规范条文**（边界/承诺/失败语义/强制/状态），契约编号 C-MEM-5、C-PROC-1/2、C-SYS-1/2、C-USER-1、C-IO-1、C-IPC-1。
- `docs/ABI-REVIEW.md`：7.0.3 评审（13 条，已在 7.0.4 收口）、7.0.4 复审（10 条，已在 7.0.5 收口）与 7.0.5 复审（6 条 P3，已在 7.0.6 收口）的条目、证据、修复建议与处理状态；每轮评审后更新。
- `docs/REVIEW-2026-12-24.md`：结构专题（S-1..S-7）与用户态 ABI 专题（U-1..U-8）评审；U-1..U-8 与 `_start` 对齐补充已在阶段 7.1.0 收口（用户选定 `brk`/`mmap` 改为按需分页承诺），S 各项分 7.1.1–7.1.3 批次处理，状态表见该文件。
- `docs/ROADMAP.md`：阶段 7.0.3–7.1.0 的落地清单与 7.2–10 实现顺序。
- `docs/HISTORY.md`：逐提交记录。
