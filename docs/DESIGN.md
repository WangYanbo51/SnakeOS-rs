# SnakeOS-rs 内核设计契约（v0.2）

> 本文是**规范**：只写“必须成立什么”和“靠什么保证”。实现证据只以符号名、测试名、
> `[report]` key 引用，不写行数与计数；现状偏差与债务编号见 `docs/REVIEW.md`（P0–P3）。
> 基线：代码 `f4e41cf` 起（含 2026-12-22 P0-1/P0-2 修复、2026-12-23 评审批量修复、P0-3 共享 `IrqLock` 与调度器迁移、P0-4 `input/` 与 `arch/cpu/` 拆分、P1-3 中断驱动 I/O 完成、P1-4 侵入式等待队列、P1-5 持久化 flush、P1-8 分块/降级分配、P2-3 清零契约、P2-5 demo 接口收敛、P3-2 局部刷新、P3-6 完整键码模型、P1-9 构建与验证结构、P2-1 driver data 与多实例统一、P2-4 错误上下文与吞错审计、阶段 7.0 的 `snake-user-abi` 共享 ABI crate 与进程/系统调用契约、阶段 7.1.0 的按需分页/`SYS_FCNTL`/`KEY_*` ABI 契约收口、阶段 7.1.1 的守卫加固/链接与 BIOS 布局归属/同步原语与锁顺序声明，见 `docs/ROADMAP.md`）。修改契约须同步更新条目、§6 状态汇总与 §9 变更记录。
>
> 状态用语：**已强制**（有自动检验且当前满足）、**部分强制**（有检验但覆盖不全或
> 实现有偏差）、**未强制**（仅为约定/愿望）、**声明**（范围限制，不是承诺）。

## 1. 全局前提

以下契约均以这些前提成立为条件；前提变化（如引入 SMP、用户态）时相关契约必须重新评审；用户态自阶段 7 起纳入范围，相关契约见 §5.7。

- **G1** 单核；内核 ring 0 + 用户 ring 3（阶段 7 起，见 §5.7）；无 SMP、无 POSIX 兼容层（仅 §5.7 声明的子集）；`snake-demo` 在 9 迁移前仍与内核同地址空间链接。
- **G2** x86-64、4 KiB 页；内核加载在固定物理地址，启动早期建立直接映射；QEMU 为回归夹具，真机为补充验证。
- **G3** 进入 `kmain` 时 IF=0；GDT/IDT、页表、ACPI 解析等只能在关中断下完成的初始化在开中断前结束。
- **G4** 生产构建不带 `selftest` 特性；回归构建带 `selftest`。写盘策略必须与 `selftest` 正交（见 C-FS-1）。
- **G5** 固件只通过 `BootConfig` 交接一次；此后内核不调用固件服务。

## 2. 四条支柱

### 2.1 自持 —— 内核进入后完全掌握自己的运行时

引导层只交接一次最小 `BootConfig`；从 `_start` 第一行起，栈、页表、中断、时钟、内存、
调度、设备访问全部由内核建立并持有；产品路径不依赖固件服务，也不直接读写宿主测试通道。

- 检验契约：C-ABI-2、C-MEM-4、C-DEV-1。
- 自检：去掉固件与 loader 之后，它还能独立工作吗？

### 2.2 明约 —— 组件之间只有有名字、可检验的契约

跨组件边界必须有明确的数据布局、所有权与失败语义；能用编译期断言或结构化输出检验的，
不靠口头约定和日志文案。每条契约都必须能回答：“违反它时，哪个断言会红？”

- 检验契约：C-ABI-1、C-LAYER-*、C-OWN-*、C-FS-*、C-TEST-1。
- 自检：这个边界有名字、有类型、有失败语义吗？

### 2.3 双轨 —— 同一套内核，兼容后端与现代后端长期并存

每种硬件能力只定义一次接口，底层保留兼容后端与现代后端；两套后端都进入同一条回归，
且可以按启动契约强制选择。

- 检验契约：C-ABI-3、C-TEST-3。
- 自检：这个能力有没有两套后端？能否分别强制选择？两套都在同一份回归里吗？

### 2.4 自证 —— 正确性靠可执行的检验，不靠口头保证

关键不变量必须有可执行的验证手段：编译期断言、开发期自测、结构化报告、回归链路；
失败要响亮。

- 检验契约：C-TEST-2、C-TEST-4、C-TEST-5、C-MEM-4、C-DEV-3。
- 自检：不看代码，我们怎么知道它是对的？错了是响亮失败还是带病继续跑？

## 3. 冲突时的优先级

1. **正确性与真机安全** 高于功能：不破坏设备状态；强制后端失败即停机；写盘策略独立于测试开关。
2. **明约** 高于便利：宁可改结构，也不留隐式约定（`fw_cfg` 移出内核、ABI 编译期断言、所有权单一）。
3. **双轨** 高于新功能：每阶段先让两条引导路径与两套后端都进回归。
4. **自证** 在开发构建中高于启动速度；生产构建只初始化，自测不编译。
5. **自持** 高于复用现成：自建分配器、调度器、同步原语、PCI 访问与图形，不把核心运行时交给固件或外部依赖。

## 4. 反目标与检验方式

| 反目标 | 检验方式 | 现状 |
| --- | --- | --- |
| 不在 `ExitBootServices` 后调用固件服务，不借固件栈/页表 | 评审约定（可补“内核源码不得出现 0x510/0x511”grep） | 符合，未自动检查 |
| 不把测试通道留在产品路径 | 评审 / 可补 `cfg` 检查 | 符合：`edu`、自测入口、`diag` 模块、xHCI 诊断记录与样本缓冲、PS/2 诊断计数器与访问器、`log::dropped`、`apic::x2apic_enabled`、`HidMapDecoder` 诊断方法均 `cfg(feature = "selftest")`；生产构建无 selftest 报告键、无诊断输出，0 警告 |
| 不静默降级、不吞错 | `error::Kind` 分支评审；`error::best_effort()` 标注；ACPI 失败逐条记录 | 符合：`Error` 带 64 字节内联动态上下文，关键失败点附加上下文；`let _ =`/`unwrap_or` 已逐类审计（尽力而为路径改 `best_effort()` 或注明原因，真实错误向上传播）；clippy 0 警告 |
| 不让演示程序假设内核特权 | 评审 `snake-demo` 的依赖与 `Host` 接口 | 符合：`StorageHost` 只暴露裸字节块 I/O（`read_file`/`write_file`/`storage_writable`）与报告钩子（`on_session`/`on_high_score`）；存档路径、文本格式（`HISCORE_PATH`/`BOOTLOG_PATH`、`parse_first_u32`/`format_counter`）归 `snake-demo` 自身；`[report]` 回调归 `host.rs::KernelHost`；`Host` 仅画布/事件/快照/帧同步 |
| 不在生产启动跑自测 | `cfg(feature = "selftest")` + `selftest!` 宏 | 符合（自测、`edu` 与 `diag` 不编译不运行，生产构建 0 警告） |
| 不把日志文案当测试契约 | `check.ps1` 只断言 `report.json` 与截图差 | 符合：就绪判定使用 `report.json` 的 `kernel.ready=1` + `boot.source`，`entering demo loop` 仅作展示文案 |
| 不破坏设备原有状态 | `pci::selftest`、`edu` MSI/MSI-X 自测 | 符合 |
| 不在中断里打印、绘制或分配 | 评审约定 | 符合：中断分发只计数不打印（C-LAYER-3）；`arch/cpu/crash.rs` 异常路径改用 COM1 `crash_*` 直写，不经 `log`/控制台 |
| 现阶段不引入 SMP 与 POSIX 兼容层；用户态自阶段 7 起纳入，但仅限 §5.7 声明的子集 | 全局前提 G1、§5.7 | 符合（声明） |

## 5. 契约清单

每条格式：**边界**（提供方 → 消费方）、**承诺**、**失败语义**、**强制**、**状态**。

### 5.1 启动与 ABI

#### C-ABI-1 引导交接布局与版本固定

- **边界**：UEFI loader / BIOS stage2 → kernel
- **承诺**：`BootConfig` 为 `#[repr(C)]`，字段偏移与大小固定；`BOOT_MAGIC` 与 `BOOT_ABI_VERSION` 必须匹配；引导层只写这一份结构，内核只读这一份结构。
- **失败语义**：magic/版本不匹配不得继续启动（`fatal`）；布局变化必须提升 `BOOT_ABI_VERSION` 并同步两侧断言。
- **强制**：`boot-abi` 的 `offset_of!`/`size_of` 编译期断言 + 入口版本检查；stage2 侧另有一份偏移断言。
- **状态**：已强制（布局）；stage2 的偏移断言与 `boot-abi` 重复维护，列为声明限制（§7）。

#### C-ABI-2 自持运行时

- **边界**：固件 / 引导层 → 内核
- **承诺**：`exit_boot_services` 后不调用任何固件服务、不借用固件栈/页表、不读 `fw_cfg` 端口（0x510/0x511）；运行时资源全部由内核建立并持有。
- **失败语义**：固件残留状态视为前提违约，不在运行时降级适配。
- **强制**：仅评审约定（可补 grep 守卫）。
- **状态**：未强制（约定）。

#### C-ABI-3 启动模式显式传入且可强制选择

- **边界**：loader / stage2 → kernel（经 `BootConfig`）
- **承诺**：`irq_mode`（auto/legacy/apic）、`ps2_mode`、`post_action`、`video` 只经 `BootConfig` 传入；显式要求 `apic` 而 APIC 不可用时停机，不静默退回 PIC；`ps2_mode` 关闭时内核不触碰 8042。
- **失败语义**：强制后端不可用 → `halt_loop`/`fatal`；不静默降级。
- **强制**：`interrupts::init` 的 `ModeHint` 分支；`check.ps1` 的 legacy/APIC/APIC-only 关机重启与 `--no-ps2` 链路；`[report] acpi.*` 等 key。
- **状态**：部分强制（正常路径与后端选择已覆盖；APIC 不可用停机路径无失败注入测试 → REVIEW P1-9）。

### 5.2 模块边界

#### C-LAYER-1 依赖方向

- **边界**：`src/kernel/src` 内各顶层模块
- **承诺**：模块依赖只允许下表方向；`block.rs` 是驱动与文件系统共享的中立块设备接口层；`ui/` 是 UI 消费层，`host.rs` 是 `snake-demo` 的内核适配层，`diag.rs`（仅 `selftest` 构建）是诊断消费层；`input/` 不得依赖 `drivers/`；`ui/` 不依赖 `fs`/`block`/`host`；除 `host.rs`、`diag.rs` 与组装点外任何模块不得依赖 `ui/`；依赖图无环。
- **失败语义**：违反即回归 FAIL。
- **强制**：`check.ps1` 调用 `scripts/check_layers.py`（正向 + `--selftest` 6 个负向用例）：扫描内核全部源码的 `crate::`/`$crate::` 路径（含 `super::` 逐级解析、`as` 别名归一、`pub(crate) use`、子模块本地 `mod` 遮蔽排除）、`crate::{...}` 花括号导入与 `macro_rules!` 展开，按下方依赖表逐边白名单校验（`drivers` 与 `fs` 只共享中立 `block` 接口、不再有 `drivers → fs` 特例，宏只允许展开到 `$crate::log`）；并对 `global_asm!` 中的 `call`/`jmp`/`[rip + SYM]` 目标做符号归属检查（`#[no_mangle]` 项、汇编标签/`.global`、本地 `extern "C"` 声明；跨模块引用仅允许 `entry → main::kmain` 白名单，`arch` 不得引用未在 `arch` 定义或白名单外的符号）；对模块图做环检测；任何越界、跨层汇编符号或环即 FAIL。
- **状态**：已强制（模块图为 DAG，69 文件/16 模块/57 边：`arch` 只依赖 `error` 与 `log`，`mm`/`task`/`input` 单向依赖 `arch`，`mm` 不再依赖 `drivers`，`arch` 不依赖 `input`/`task`/`mm`；`block` 只依赖 `task`/`error`，`fs` 依赖 `block`，`drivers` 不再依赖 `fs`；`ui` 不依赖 `fs`/`block`，demo 适配层独立为 `host.rs`，启动编排为 `boot.rs`；`CURRENT_FX_PTR` 已移为 `arch::cpu::idt` 私有静态、调度器经 `arch::cpu::set_current_fx_ptr` 更新，汇编层不再形成 `arch → task` 链接边；局限：守卫按顶层模块粒度判定，`host`/`boot`/`main` 白名单较宽，`global_asm!` 符号检查为文本提取而非完整汇编语义）。

| 模块 | 允许依赖 |
| --- | --- |
| `log.rs` | 无（仅 core） |
| `error.rs`、`entry.rs` | 无（仅 core/asm） |
| `serial.rs` | `arch/` |
| `arch/` | `error`、`log`（经日志宏；及 core/alloc） |
| `mm/` | `arch/`、`error`、`log` |
| `task/` | `arch/`、`mm/`、`error`、`log` |
| `input/` | `arch/`、`error`、`log` |
| `block.rs` | `task/`、`error`（块设备 trait/注册表/`DeviceId`，中立接口） |
| `fs/` | `block/`、`task/`、`error`、`log` |
| `drivers/` | `arch/`、`block/`、`mm/`、`task/`、`input/`、`error`、`log` |
| `diag.rs`（仅 `selftest` 构建） | `arch/`、`block/`、`drivers/`、`input/`、`error`、`log` |
| `ui/` | `arch/`、`diag/`、`drivers/`、`error/`、`input/`、`log/`、`mm/`、`task/`（不含 `fs`/`block`/`host`） |
| `host.rs` | `arch/`、`block/`、`diag/`、`drivers/`、`error/`、`fs/`、`input/`、`log/`、`mm/`、`task/`、`ui/`（`snake-demo` 内核适配层） |
| `boot.rs` | 组装点与 `BootContext` 启动编排上下文，允许全部（启动顺序与资源快照） |
| `main.rs` | 组装点（入口、日志宏、panic handler），允许全部（`drivers/mod.rs` 属于 `drivers/`，按 `drivers/` 约束） |

#### C-LAYER-2 日志/报告底座独立于 `ui`

- **边界**：`kprint!`/`kprintln!`/`report!` → 所有模块
- **承诺**：宏只调用独立 `log` 底座的写入函数；serial / console 等 sink 由上层注册；宏展开不得引用 `ui::console` 或任何具体 UI 类型；写入不分配、不截断，格式化直接扇出到已注册 sink。
- **失败语义**：无 sink 时丢弃并计数，不 panic；写入不分配。
- **强制**：`scripts/check_layers.py` 禁止 `macro_rules!` 展开到 `$crate::log` 以外的模块；`log.rs` 只依赖 core，`boot.rs` 的 `BootContext::boot` 在启动最早阶段注册 `serial::sink` / `ui::console::sink` 并注入 `arch::cpu::irq_save/irq_restore`。
- **状态**：已强制（`kprint!`/`kprintln!`/`report!` 只调 `log::write_fmt`/`write_line`/`report`；无 sink 时丢弃，`selftest` 构建计入 `log::dropped()` 并由 `diag::boot_summary` 在非零时告警）。

#### C-LAYER-3 中断分发只有注册机制

- **边界**：`arch::interrupts` ↔ 设备驱动 / 调度器 / 输入
- **承诺**：`arch` 只负责中断控制器、向量分配与 EOI；timer/keyboard/mouse/设备向量一律经注册的 handler 或 hook 接入，`arch` 不引用 `input`、`task` 等上层模块。
- **失败语义**：未注册向量只计数/置标志，不在 ISR 打印；注册冲突返回 `Error`。
- **强制**：`scripts/check_layers.py` 依赖表白名单禁止 `arch → input/task/mm`；`arch::interrupts` 只暴露 `set_timer_hook`/`set_keyboard_handler`/`set_mouse_handler`/`set_preempt_hook` 与向量池注册；`interrupts::selftest` 报告 `irq.unhandled`（非零时附 `irq.last_unhandled_vector`）。
- **状态**：已强制（`arch` 不再引用 `input`/`task`；PIT 与 LAPIC timer 编程归 `arch::interrupts`，时钟推进、调度 tick 与抢占点由 `boot.rs`（`BootContext::init_devices_and_interrupts`）注册的 hook 接入；`arch::sync::IrqLock` 是 `arch` 自持的共享 IRQ 临界区原语（`task::sync::SpinLock` 在其上叠加 lock-depth 与误用检测），`arch` 不依赖 `task::sync`；异常处理（`cpu.rs`）改用 COM1 `crash_*` 直写，不经 `log`/控制台（C-IRQ-1）；FPU 上下文切换指针 `CURRENT_FX_PTR` 由 `arch::cpu::idt` 私有持有并只经 `set_current_fx_ptr` 更新，`arch` 的汇编不引用 `task` 符号）。

#### C-LAYER-4 组装点集中

- **边界**：具体驱动/后端 ↔ 子系统
- **承诺**：只有 `boot.rs`（`BootContext` 启动编排上下文）与 `drivers/mod.rs` 负责把具体驱动与后端接起来；`main.rs` 只保留入口、日志宏与 panic handler；驱动线程上下文 bring-up 与轮询经 `Driver` 描述符的 `start_phase`/`start_thread`/`poll` 回调注册，不在 `drivers/mod.rs` 手写驱动名单；子系统之间通过接口/注册表交互，不直接探测对方内部状态。
- **失败语义**：组装失败经 `fatal` 停机并说明阶段。
- **强制**：评审约定；`scripts/check_layers.py` 的依赖表强制下层不反向依赖组装点。
- **状态**：部分强制（日志 sink、BootConfig 校验、内存/分页/ACPI/帧缓冲/堆/线程/PCI 初始化、设备模型、PS/2 初始化、中断 hook 与 `input` 初始化、自测/存储启动与进入 demo 已全部集中在 `boot.rs` 的 `BootContext::boot` 及其方法，纯转发包装已删除；`drivers::init`/`drivers::poll` 只遍历 `DRIVERS` 描述符并按 `start_phase` 调用回调；UI 事件循环 `run_boot_screen_until_enter` 归 `ui::console`；驱动/子系统接口注入仍为评审约定）。

### 5.3 内存与所有权

#### C-MEM-1 物理页账目与实际一致

- **边界**：`mm::mem::PhysAllocator` → 所有物理页消费者
- **承诺**：每个可用内存区域要么进入分配器，要么在启动日志/`[report]` 中明确报告被丢弃；summary 只统计实际入账；无法放置或超限返回错误，不静默返回零可用区。
- **失败语义**：初始化失败返回 `Error` 并由 `main` `fatal`；截断必须可见。
- **强制**：`mem::selftest`（2 MiB 拆分/合并、账目与重复释放检测）；不覆盖区域数超限截断。
- **状态**：已强制（`PhysAllocator::init` 插入时先合并相邻/重叠区间再判断上限，超限区间计入 `mem.dropped_regions`/`mem.dropped_bytes`，summary 只统计实际入账区间并报告 `mem.largest_contiguous_bytes`；连续物理页分配失败时 `heap::grow` 按 `pages/2` 降级到 `need_pages`，`Gfx` 后缓冲按 `MAX_BACK_SEGMENTS` 分段分配并以 `present_rows` 分段呈现）。

#### C-MEM-2 堆与物理分配器不共享可变借用

- **边界**：`mm::heap` 的 `GlobalAlloc` ↔ `with_phys` 闭包
- **承诺**：`with_phys` 只借用物理分配器；闭包内发生堆分配不得形成第二个 `&mut Heap`，该约束由结构保证而非注释。
- **失败语义**：违反即未定义行为，必须使这种写法在编译期或运行期不可达。
- **强制**：`heap::with_phys` 使用独立 `IrqLock<Option<PhysAllocator>>` + `try_lock` 重入保护，堆状态由 `IrqLock<Heap>` 保护，闭包内分配不形成第二个 `&mut Heap`；锁顺序固定为 `HEAP → PHYS`（`HEAP.lock()` 后经 `grow`/`with_phys` 取 `PHYS.try_lock()`），禁止持 `PHYS` 再取 `HEAP`（`with_phys` 文档要求闭包不得堆分配，且 `PHYS.try_lock()` 重入失败返回 `None`，二者共同阻断反序）；`heap::selftest`。
- **状态**：已强制（结构保证，不再依赖注释；`HEAP → PHYS` 为唯一合法锁顺序）。

#### C-MEM-3 页清零责任明确

- **边界**：`PhysAllocator::allocate` → 调用方
- **承诺**：分配器返回的页内容未定义；每个调用方在使用前清零或证明无需清零（栈/DMA 必须清零；堆新段与帧缓冲后缓冲按用途显式声明）。提供 `allocate_zeroed` 或等价接口统一该责任。
- **失败语义**：未清零即使用视为信息泄漏面；接口层不替调用方兜底。
- **强制**：接口注释明确 `allocate` 返回内容未定义；`PhysAllocator::allocate_zeroed` 供需要确定性清零的调用方使用，堆新段（`heap::grow`）与帧缓冲后缓冲（`Gfx` 各段）走该接口；线程栈在 `alloc_stack` 分配后显式清零；DMA 缓冲自测前清零。
- **状态**：已强制（调用方已按用途逐项审计）。

#### C-MEM-4 地址空间保护与 MMIO 隔离

- **边界**：`arch::paging` / `arch::vmem` → 全部内核代码
- **承诺**：内核页表保持 W^X；CPU 支持时启用 SMEP/SMAP；MMIO 只映射到独立窗口（`MMIO_WINDOW_SIZE`），不占用直接映射；`map_at` 只创建新映射，拒绝重叠、地址溢出及跨越非规范地址区间的请求。失败时撤销本次新增的叶映射，允许保留空的中间页表供复用。帧缓冲 WC 仅在 `Kind::Unsupported` 时回退 UC，其余映射错误停机。
- **失败语义**：映射失败 `fatal`；WC→UC 回退必须记录并可通过 `[report] vmem.fb_mem` 观察。
- **强制**：`paging`/`vmem` selftest（含冲突回滚、地址范围）（RO/NX/SMEP/SMAP 故障捕获、2 MiB 拆分/合并）；`boot.rs` 的 WC 回退分支。
- **状态**：已强制。

#### C-OWN-1 渲染目标唯一所有权

- **边界**：`ui::gfx::Gfx` ↔ `ui::console` / `host::KernelHost`
- **承诺**：`Gfx` 同一时刻只有一个所有者或受检借用；console 不保存裸指针；日志输出经 trait/句柄转发，不依赖单线程时序。
- **失败语义**：别名在编译期被拒绝；不得以“时间上错开”作为安全论证。
- **强制**：`ui::gfx::install(gfx, init)` 单所有者安装（写入后立即回调 `init(&mut Gfx)` 初始化 console，之后所有绘制经 `with_gfx`（`IrqLock::try_lock` 的 IF=0 临界区，重入返回 `None`）转发）；`console::attach(g)` 显式接收渲染目标，不反向查询 `gfx`；`KernelHost` 持 `GfxProxy` 而非指针，内核无 `*mut Gfx`。
- **状态**：已强制（编译期无裸指针别名）。

#### C-OWN-2 挂载生命周期不泄漏

- **边界**：`fs::runtime` → `fat32::Fat32` / `BlockCache` / 分区设备
- **承诺**：挂载不通过 `Box::leak` 逃逸生命周期；卷可卸载/重挂；设备句柄以 owned 或 `Arc` 持有。
- **失败语义**：卸载后旧句柄的操作返回 `Error`，不悬垂。
- **强制**：`runtime` 复用 `partition::cached_table` 并挂入共享 `MountTable`，`BlockCache<D>` 按值持有设备；内核无 `Box::leak`。
- **状态**：已强制。

### 5.4 中断、时钟与并发

#### C-IRQ-1 中断/异常上下文不做慢操作

- **边界**：所有 ISR / exception handler → 内核其余部分
- **承诺**：中断与异常处理不绘制、不打印普通日志、不分配；只做清中断、置标志、计数与投递事件；异常路径必须输出时只走不经过 console 的最小裸串口或内存缓冲。
- **失败语义**：违反视为契约破坏（可能二次故障或延迟失控）。
- **强制**：`interrupts::selftest` 报 `irq.unhandled`（ISR 未处理向量只计数）；`arch/cpu.rs` 异常路径只用 COM1 直写 `crash_*` 辅助，不调用 `kprintln!`/`log`。
- **状态**：已强制（中断分发只计数；异常打印不经 `log`/控制台）。

#### C-IRQ-2 中断向量与 handler 所有权单一

- **边界**：`arch::interrupts` ↔ 设备驱动
- **承诺**：向量占用与 handler 注册一步完成（`alloc/free_vector_with_handler`）；向量位图与 handler 表由 `interrupts` 独占；驱动不得绕过注册表直接改 IDT。
- **失败语义**：分配失败返回 `Error`（`Exhausted`/`Conflict`）；释放未占用向量返回错误。
- **强制**：`edu` MSI/MSI-X 自测（两次送达计数、表项回读）；`interrupts::selftest`。
- **状态**：已强制（硬编码路由已随 P0-1 改为注册 hook，见 C-LAYER-3）。

#### C-IRQ-3 I/O 完成由事件唤醒

- **边界**：块设备 / USB 驱动 ↔ `task::sync::Completion` / MSI 向量
- **承诺**：驱动等待完成走中断唤醒（`Completion::wait_timeout` 或等价机制）；轮询只作超时兜底或 legacy 无 MSI 路径；等待超时参数与实现粒度一致。
- **失败语义**：超时返回 `Kind::Timeout`，不得无限等待。
- **强制**：`device::wait_until` 由 `notify_io()` 递增 `IO_GENERATION` 并唤醒等待者（`IO_WAITERS`）；`device::try_enable_msi`/`try_enable_msix` 在 APIC 后端统一分配向量并编程；`xhci`（MSI-X/MSI）、`ahci`（MSI；ISR 回写 `PxIS` 完成位，错误位留给 `issue()` 检查）与 `nvme`（MSI-X 表项 0 优先、MSI 回退；`INTMC` 解除屏蔽、I/O CQ `IEN=1`）的 ISR 均调用 `notify_io()`；`ahci.irq`/`nvme.irq` 报 `msi`/`poll`，`check.ps1` 在 `storage-apic`/`storage-sata`/`uefi-hdd` 断言 `msi`、`bios-hdd` 断言 `poll`。
- **状态**：已强制（APIC 后端三类驱动均中断唤醒；legacy PIC 后端或无 MSI/MSI-X 能力时保留 1 tick 轮询兜底，`irq.unhandled=0`）。

#### C-CONC-1 同步原语等待路径可预测

- **边界**：`task::sync::{SpinLock, Mutex, Semaphore, Completion}` ↔ 所有调用方
- **承诺**：`IrqLock<T>` 与 `Mutex<T>` 仅在 `T: Send` 时允许共享，锁守卫不得跨任务传递。等待/唤醒路径不在关中断临界区内做堆分配；等待队列 FIFO 或有明确公平策略；`unlock` 直接移交所有权，不先清空再唤醒；`wake(tid)` 不线性扫描全部线程。
- **失败语义**：资源不足返回 `Error` 而非 panic；误用（重复释放、未持有释放）由 selftest 检出。
- **强制**：`task::thread::WaitQueue`（TCB 内嵌 `wait_next` 侵入式 FIFO 链）承载 `Mutex`/`Semaphore`/`Completion` 等待队列，入队/出队/唤醒不分配、可在 IF=0/IRQ 调用；睡眠链表双向（`sleep_prev`/`sleep_next`）由 `wake_ref` O(1) 摘除；`Mutex::unlock` 经 `front_tid`+`wake_front` 直接移交所有权；`sync::selftest` 覆盖原语与误用检测（`IrqLock` 非重入，递归获取由 `SpinLock`/`Mutex` 误用检测拦截）；同步原语双轨：`arch::sync::IrqLock` 供 `arch` 内部与跨上下文切换路径使用（`arch` 不得依赖 `task`，切换调度器时 lock-depth 语义不适用，另提供 `lock_irq_off`/`release_irq_off`），`task::sync::SpinLock` 是其薄封装并附加 `thread::lock_depth_enter()` 与重复/IRQ 重入 panic 检测（`try_lock` 仅 selftest）。
- **状态**：已强制（双轨边界与锁顺序见 §7 声明）。

#### C-CONC-2 `join` 阻塞等待

- **边界**：`task::thread::join` ↔ 调用线程
- **承诺**：`join` 挂在线程退出事件上阻塞等待，不在 ready 队列空转；被等线程已退出时立即回收。
- **失败语义**：无效 tid 返回 `Error`。
- **强制**：`join` 把 `joiner: *mut Thread` 注册到目标 TCB 后 `block_current()` 阻塞；`exit` 置 `Exited` 后直接 `wake_ref(joiner)`，被等线程已退出时立即回收；`thread::selftest*` 覆盖 join/嵌套 join/回收与 detach。
- **状态**：已强制。

### 5.5 设备、输入与存储

#### C-DEV-1 设备匹配与资源分发

- **边界**：`drivers::device` ↔ `pci` / 具体驱动
- **承诺**：驱动以 `MatchRule` + `probe` 回调注册；`device::init` 统一映射 MMIO BAR（UC/RW/NX）、记录 I/O 端口范围并匹配驱动；设备表初始化后只读。
- **失败语义**：BAR 映射或匹配失败返回 `Error`；无匹配驱动不是错误。
- **强制**：`device::selftest`、`pci::selftest`（ECAM/legacy 交叉校验、BAR 大小为 2 的幂且对齐、cap 链唯一终止）。
- **状态**：已强制（`device::init(root, pci_devs: Vec<PciDevice>)` 按值接管设备表；`BootContext` 在 `device::init` 前 `core::mem::take` 出 `pci_devices` 跑 `pci::selftest`；设备表初始化后只读；`Driver` 描述符携带线程上下文生命周期回调 `start_phase`/`start_thread`/`poll`（常量 `START_PHASE_NONE`/`START_PHASE_STORAGE`/`START_PHASE_INPUT`），`drivers::init` 按 phase 稳定排序调用 `start_thread`，`drivers::poll` 汇总 `poll` 返回值，`drivers_snapshot()` 供状态页/诊断读取，驱动名单不再手写）。

#### C-DEV-2 设备实例状态归属驱动实例

- **边界**：`drivers::device::Device` ↔ 各驱动
- **承诺**：每个设备实例的私有状态由对应驱动按实例持有，并能从设备句柄取回；多实例策略一致（要么都支持多实例，要么明确单实例并拒绝第二个）。
- **失败语义**：实例状态缺失或类型不符返回 `Error`，不 panic。
- **强制**：`Device::set_driver_data<T: 'static>`/`driver_data<T>()`/`driver_data_mut<T>()` 与表级 `with_driver_data`/`with_driver_data_mut`；`device`/`pci` selftest 与驱动 bring-up selftest；评审约定（驱动实例状态只挂 driver data，不设驱动私有全局控制器表）。
- **状态**：已强制（NVMe/AHCI 每个绑定设备一个实例、控制器状态挂 driver data，删除只取首个匹配的 `find_controller()`，AHCI 每个控制器槽独立 MSI 向量 `isr0..isr3`；xHCI 删除全局 `CONTROLLERS`，每控制器一个 `XhciDevice` driver data 经 `SLOT_DEVICE` 槽位表与 `ctrl(ci)` 访问，最多 4 个实例、bring-up 失败回滚槽位；edu 保持单实例，见 §7）。

#### C-DEV-3 不破坏设备原有状态

- **边界**：内核驱动 ↔ 硬件设备
- **承诺**：BAR 探测先保存 command、关闭 IO/MEM/BusMaster 解码再写全 1 探测、最后恢复；MSI/MSI-X 自测保存 entry、MSI-X ctrl 与 command，所有退出路径恢复并回读校验；MSI 需显式 `enable_bus_master`。
- **失败语义**：恢复失败必须报告，不得静默。
- **强制**：`pci::selftest`、`edu` MSI/MSI-X 自测（回读校验与两次送达计数）。
- **状态**：已强制。

#### C-IN-1 输入核心独立且双后端统一事件模型

- **边界**：`input/` ↔ `drivers/ps2`（8042 端口）/ `drivers/xhci`（USB HID 投递）/ `ui/`（取事件）
- **承诺**：`input/` 只依赖 `arch/` 与 `error`；统一 `InputEvent`/`MouseEvent`/`AbsPointerEvent` 与 `Source::{Ps2, Usb}`；PS/2 与 USB HID 进入同一有界事件环，来源可区分；USB 指针首次报告后抑制 PS/2 鼠标，保留键盘。相对接口的按钮状态仅覆盖同一 USB 设备的绝对接口。仅合并按钮状态和来源相同的连续绝对位置更新。
- **失败语义**：环满或解码失败策略必须明确（丢最旧/丢新并计数），不得 panic。
- **强制**：`input::selftest`（队列、PS/2 解码、HID boot 报表、完整 HID usage page 0x07 + 修饰位图 + `LedState`、`HidPointerLayout`、PS/2 鼠标 3 字节包）；`check.ps1` 的 `--no-ps2` 与 USB 键鼠链路；`[report] input.ps2_irq/input.hid`。
- **状态**：部分强制（`input/` 对 `drivers` 的守卫已存在；VMware 绝对指针仅 selftest 与人工确认；USB HID 键盘 LED 输出报告（SET_REPORT）未发送、PS/2 `Pause`（`0xE1` 序列）未解码，见 §7）。

#### C-FS-1 写盘策略与测试特性正交

- **边界**：构建配置 / `BootConfig` → `fs::runtime`
- **承诺**：生产构建只挂载与读取，不写盘、不 flush；`write_file`/`mkdir`/`remove` 返回 `Error::Unsupported`；demo 经 `Host::fs_writable()` 跳过写尝试；写盘开关是独立策略（feature 或 `BootConfig` 字段），打开 `selftest` 不改变写盘策略。
- **失败语义**：只读下写操作统一 `Kind::Unsupported`，不产生部分写入。
- **强制**：`runtime::WRITE_ENABLED = cfg!(feature = "disk-write")`，与 `selftest` 正交；`check.ps1` 以 `--features selftest,disk-write` 构建并断言 `fs.runtime.mode=read-write`，生产构建（`make-iso.ps1`，无特性）为 `read-only`。
- **状态**：部分强制（策略已与测试开关解耦；回归只断言 read-write 链路，生产只读尚无自动断言）。

#### C-FS-2 修改卷的持久化语义一致

- **边界**：`fs::runtime`（`write_file`/`mkdir`/`remove`）↔ `Fat32` / `BlockCache` / `BlockDevice`
- **承诺**：返回 `Ok` 的修改操作要么已落盘（flush 到设备），要么在接口文档中明确为 write-back 并给出唯一 flush 点；同一层 API 不得混用两种语义。
- **失败语义**：flush 失败返回 `Error` 并向上传播。
- **强制**：`fs::runtime` 的 `write_file`/`mkdir`/`remove` 在返回前均调用 `m.table.flush(m.mount_id)`，模块文档写明 Durability 语义；只读构建统一返回 `Error::Unsupported`。
- **状态**：已强制。

#### C-FS-3 挂载与分区唯一事实来源

- **边界**：`fs::partition` / `fs::vfs::MountTable` / `fs::runtime` ↔ 存储设备
- **承诺**：分区探测结果只产出一份并被挂载使用；挂载经 `MountTable`/VFS 抽象完成；路径解析拒绝相对路径、空路径、NUL 与超长路径。
- **失败语义**：无 FAT32 卷时 `runtime` 返回 `Error::Missing`，demo 退回零初始值。
- **强制**：`vfs::selftest`（`normalize_path`、`MountTable`）、`partition::selftest`（含按 `DeviceId` 精确匹配的 `cached_table(id)`）、`runtime::selftest_api`（含 `mkdir`/`stat`/`list_dir` 与 `FileKind::Directory` 校验）；`runtime` 与 `vfs` 自测共用 `MountTable`。
- **状态**：已强制（分区探测缓存 `PROBED` 以 `block::DeviceId` 为键，`probe_all` 对每个 `id_at(i)` 记录结果、`find_and_mount` 按设备 id 取回；`runtime::info()` 返回 `FsInfo { device_id, free_clusters: Option<u32>, .. }`（FSInfo 不可得为 `None`，不再 `unwrap_or(0)`）；`stat`/`list_dir`/`mkdir`/`remove` 在所有构建编译，生产构建当前无调用者并以局部 `#[allow(dead_code)]` 注明供 7.8/9 系统调用层消费）。

#### C-FS-4 块设备句柄稳定且锁不跨 I/O

- **边界**：`block.rs` ↔ 驱动 / 文件系统
- **承诺**：长期保存的块设备句柄在注册表增删后仍指向原设备（generation id 或 `Arc`）；全局注册表锁只覆盖查找/克隆，不覆盖实际读写。
- **失败语义**：设备已移除时返回 `Error`（`Missing`），不静默读写到别的设备。
- **强制**：`DeviceId { slot, generation }` 句柄 + 每设备独立锁（注册表锁不跨 I/O）；`BlockCache<D>` 按值持有设备。
- **状态**：已强制。

#### C-FS-5 存储格式支持范围明确

- **边界**：`fs::partition` / `fs::fat32` → 启动日志与文档
- **承诺**：支持的格式与边界明确：GPT（头/表项 CRC 校验）与 MBR（主分区 + 扩展分区/EBR 链，类型 0x05/0x0F/0x85，最多 32 个逻辑分区）；FAT32（512 B 扇区、8.3 短名、无 LFN 创建、单文件 ≤ 4 GiB−1）；只挂载首个 FAT32 卷、不卸载。超出 EBR 链上限等形态在日志/文档中显式声明。
- **失败语义**：分区表损坏/不支持返回 `Error` 并记录；单条脏分区项不应使整盘不可用。
- **强制**：`partition::selftest`（MBR/GPT/EBR 链与缓存）、`fat32::selftest`（坏 BPB 拒绝、FSInfo 回退、簇链分配/释放、跨簇写/截断/unlink、目录扩展、flush 重挂载）；`check.ps1` 的 GPT/MBR 数据盘链路。
- **状态**：已强制。

### 5.6 测试、报告与文档

#### C-TEST-1 `[report] key=value` 是回归契约

- **边界**：内核 `report!` → `run-qemu.py` → `check.ps1`
- **承诺**：`[report] key=value` 的 key 与值语义稳定；`check.ps1` 只断言 `report.json` 的 key/value 与截图差；`[kernel]` 自由文案可随时改写。阶段 7 起新增报告键按子系统前缀命名：`user.*`（用户程序/ELF 加载）、`proc.*`（进程与生命周期）、`syscall.*`（系统调用分发与计数）、`sh.*`（shell 与管道），与既有 `kernel.*`/`boot.*`/`fs.*` 等并列。
- **失败语义**：断言失败或缺失 key 即回归 FAIL。
- **强制**：`check.ps1` + `run-qemu.py` 解析 `report.json`；就绪判定使用 `kernel.ready=1` 与 `boot.source`，不依赖自由文案（`entering demo loop` 仅展示）。
- **状态**：已强制。

#### C-TEST-2 自测仅开发构建编译、失败响亮

- **边界**：`selftest` 编译特性 ↔ 生产启动路径
- **承诺**：`selftest!` 展开的代码只在 `--features selftest` 下存在；生产启动只做初始化；任何自测失败经 `fatal` 停机，不带病继续。
- **失败语义**：`Err` → `fatal`；panic → `panic_handler` 打印 `PANIC` 并停机。
- **强制**：`cfg(feature = "selftest")` + `selftest!` 宏；`check.ps1` 的 panic/FATAL 兜底。
- **状态**：已强制（`selftest!` 门控；`edu`/驱动/文件系统/内存/输入/同步/线程的自测入口与仅自测项均已 `cfg(feature = "selftest")`；`diag` 模块、`xhci` 诊断记录/样本缓冲、PS/2 诊断计数器与访问器、`log::dropped`、`apic::x2apic_enabled`、`HidMapDecoder` 诊断方法只在 `selftest` 构建编译；crate 级 `allow(dead_code)` 已移除，生产构建无 selftest 报告键与诊断输出，四种特性组合 0 警告）。

#### C-TEST-3 双轨进入同一回归且可强制选择

- **边界**：启动/中断/PCI/显示/输入/存储的双后端 ↔ `check.ps1`
- **承诺**：UEFI/BIOS、PIC/PIT 与 APIC/IOAPIC/HPET、ECAM 与 legacy PCI、PS/2 与 USB HID、NVMe 与 AHCI、hybrid ISO 硬盘/U 盘均在同一条回归中；IRQ 后端（`irq_mode`）与 PS/2（`ps2_mode`）可按 `BootConfig` 强制选择，其余后端（UEFI/BIOS、ECAM/legacy PCI、NVMe/AHCI、光盘/硬盘/U 盘）由固件与设备存在决定，但全部在同一回归中覆盖。
- **失败语义**：任一后端链路失败即回归 FAIL。
- **强制**：`check.ps1` 链路表 + `BootConfig`（`irq_mode`/`ps2_mode`）+ `[report]` 后端标识。
- **状态**：已强制。

#### C-TEST-4 关键不变量有可执行检验

- **边界**：内核不变量 ↔ 编译期断言 / selftest / 回归
- **承诺**：内存保护、分配器账目、线程与同步、PCI/设备、MSI/MSI-X、DMA、输入解码、xHCI 端点、FAT32 卷、数据盘挂载读写等关键不变量至少有一种可执行检验；失败响亮。
- **失败语义**：selftest 返回 `Err` → `fatal`。
- **强制**：`boot-abi` 编译期断言、各模块 `selftest`、`snake-logic` 宿主单测（见 C-TEST-5）、`[report]` 与截图差。
- **状态**：部分强制（纯逻辑宿主单测已落地；ACPI 失败注入未做，见 §7）。

#### C-TEST-5 纯逻辑可宿主秒级回归

- **边界**：`fat32` / `vfs` 路径 / `partition` / HID 解析 / `iso9660` / `elf` / `snake-user-abi` ABI 常量与结构布局 ↔ 宿主 `cargo test`
- **承诺**：不依赖硬件的纯逻辑抽为宿主可测单元，`cargo test` 秒级回归；QEMU 回归只覆盖硬件集成。用户态 ABI 的 syscall 号表、errno 编解码、地址空间布局常量与结构大小/对齐同样以宿主单测锁定。
- **失败语义**：宿主测试失败即回归 FAIL。
- **强制**：`snake-logic` 与 `snake-user-abi` 的 `#[cfg(test)]` 单测（`elf`/`fat`/`hid`/`iso9660`/`partition`/`path`；`layout`/`syscall`/`errno`/`types`）；`scripts/check.ps1` 在 QEMU 链路前运行 `cargo test -p snake-logic` 与 `cargo test -p snake-user-abi`，失败即退出非 0。
- **状态**：已强制（宿主 crate `snake-logic` 提供纯逻辑实现，内核的 VFS 路径/`fat32`/分区解析/HID report map 与 loader 的 ELF/ISO-9660 均复用；阶段 7.0 起 `snake-user-abi` 入 workspace 并纳入 `cargo test`/clippy/`rustfmt --check`；BIOS stage2 的 ISO/ELF 加载仍为独立实现，见 §7）。

#### C-DOC-1 契约文档不写死易变事实

- **边界**：`docs/` ↔ 代码 / 脚本
- **承诺**：`DESIGN.md` 只写规范与符号级证据，不写行数、链路数、断言数等快照；状态变化同步更新 §6 与 `REVIEW.md`；契约变更随版本号或变更记录。
- **失败语义**：文档与实现冲突时以契约条目为准并登记债务，不用现状改写承诺。
- **强制**：评审约定。
- **状态**：未强制（约定）。

### 5.7 进程、用户态与系统调用

> 阶段 7 引入用户态后新增的契约。阶段 7.0 以 ABI crate `snake-user-abi`（`layout`/`syscall`/`errno`/`types`/`status`，字面值与结构布局由宿主单测冻结）与本节规范占位；7.0.3 起 `docs/abi/`（`README.md`/`syscalls.md`/`structs.md`/`arch/x86_64.md`）是面向调用方的可审计 ABI 视图与稳定性声明（每个接口标注 `stable`/`testing`/`deprecated`，当前全部 syscall 为 `testing`，提升规则见其 README），由 `scripts/check_abi_docs.py` 在每次回归中与 `snake-user-abi` 的常量、`syscall_name`/`syscall_stability`（逐项）及 `size_of`/`align_of`/`offset_of!` 断言逐项核对（两个守卫各自带 `--selftest` 负向自测并在 `check.ps1` 中运行）；7.0.4 起本节只保留**边界级承诺**（编号 `C-xxx` 及其子项 `C-xxx.n`）、失败语义与强制方式；编码（syscall 号、errno 值、结构布局、标志位、常量）以 `snake-user-abi` 为准，逐条语义细节（参数/返回/错误条件、`/dev/console` 字符语义、指针安全前提、ELF ABI note）以 `docs/abi/` 为准，本节不复述。实现随 7.2–9.10 落地，逐项记录强制范围。

#### C-MEM-5 用户/内核地址空间隔离

- **边界**：`mm` / `arch::paging` → 进程地址空间
- **承诺**：每进程独立 PML4；用户态只映射 `[USER_BASE, USER_LIMIT)`（`0x40_0000..0x8000_0000`，PML4[0]），内核映射位于高半区（PML4[256..]），用户映射要求页表各级均允许用户访问，内核映射保持 Supervisor。用户映射不得暴露内核私有页、页表页或未经授权的设备内存；用户地址访问必须经 `copy_from_user`/`copy_to_user` 逐页校验（区间在用户范围、VMA 权限与访问方向一致，按需物化或处理 COW 后校验各级有效用户权限），并配合 SMEP/SMAP（`stac`/`clac`）；地址空间切换写 CR3 并刷新 TLB（PCID 不跨地址空间复用）；交付给用户的物理页必须清零或含初始文件内容（BSS、`brk`/`mmap` 按需分页缺页分配的零页、用户栈、COW 复制页），不得泄漏旧物理页内容（见 C-MEM-3）；`brk`/`mmap` 匿名区间建立 VMA 时不预分配物理页，首次合法访问（含内核用户复制）时才按需分配并清零（见 C-SYS-1.5）。
- **失败语义**：非法用户指针遵循短传输或 `EFAULT` 规则，不 panic、不泄漏内核数据。建立或修改 VMA 提交前的元数据分配失败返回 `ENOMEM`；已建立合法 VMA 的按需物化或 COW 因内存耗尽失败，则终止当前用户进程（`faulted(14)`）而非返回 syscall 错误或触发内核 `fatal`。
- **强制**：`snake-user-abi::layout` 编译期断言与宿主单测；`paging::user::selftest`（`vmem.user_roots`）与后续阶段 7.6 的 `vmm` selftest（用户页与内核页隔离、`copy_from_user` 边界、新映射用户页清零）；7.6 起启用 SMEP/SMAP。
- **状态**：部分强制。7.3 通过 Ring 0 切换独立 CR3 验证同址隔离、上级权限、只读保护和页表回收。`UserRoot` 只拥有低半区页表，调用者负责数据页。高半区借用创建时已有的子树，并在根项屏蔽用户权限。7.4–7.5 由 `snake_logic::vma` 与 `vmem.vma` 验证私有匿名区间替换、保护区、按需清零和数据页回收。新建高半区根项同步、用户复制与 Ring 3 缺页入口仍待完成。

#### C-PROC-1 进程与地址空间生命周期

**C-PROC-1.1 进程模型与调度**
- **边界**：`task::process` ↔ 调度器
- **承诺**：进程 = PID + 独立地址空间 + 内核栈 + 用户上下文（RIP/RSP/RFLAGS/通用寄存器/FPU）+ FD 表 + 父子关系 + 退出状态；PID 为正数且单调递增、不复用；进程退出后槽位、物理页、内核栈与 TCB 可回收、不泄漏；用户进程可被 timer tick 抢占（`SYS_YIELD` 仅为主动让出），`SYS_SLEEP_MS` 以 tick（`TICK_HZ`）为精度、被抢占唤醒不提前返回；父进程退出时子进程重挂到 PID 1（init）；PID 1 退出视为系统终止（内核记录后停机，不返回 demo）。
- **失败语义**：进程创建资源不足返回 `ENOMEM` 且原进程保持可运行。
- **强制**：阶段 8 的 `process` selftest（进程槽/PID/页账目回零、抢占与睡眠）+ `proc.*` 报告键。
- **状态**：部分强制。8.1 的 `snake_logic::process` 验证容量、单调 PID、失败回滚与父子关系。`proc.table` 检查非活动地址空间回收。用户线程调度仍待实现。

**C-PROC-1.2 生命周期调用（fork/exec/exit/wait/kill）**
- **边界**：syscall 分发 ↔ 进程管理
- **承诺**：逐条参数、返回与错误码见 `docs/abi/syscalls.md`（`SYS_FORK` 13、`SYS_EXEC` 14、`SYS_WAIT` 15、`SYS_KILL` 16 与 `SYS_EXIT` 2）；边界级承诺：`fork` 复制地址空间（`MAP_PRIVATE` 页与映像页 COW，独立页表根、私有数据页只读共享并在写缺页时复制；`MAP_SHARED` 匿名页父子共享同一物理页，一侧 `munmap` 不影响另一侧）并复制 FD 表；`exec` 以新 ELF 映像替换地址空间并按 `O_CLOEXEC` 关闭旧 FD，失败时旧映像保持完整；`exit` 关闭全部 FD、释放用户地址空间与页表、唤醒 `wait` 者；`wait` 阻塞回收（首参 `-1` 表示任一子进程，正数必须是直接子进程），退出状态使用 `snake-user-abi::status` 编码并由 `status::decode` 严格分类（`0x00..=0xFF` → `Exited`、仅 `0x100` → `Killed`、`0x200..=0x21F` → `Faulted`，其余为 `Other` 且三个 `is_*` 均不命中；`faulted(vector)` 要求 `vector <= 31`）；`kill` 为单参终止（阶段 7 无信号处理器，不投递用户信号）；孤儿重挂 PID 1。
- **失败语义**：`fork`/`exec` 资源不足返回 `ENOMEM` 且原进程保持可运行；`wait` 无子进程返回 `ECHILD`；其余见 `docs/abi/syscalls.md`。
- **强制**：阶段 8 的 `process` selftest（fork/exec/exit/wait 与页账目回零、退出状态编码往返、孤儿重挂、阻塞目标被 `kill` 唤醒）+ `snake-user-abi::status` 宿主单测 + `docs/abi/` 守卫 + `proc.*` 报告键。
- **状态**：部分强制。退出与等待的状态转换已覆盖孤儿重挂、写回失败重试和回收。系统调用、阻塞与唤醒仍待实现。

#### C-PROC-2 进程崩溃隔离

- **边界**：异常/中断返回路径 ↔ 进程管理
- **承诺**：ring 3 异常（#PF/#GP/#UD/#DE 等）只终止当前进程并记录原因（`proc.fault` 报告键 = 异常向量，日志写明原因），不进入内核 `fatal`；内核态（ring 0）异常仍按 `crash`/`fatal` 处理；用户态缺页若落在合法 VMA（`MAP_PRIVATE` COW 复制、`brk`/`mmap` 的按需分页零页）则修复后返回，否则杀进程；合法 VMA 缺页物化时物理内存耗尽无法分配清零页同样杀当前进程（`faulted(14)`），不触发内核 `fatal`；用户栈固定为 `[USER_STACK_BASE, USER_STACK_TOP)` 64 KiB + 下方 4 KiB 不映射 guard 页，不支持栈增长，低于 `USER_STACK_BASE` 的访问不属于合法 VMA；阶段 7 不提供 `int 0x80` 入口，ring 3 执行它按 `#GP` 终止进程。
- **失败语义**：无法修复的用户异常 → 当前进程以 `status::faulted(vector)` 状态退出，`wait` 返回该状态（`proc.fault` 记录向量）；内核态异常保持 `fatal`。
- **强制**：阶段 8 的异常注入 selftest/链路（用户程序故意除零/空指针，shell 继续运行）；`proc.fault` 报告键。
- **状态**：未强制（阶段 8 实现）。

#### C-SYS-1 系统调用 ABI 与用户指针校验

**C-SYS-1.1 单一来源与编码冻结**
- **边界**：`snake-user-abi` ↔ 内核/用户程序
- **承诺**：系统调用号、errno、结构体布局、标志位、地址空间常量、ELF ABI note 常量与退出状态编码与键盘 `KEY_*` 码表以 `snake-user-abi` 为唯一来源（内核 `input::Key` 为 `#[repr(u8)]`，显式判别值逐一等于 HID usage `KEY_*`，新增 `key_hid_usage()` 导出）（内核与用户库共同依赖，不各写一份；内核侧禁止重复定义 `SYS_*`/errno 数字）；破坏性变更（改号、改 errno 值、改结构布局、改标志位或地址空间常量）必须 bump `USER_ABI_VERSION` 并重建全部用户二进制；纯新增错误码或新增 syscall 不算破坏，但须同步登记到 `snake-user-abi` 与 `docs/abi/`。
- **失败语义**：无（编码冻结；违反即回归失败）。
- **强制**：`snake-user-abi` 宿主单测（字面值/结构布局/稳定性冻结、`errno::ALL` 覆盖）；`scripts/check_abi_docs.py`（`docs/abi/` 常量表、syscall 总表、逐条契约与结构体布局对 crate 互查，并交叉核对 `KEY_*` 与内核 `input::Key` 判别值；`--selftest` 9 个负向自测）；`scripts/check_fixtures.py`（`USER_ABI_VERSION`/`ABI_NOTE_*`/`MAX_USER_IMAGE`/`MAX_USER_VM_PAGES` 与 `mkuser.py`/`user.ld` 一致；`--selftest` 负向自测）；阶段 7.2 的 `snake-kernel` 依赖与“内核禁止重复定义 `SYS_*`/errno”守卫。
- **状态**：已强制（内核依赖共享 ABI。`check_layers.py` 检查内核源码中直接声明的同名 `const` 和 `static`，不分析宏展开或匿名数值）。

**C-SYS-1.2 调用约定与入口**
- **边界**：`SYSCALL`/`SYSRET` 入口 ↔ 分发器 ↔ 用户程序
- **承诺**：仅提供 `SYSCALL`/`SYSRET`（不提供 `int 0x80` 兼容入口）；调用号在 `rax`、参数在 `rdi/rsi/rdx/r10/r8/r9`、返回值在 `rax`（`>= 0` 成功、`< 0` 为 `-(errno)`），`rcx`/`r11` 被硬件覆盖而其余寄存器与 FPU/SSE 状态保持不变，用户态 `DF = 0`、`fs`/`gs` 保留零、返回用户态时 `IF = 1`；fd 参数取低 32 位按 `i32` 符号扩展，`u32` 语义参数（`flags`/`prot`/`request`/`whence`/`clock_id`/`SYS_FCNTL` 的 `cmd` 与 `arg`）取低 32 位、高 32 位不参与检查，`fd` 取低 32 位按 `i32` 解释，`SYS_EXEC.argc`、`SYS_POLL.nfds` 与 `read`/`write.len` 按完整 64 位 `u64`（无符号）解释，`SYS_WAIT` 首参/`pid`、`SYS_POLL` 的 `timeout_ms` 与 `SYS_LSEEK` 的 `offset` 按完整 64 位 `i64` 解释；未知号与已定义未实现的号返回 `-ENOSYS` 并计入 `syscall.unknown`（见 C-SYS-2）。寄存器级细节见 `docs/abi/arch/x86_64.md`。
- **失败语义**：非法号/参数返回负 errno，不 panic；内核内部错误映射到最接近的 errno 并记录。
- **强制**：`docs/abi/arch/x86_64.md` 守卫 + 阶段 7.8 入口/分发器 selftest + `syscall.*` 报告键。
- **状态**：未强制（阶段 7.8 实现）。

**C-SYS-1.3 用户指针与嵌套数据校验**
- **边界**：syscall 分发 ↔ `copy_from_user`/`copy_to_user` ↔ 用户内存
- **承诺**：所有用户指针、长度、`argv` 与 `PollFd` 数组均视为 untrusted，经 `copy_from_user`/`copy_to_user` 逐页校验（区间在 `[USER_BASE, USER_LIMIT)`、VMA 权限与访问方向一致，按需物化或处理 COW 后校验各级有效用户权限），配合 SMEP/SMAP（`stac`/`clac`）；校验失败按传输提交规则处理，绝不把用户指针当内核地址解引用；嵌套指针（`SYS_EXEC` 的 `argv`、`SYS_POLL` 的 `PollFd` 数组）逐级校验；`argv` 个数 `< MAX_ARGS`（`MAX_ARGS` 含内核写入的结尾 NULL 槽）、字符串总字节（含 NUL）`<= MAX_ARG_BYTES`，超限 `-E2BIG`，初始栈由内核按 `snake-user-abi::layout` 布置；`SYS_EXEC` 的 ELF 加载器校验 `PT_NOTE` ABI note 值等于 `USER_ABI_VERSION`（缺失/不符 `-ENOEXEC`；`PT_NOTE` 只按文件偏移 `p_offset`/`p_filesz` 解析，`p_vaddr` 无映射语义、不得映射）。逐参数的安全前提见 `docs/abi/syscalls.md` 的指针参数安全前提表。
- **失败语义**：首个交付单位无法复制返回 `-EFAULT`，已有进度按短传输返回。提交 VMA 前资源不足按调用返回 `-ENOMEM`。已提交映射的物化或 COW 耗尽内存时终止当前进程，见 C-MEM-5。
- **强制**：`layout` 冻结断言 + 阶段 7.6 `paging`/`vmm` selftest（`copy_from_user` 边界、新映射清零、SMEP/SMAP）+ 阶段 7.8 分发器 selftest。
- **状态**：未强制（阶段 7.6/7.8 实现）。

**C-SYS-1.4 路径、短传输与非阻塞等待**
- **边界**：syscall 分发 ↔ VFS/设备
- **承诺**：`/dev/input` 仅允许 `O_RDONLY` 打开（其余访问模式 `EINVAL`），不可写；`/dev/console` 输入队列与 `/dev/input` 事件队列为全局设备队列、多读者共享消费（不每 fd 复制），`POLLIN` 只表示查询时刻非空；`O_NONBLOCK`/`O_CLOEXEC` 可分别经 `SYS_FCNTL`（`SYS_FCNTL = 27`，`F_GETFD`/`F_SETFD`/`F_GETFL`/`F_SETFL`）在运行时查询/修改（`F_SETFL` 仅改 `O_NONBLOCK`，`F_SETFD` 仅改 `O_CLOEXEC`）；路径参数为 `(ptr, path_len)`（不要求 NUL、`0 < path_len <= MAX_PATH`、绝对路径，规范化按 `snake-logic::path`）；读写允许短读短写；`O_NONBLOCK`（`/dev/console`、`/dev/input` 经 `SYS_OPEN`，管道经 `SYS_PIPE` 的 `flags` 设在两端）使会阻塞的调用返回 `-EAGAIN`；`SYS_POLL` 提供多路等待（`/dev/console`、`/dev/input`、管道两端、普通文件与 `/dev/null`，不报告子进程退出）；`/dev/console` 读为内核翻译的 ASCII 字节流（允许短读、可拆开转义序列，调用方用增量状态机拼装；Backspace 读为 `0x7F`；无行规程/termios），写接受最小控制集合（`0x08` 与 `0x7F` 均做退格擦除）且**不支持 ANSI/CSI/UTF-8**；`/dev/input` 保留原始 HID 键码事件；阶段 7 无 `EINTR`。逐条规则、字符映射与控制序列表以 `docs/abi/syscalls.md` 为准。
- **失败语义**：路径规则到错误码的映射见 `docs/abi/structs.md`；非阻塞无数据 `-EAGAIN`；`len == 0` 的 `read`/`write` 仍先校验 `fd`（`-EBADF` 优先），有效则返回 0 且不触碰缓冲区或设备；`/dev/input` 读 `0 < len < 24` 为 `-EINVAL`（`len == 0` 返回 0）。
- **强制**：阶段 7.8/9 分发器与 devfs selftest/链路 + `docs/abi/` 守卫；9 链路断言“贪吃蛇无输入仍持续渲染、有输入即时响应”。
- **状态**：未强制（阶段 7.8/9 实现）。

**C-SYS-1.5 进程与内存调用语义（brk/mmap/munmap/fork 内存）**
- **边界**：syscall 分发 ↔ `mm` / 进程管理
- **承诺**：`brk`/`mmap`/`munmap` 与 `fork` 的内存语义以 `docs/abi/syscalls.md` 为准；边界级承诺：`brk`/`mmap` 采用**按需分页（demand-zero）**，只建立/调整 VMA 而不预分配物理页，物理页在首次合法访问（含内核用户复制）时分配并**清零**后映射（`brk` 只接受页对齐且在 `[initial_brk, USER_BRK_LIMIT]` 内的非零 `addr`，`addr == 0` 仅查询）；`mmap` 仅匿名且 `MAP_PRIVATE`/`MAP_SHARED` 恰带其一、写或执行隐含读，强制 W^X（拒绝 `PROT_WRITE|PROT_EXEC`），`MAP_FIXED` 的**区间 VMA 替换原子化**（一次性提交 VMA 变更并解除区间内旧映射，提交失败时原有 VMA 完全不变，而非先预分配全部物理页）；`MAP_PRIVATE` 在 `fork` 后 COW，`MAP_SHARED` 匿名页父子共享物理页（即使 fork 时未物化，也按共享对象和页偏移共同引用）且一侧 `munmap` 不影响另一侧。
- **失败语义**：`-EINVAL` 见 `docs/abi/syscalls.md`；`-ENOMEM` 仅用于 VMA/页表元数据分配失败或无连续空闲虚拟区间（此时 `brk` 原值不变、`MAP_FIXED` 原映射不变）；已提交 VMA 的按需物化或 COW 若耗尽内存，终止当前进程（`status::faulted(14)`，`proc.fault = 14`）而不进内核 `fatal`；`fork` 资源不足 `-ENOMEM` 且原进程保持可运行。
- **强制**：阶段 8/7.8 selftest + `layout` 冻结断言 + `docs/abi/` 守卫。
- **状态**：未强制（阶段 8/7.8 实现）。

**C-SYS-1.6 文件、设备与时间调用语义**
- **边界**：syscall 分发 ↔ VFS/设备/时钟
- **承诺**：`open`/`read`/`write`/`close`/`lseek`/`stat`/`fstat`/`dup2`/`fsync`/`unlink`/`mkdir`/`ioctl`/`pipe`/`time_ms`/`fcntl`（`SYS_FCNTL = 27`） 的逐条语义与错误码以 `docs/abi/syscalls.md` 为准；边界级承诺：`unlink` 对目录一律 `EISDIR`（不提供 rmdir）；`lseek` 结果超过 `i64::MAX` 时返回 `EOVERFLOW`，失败保持原偏移。越过 EOF 的写入补零、不产生稀疏文件（受 `EFBIG`/`ENOSPC` 约束）；`open` 标志组合非法（未知位、`O_TRUNC`/`O_APPEND` 未带写权限、`O_CREATE`/`O_TRUNC` 作用于已有非普通文件、`/dev/input` 非 `O_RDONLY`）返回 `EINVAL`；`fcntl` 仅支持 `F_GETFD`/`F_SETFD`（`O_CLOEXEC`）与 `F_GETFL`/`F_SETFL`（仅改 `O_NONBLOCK`），未知 `cmd` 返回 `EINVAL`；`dup2` 清 `O_CLOEXEC`；`CLOCK_REALTIME` 把 RTC 按 UTC 解释（无时区、秒精度），RTC 不可用 `-ENOSYS`；`fsync` 对 ramfs/devfs/管道为空操作成功。
- **失败语义**：见 `docs/abi/syscalls.md` 各条错误列。
- **强制**：阶段 9 devfs/ramfs/VFS selftest 与链路 + `docs/abi/` 守卫。
- **状态**：未强制（阶段 9 实现）。

#### C-SYS-2 错误码与未知调用语义

- **边界**：syscall 分发器 → 用户程序
- **承诺**：返回值 0/正数为成功，负值为 `-Errno`（`snake-user-abi::errno` 定义；`is_error`/`error_of` 仅接受 `-4095..=-1` 合法 errno 区间，不溢出也不截断 `i32`；`check` 对 `-4095..=-1` 外的负值含 `i64::MIN` 统一兜底为 `Err(EIO)`）；不使用全局 errno 变量；未知 syscall 号返回 `-ENOSYS` 并计数（`syscall.unknown`）；阶段 7 不引入 `EINTR`（信号语义见 C-PROC-1.2）。
- **失败语义**：错误码与 `snake-user-abi::errno` 常量一致；新增错误码须先入 ABI crate 再在内核使用。
- **强制**：`snake-user-abi::errno` 的 `check`/`error_of`/`errno_name` 与 `ALL` 列表冻结宿主单测；`scripts/check_abi_docs.py` 核对 `docs/abi/structs.md` 的 errno 表覆盖 `ALL` 且每个 syscall 总表与逐条契约列出的错误码都在 `ALL` 内且互查一致；阶段 7.8 selftest。
- **状态**：部分强制（常量与编解码已落地，分发器在阶段 7.8 实现）。

#### C-USER-1 用户程序映像与加载

- **边界**：`fs::elf` / 内核加载器 ↔ 进程
- **承诺**：用户程序为静态非 PIE 的 ELF64 `ET_EXEC`，入口与段 VMA 落在 `[USER_BASE, USER_BRK_LIMIT)`（`0x40_0000..0x1000_0000`）；加载器校验 ELF 头/程序头/段范围（拒绝内核地址、W+X 段、页合并后 W+X 的段、越界或重叠、触及栈 guard 的段），按 `PT_LOAD` 的 `PF_W` 映射（可写段不置 `PF_X`，W^X），BSS（`p_memsz > p_filesz`）清零；强制映像配额：各 `PT_LOAD` `p_filesz` 之和 `<= MAX_USER_IMAGE`（16 MiB）且各 `PT_LOAD` 页对齐 `p_memsz` 换算页数之和 `<= MAX_USER_VM_PAGES`（2048 页 = 8 MiB），超限返回 `ENOEXEC`；映像必须带 `PT_NOTE` ABI note（`name = "SnakeOS\0"`、`type = ABI_NOTE_TYPE`（1）、`desc = u32` `USER_ABI_VERSION`，恰好一条；其他 note 忽略），SnakeOS ABI note 缺失、多条或值不符拒绝为 `ENOEXEC`（不按旧版本兼容）；路径为目录返回 `EISDIR`；用户栈 `[USER_STACK_BASE, USER_STACK_TOP)` 64 KiB + 下方 4 KiB guard 页不映射，初始 RSP 16 字节对齐并指向 `argc/argv/envp/auxv` 布局（`[rsp]=argc`、`argv[0..argc]`、`NULL` 由内核写入、`envp[0]=NULL`、auxv 对 `(AT_PAGESZ, PAGE_SIZE)`、`(AT_ENTRY, entry)`、`(AT_ABI_VERSION, USER_ABI_VERSION)`、`(AT_NULL, 0)`，详见 `snake-user-abi::layout` 模块文档）；磁盘上用户程序约定为 `/BIN/*.ELF`（FAT32 8.3 短名，如 `HELLO.ELF`）；构建侧由 `tools/mkuser.py` 的 `validate_user_elf()` 对占位与构建产物执行同一窗口/对齐/非 W+X/页不重叠/ABI note 校验，`src/user/user.ld` 以 `PT_NOTE` 输出 `.note.snakeos.abi`（位于 `.text` 之后、页对齐 `.data` 之前，低于 `initial_brk`；`PT_NOTE` 只按 `p_offset`/`p_filesz` 读取，`p_vaddr` 不映射）。初始 `RSP` 满足 `rsp % 16 == 0` 是 psABI 对 `_start` 入口的约定（非 SysV 函数入口的 `rsp % 16 == 8`），故 ELF `e_entry` 必须指向短汇编蹦床（由 `snake_user_libc::entry!` 宏生成 `global_asm!` `_start`：`mov rdi, rsp; and rsp, -16; call` 指定 Rust 入口函数），不得直接指向普通 `extern "C"` Rust 函数体；`init`/`sh`/`snake` 均用该宏。ABI note 字节布局见 `docs/abi/arch/x86_64.md`。
- **失败语义**：格式错误或不支持（非 `ET_EXEC`、非 x86-64、段越界、W^X 冲突、重叠、触及 guard、ABI note 缺失/不符、超 `MAX_USER_IMAGE`/`MAX_USER_VM_PAGES` 配额）返回 `ENOEXEC`，路径为目录返回 `EISDIR`，不留下半建成的地址空间。
- **强制**：`snake-logic::elf` 宿主测试；`scripts/check_fixtures.py` 核对 `layout.rs`/`mkuser.py`/`user.ld` 的窗口、栈与 ABI note 常量并校验占位 ELF；阶段 8.7 加载器 selftest（坏 ELF 拒绝、ABI note 拒绝、W^X、BSS 清零、栈布局）；`user.*` 报告键。
- **状态**：部分强制（构建侧常量、ABI note 与占位/产物 ELF 校验已落地，内核加载器在阶段 8.7 实现）。

#### C-IO-1 用户态 I/O 与设备访问

**C-IO-1.1 设备节点与挂载布局**
- **边界**：VFS ↔ devfs/ramfs/FAT32
- **承诺**：用户程序不直接触碰端口/MMIO/内核页，只能经 syscall 访问：`/dev/console`（TTY 读写 + `IOCTL_TTY_GETSIZE`）、`/dev/input`（整条 `InputEvent`）、`/dev/null`（读 0、写丢弃；`/dev/fb0` 视 9 需要）；挂载布局：`/` 为 FAT32 数据盘，`/BIN` 为 FAT32 根下 8.3 大写目录（用户程序 ELF，不经内存文件系统加载；路径小写由 VFS 做 ASCII 大写归一），`/tmp` 为 ramfs，`/dev` 为 devfs；挂载与分区以共享 `MountTable` 为唯一事实来源；不提供目录枚举（`SYS_OPEN` 目录 `EISDIR`）。
- **失败语义**：无设备/未挂载返回 `ENOENT`，打开目录返回 `EISDIR`，未知 ioctl 或非 TTY 的 TTY ioctl 返回 `ENOTTY`。
- **强制**：阶段 9 devfs/ramfs selftest 与链路 + `layout` 冻结断言。
- **状态**：未强制（阶段 9 实现）。

**C-IO-1.2 FD 表与文件/设备调用**
- **边界**：syscall 分发 ↔ VFS/设备
- **承诺**：每进程独立 FD 表（上限 `MAX_FDS`），0/1/2 默认指向 `/dev/console`；`open/read/write/close/lseek/stat/fstat/dup2/fsync/unlink/mkdir/ioctl` 经 VFS 分发到 FAT32/ramfs/devfs，逐条语义与错误码见 `docs/abi/syscalls.md`；`/dev/console` 字符语义（读 ASCII 字符流、写最小控制集合、不支持 ANSI/CSI）见 `docs/abi/syscalls.md`；`O_NONBLOCK` 与 `SYS_POLL` 见 C-SYS-1.4；`dup2` 共享打开文件与偏移；`unlink` 打开中的文件延迟到最后一次 `close` 释放。
- **失败语义**：见 `docs/abi/syscalls.md` 各条错误列（`EBADF`/`EROFS`/`EISDIR`/`ENOTTY`/`EINVAL` 等）。
- **强制**：阶段 9 分发器/设备 selftest + 用户态链路（`init`/`sh` 经 console 读写）+ `docs/abi/` 守卫。
- **状态**：未强制（阶段 9 实现）。

**C-IO-1.3 ramfs 与只读策略**
- **边界**：ramfs / FAT32 挂载点
- **承诺**：ramfs 为可写内存文件系统（掉电清空、无 swap/页回收语义、无 uid/权限模型，`fsync`/`flush` 为空操作成功），强制上限 `RAMFS_TOTAL_BYTES`（2 MiB）、`RAMFS_MAX_FILE_BYTES`（512 KiB）、`RAMFS_MAX_FILES`（64）；单文件超限 `EFBIG`、总容量或文件数超限 `ENOSPC`；只读策略只约束 FAT32 挂载点（`/` 与 `/BIN`：生产只读、`disk-write` 构建可写，只读写/创建/删除返回 `EROFS`）；`/tmp` 与 `/dev` 在所有构建中可用；用户程序镜像不放入 ramfs。
- **失败语义**：见上（`EFBIG`/`ENOSPC`/`EROFS`）。
- **强制**：阶段 9 ramfs selftest/链路 + `layout` 上限冻结测试 + `docs/abi/` 守卫。
- **状态**：未强制（阶段 9 实现）。

#### C-IPC-1 管道语义

- **边界**：进程间 ↔ 内核
- **承诺**：`pipe(flags)` 返回读写两端 FD（容量 `PIPE_CAPACITY`，内核环形缓冲，不落 ramfs），`flags` 可设 `O_NONBLOCK`/`O_CLOEXEC`（设在两端，未知位 `EINVAL`）；校验顺序为 `flags`（`EINVAL`）→ FD 表空位（`EMFILE`）→ 缓冲分配（`ENOMEM`）→ 写出两端 FD（`EFAULT`），任一失败不安装任何 fd、不占槽位、不泄漏缓冲（写出失败回滚）；阻塞/非阻塞读写、短读短写、写端全关后读端 EOF、读端全关后写 `EPIPE` 的逐条语义以 `docs/abi/syscalls.md` 为准；`SYS_POLL` 支持管道读写端就绪（`POLLIN`/`POLLOUT`/`POLLHUP`/`POLLERR`）；`wait`/`kill` 语义见 C-PROC-1.2；不做进程组/会话/终端作业控制，不提供目录枚举调用。
- **失败语义**：`EMFILE`/`ENOMEM`/`EFAULT`/`EPIPE`/`EAGAIN` 见 `docs/abi/syscalls.md`。
- **强制**：阶段 9.9 的 pipe/shell 链路与 selftest + `docs/abi/` 守卫 + `sh.*` 报告键。
- **状态**：未强制（阶段 9.9 实现）。

## 6. 契约状态汇总

| 编号 | 契约 | 强制方式 | 状态 | 债务 |
| --- | --- | --- | --- | --- |
| C-ABI-1 | 引导交接布局与版本固定 | `boot-abi` 编译期断言 + 入口检查 | 已强制 | P1-9（双份断言） |
| C-ABI-2 | 自持运行时 | 评审约定 | 未强制 | — |
| C-ABI-3 | 启动模式显式传入且可强制选择 | `ModeHint` 分支 + `check.ps1` 链路 | 部分强制 | P1-9 |
| C-LAYER-1 | 依赖方向 | `check_layers.py` 模块图（白名单 + 环检测 + `super`/别名/`pub(crate) use` + `global_asm!` 符号归属 + `--selftest`） | 已强制 | — |
| C-LAYER-2 | 日志/报告底座独立于 `ui` | `log` 底座 + layering guard | 已强制 | — |
| C-LAYER-3 | 中断分发只有注册机制 | 注册 hook + layering guard（含 `CURRENT_FX_PTR` 归 `arch` 私有） | 已强制 | — |
| C-LAYER-4 | 组装点集中 | 评审约定 + 依赖表 + `Driver` 生命周期回调 | 部分强制 | — |
| C-MEM-1 | 物理页账目与实际一致 | `mem::selftest` + 丢弃区间/最大连续块报告 + `heap::grow`/`Gfx` 降级 | 已强制 | — |
| C-MEM-2 | 堆与物理分配器不共享可变借用 | `IrqLock<Option<PhysAllocator>>` + `try_lock` + 锁顺序 `HEAP → PHYS` + `heap::selftest` | 已强制 | — |
| C-MEM-3 | 页清零责任明确 | 接口注释 + `allocate_zeroed`（堆/后缓冲）+ `alloc_stack` 清零 | 已强制 | — |
| C-MEM-4 | 地址空间保护与 MMIO 隔离 | `paging`/`vmem` selftest（含冲突回滚、地址范围） | 已强制 | — |
| C-MEM-5 | 用户/内核地址空间隔离 | `vmem.user_roots` + `vmem.vma` + `snake-user-abi::layout` | 部分强制 | 7.5–7.7 用户缺页、用户复制及 Ring 3 |
| C-OWN-1 | 渲染目标唯一所有权 | `ui::gfx::install(gfx, init)`/`with_gfx` + `console::attach(g)` + `GfxProxy` | 已强制 | — |
| C-OWN-2 | 挂载生命周期不泄漏 | 共享 `MountTable` + `BlockCache<D>` 按值持有 | 已强制 | — |
| C-IRQ-1 | 中断/异常上下文不做慢操作 | ISR 计数 + `interrupts::selftest` + COM1 `crash_*` | 已强制 | — |
| C-IRQ-2 | 中断向量与 handler 所有权单一 | `interrupts`/`edu` selftest | 已强制 | — |
| C-IRQ-3 | I/O 完成由事件唤醒 | `notify_io` 唤醒（xhci/ahci/nvme ISR）+ `ahci.irq`/`nvme.irq` | 已强制 | — |
| C-CONC-1 | 同步原语等待路径可预测 | 锁类型约束 + 侵入式 `WaitQueue` + 双向 sleep 链 + `wake_ref` + `IrqLock`/`SpinLock` 双轨边界 + `sync::selftest` | 已强制 | — |
| C-CONC-2 | `join` 阻塞等待 | `joiner: *mut Thread` + `block_current`/`wake_ref` + `thread` selftest | 已强制 | — |
| C-DEV-1 | 设备匹配与资源分发 | `Driver` 生命周期回调（`start_phase`/`start_thread`/`poll`）+ `device`/`pci` selftest + 按值接管 `Vec<PciDevice>` | 已强制 | — |
| C-DEV-2 | 设备实例状态归属驱动实例 | `Device` driver data + 驱动 bring-up selftest | 已强制 | — |
| C-DEV-3 | 不破坏设备原有状态 | `pci`/`edu` selftest | 已强制 | — |
| C-IN-1 | 输入核心独立且双后端统一 | `input::selftest`（含按钮隔离、事件合并、完整 usage 表/修饰键/LED）+ `check.ps1` | 部分强制 | — |
| C-FS-1 | 写盘策略与测试特性正交 | 独立 `disk-write` feature + `check.ps1` | 部分强制 | — |
| C-FS-2 | 修改卷持久化语义一致 | `runtime` 写操作统一 flush + 模块 Durability 文档 | 已强制 | — |
| C-FS-3 | 挂载与分区唯一事实来源 | `vfs`/`partition`/`runtime` selftest（共享 `MountTable`，`DeviceId` 缓存键） | 已强制 | — |
| C-FS-4 | 块设备句柄稳定且锁不跨 I/O | `DeviceId{slot,generation}` + 每设备锁 | 已强制 | — |
| C-FS-5 | 存储格式支持范围明确 | `partition`/`fat32` selftest + 数据盘链路 | 已强制 | — |
| C-TEST-1 | `[report]` 是回归契约 | `check.ps1` + `report.json`（`kernel.ready`/`boot.source`） | 已强制 | — |
| C-TEST-2 | 自测仅开发构建、失败响亮 | `cfg(selftest)` + `selftest!` | 已强制 | — |
| C-TEST-3 | 双轨进入同一回归且可强制选择 | `check.ps1` 链路 + `BootConfig` | 已强制 | — |
| C-TEST-4 | 关键不变量有可执行检验 | 编译期断言 + selftest + `snake-logic` 宿主单测 + report | 部分强制 | — |
| C-TEST-5 | 纯逻辑可宿主秒级回归 | `snake-logic`/`snake-user-abi` 宿主单测 + `cargo test -p snake-logic`/`-p snake-user-abi` | 已强制 | — |
| C-DOC-1 | 契约文档不写死易变事实 | 评审约定 | 未强制 | — |
| C-PROC-1.1 | 进程模型与调度 | `snake_logic::process` 单测 + `proc.table` | 部分强制 | 8.2–8.10 |
| C-PROC-1.2 | 生命周期调用（fork/exec/exit/wait/kill） | `snake_logic::process` 单测 + `proc.table` | 部分强制 | 8.2–8.10 |
| C-PROC-2 | 进程崩溃隔离 | 阶段 8 异常注入链路 + `proc.fault` 报告键 | 未强制 | 阶段 8 |
| C-SYS-1.1 | ABI 单一来源与编码冻结 | 内核依赖、宿主冻结测试、`check_abi_docs.py`、`check_fixtures.py` 与 `check_layers.py` 的同名定义检查 | 已强制 | — |
| C-SYS-1.2 | 调用约定与入口 | `docs/abi/` 守卫 + 阶段 7.8 入口/分发器 selftest + `syscall.*` 报告键 | 未强制 | 阶段 7.8 |
| C-SYS-1.3 | 用户指针与嵌套数据校验 | VMA 与 COW 用户复制、`layout` 冻结断言 + 阶段 7.6 `vmm` selftest + 阶段 7.8 分发器 selftest | 未强制 | 阶段 7.6/7.8 |
| C-SYS-1.4 | 路径、短传输与非阻塞等待 | `input_read_capacity` 宿主测试 + 阶段 7.8/9 分发器与 devfs selftest/链路 + `docs/abi/` 守卫 | 未强制 | 阶段 7.8/9 |
| C-SYS-1.5 | 内存调用语义（brk/mmap/munmap/fork 内存） | `effective_prot`、`checked_mmap_end` 宿主测试 + 阶段 8/7.8 selftest + `layout` 冻结断言 + `docs/abi/` 守卫 | 未强制 | 阶段 8/7.8 |
| C-SYS-1.6 | 文件、设备与时间调用语义 | `seek_position` 宿主测试 + 阶段 9 devfs/ramfs/VFS selftest 与链路 + `docs/abi/` 守卫 | 未强制 | 阶段 9 |
| C-SYS-2 | 错误码与未知调用语义 | `snake-user-abi::errno` 宿主单测（`ALL` 冻结）+ `check_abi_docs.py`（errno 表、总表与逐条契约错误码互查）+ 阶段 7.8 selftest | 部分强制 | 阶段 7.8 |
| C-USER-1 | 用户程序映像与加载 | `snake-logic::elf` 单测 + `check_fixtures.py`（`layout.rs`/`mkuser.py`/`user.ld` 常量与 ABI note + `validate_user_elf`）+ 阶段 8.7 加载器 selftest | 部分强制 | 阶段 8.7 |
| C-IO-1.1 | 设备节点与挂载布局 | 阶段 9 devfs/ramfs selftest + 用户态链路 + `layout` 冻结断言 | 未强制 | 阶段 9 |
| C-IO-1.2 | FD 表与文件/设备调用 | 阶段 9 分发器/设备 selftest + 用户态链路 + `docs/abi/` 守卫 | 未强制 | 阶段 9 |
| C-IO-1.3 | ramfs 与只读策略 | 阶段 9 ramfs selftest/链路 + `layout` 上限冻结测试 + `docs/abi/` 守卫 | 未强制 | 阶段 9 |
| C-IPC-1 | 管道语义 | 阶段 9.9 pipe/shell 链路 + selftest + `docs/abi/` 守卫 + `sh.*` 报告键 | 未强制 | 阶段 9.9 |

未映射到单一契约的结构债：P0-3（自造 `XxxCell` 除日志底座外已清零：共享 `arch::sync::IrqLock` 覆盖 `console`/`input`/`gfx`/`heap`/`arch::cpu` 与调度器 `SCHED`，调度器跨切换用 `lock_irq_off`/`release_irq_off` 且 IF 全程为 0；唯一保留的专用单元是 `log.rs` 的 `RingCell(UnsafeCell<Ring>)`——`log` 契约只依赖 `core` 不得依赖 `arch::IrqLock`，故以 `BUSY` 原子自旋标志串行化并通过注入的 `SAVE_IRQ`/`RESTORE_IRQ` 函数指针完成 IRQ 保存/恢复的依赖倒置；剩余全局单例均为 `SpinLock`/`Mutex`/原子量；仅 `entry.rs` 启动栈 `static mut` 由汇编专用、`Mutex`/`Semaphore`/`Completion` 保留阻塞原语内部 `UnsafeCell` 状态；统一 `BootContext` 启动编排上下文已建立（`boot.rs`：`BootContext::boot` 校验 `BootConfig`、持有 `mem`/`paging`/`acpi`/`pci_devices`/帧缓冲与 `ps2` 等启动快照，并按固定顺序调用 `init_devices_and_interrupts`→`run_selftests`→`start_storage`→`enter_demo`；子系统真实状态仍由各模块 `IrqLock`/`SpinLock`/`Mutex`/原子量单例持有，中断上下文与热路径经模块级静态访问——这是单核架构的明确选择，`BootContext` 不伪装为状态所有者））、P0-4（巨型文件与职责混杂，`input/`、`arch/cpu/` 与 `drivers/xhci/` 已拆分：`xhci/{mod,regs,ctrl,xfer,enumerate,hub,hid,diag,selftest}.rs`，其余中型文件未再拆）。P1-9/P2-1/P2-4 已收口：`src/bios` 与 `src/bios/mbr` 入 workspace，纯逻辑抽为 `snake-logic`（宿主单测 32 个），`snake-user-abi` 宿主单测 22 个（字面值/结构布局/稳定性冻结），`scripts/check.ps1` 拆为入口 + `scripts/lib/{check-helpers,check-modes,check-runner,check-assertions,check-lint}.ps1` 并接入 `cargo test -p snake-logic`/clippy/`rustfmt --check`；`Device` 以类型化 driver data 归属实例状态、`device::init` 按值接管设备表；`Error` 带 64 字节内联上下文、`best_effort()` 与吞错审计完成。

## 7. 范围与限制

| 限制 | 声明位置 | 状态 |
| --- | --- | --- |
| 单核；内核 ring 0 + 用户 ring 3（阶段 7 起）；无 SMP、无 POSIX 兼容层（仅 §5.7 声明的子集） | 全局前提 G1、§5.7 | 声明 |
| 不做 KPTI/用户态页表隔离：用户地址空间共享高半区内核映射，仅靠 U/S 位与 SMEP/SMAP 隔离 | §5.7 C-MEM-5 | 声明 |
| 用户程序仅支持静态非 PIE 的 ELF64 `ET_EXEC`（不做 PIE/ASLR/动态链接） | §5.7 C-USER-1 | 声明 |
| 无完整 POSIX 信号、作业控制与进程组：`kill` 仅终止进程，不投递用户信号处理器 | §5.7 C-PROC-1.2、C-IPC-1 | 声明 |
| 系统调用入口仅 `syscall` 指令；不提供 `int 0x80`（DPL=3 门不安装，执行触发 #GP → `faulted(13)`） | §5.7 C-SYS-1.2、`docs/abi/arch/x86_64.md` | 声明 |
| 阻塞模型为 `O_NONBLOCK` + `SYS_POLL`；无 `EINTR`（`SYS_KILL` 唤醒并终止目标），`SYS_UNLINK` 不删目录（目录返回 `EISDIR`，`ENOTEMPTY` 保留） | §5.7 C-SYS-1.4、`docs/abi/syscalls.md` | 声明 |
| `/dev/console` 仅内核翻译的最小 ASCII/控制序列（US 布局；不解释 ANSI/CSI/UTF-8，无行规程/回显/自动重复） | §5.7 C-IO-1.2、`docs/abi/syscalls.md` | 声明 |
| 用户 ELF 必须携带 `PT_NOTE` 段内的 SnakeOS ABI note（name `SnakeOS\0`、type 1、desc `u32` 版本，恰好一条；其他 note 忽略）；`tools/mkuser.py --build` 与 `validate_user_elf()` 校验 | §5.7 C-USER-1、`docs/abi/arch/x86_64.md` | 声明 |
| `CLOCK_REALTIME` 按 RTC 原始值解释为 UTC（无时区、秒精度，`SYS_TIME_MS` 毫秒 = 秒 × 1000），RTC 不可用返回 `-ENOSYS` | §5.7 C-SYS-1.6、`docs/abi/syscalls.md` | 声明 |
| `docs/abi/` 由 `scripts/check_abi_docs.py` 自动核对常量/errno/syscall 名与逐项稳定性/编号连续/结构布局（要求 `align_of!` 与覆盖全部字段的 `offset_of!` 断言齐全），两个守卫的 `--selftest` 在临时目录注入已知破坏并断言拒绝；正文叙述性语义不在自动校验范围 | `docs/abi/README.md`、C-DOC-1 | 声明 |
| FAT32：512 B 扇区、8.3 短名、无 LFN 创建、单文件 ≤ 4 GiB−1 | `fs/fat32.rs` 模块文档、C-FS-5 | 声明 |
| 只挂载首个 FAT32 卷、不卸载 | C-FS-5、`fs/runtime.rs` | 声明 |
| MBR 扩展分区（EBR 链，类型 0x05/0x0F/0x85）最多 32 个逻辑分区，超出停止扫描 | `fs/partition.rs` 注释、C-FS-5 | 声明 |
| BIOS stage2 仅处理前 4 GiB E820；VBE 仅 32bpp direct-color 线性帧缓冲 | `src/bios/src/lib.rs` 注释 | 声明 |
| `Key` 覆盖完整 USB HID usage page 0x07（含修饰键）与 `LedState`；USB HID 键盘 LED 输出报告（SET_REPORT）未发送，PS/2 `Pause`（`0xE1` 序列）未解码 | `src/logic/src/{input,ps2}.rs`、`drivers/ps2.rs` 注释 | 声明 |
| ACPI `_S5_` 为带 AML 上下文校验的最小扫描（`parse_s5`） | `arch/acpi.rs` 注释 | 声明 |
| FAT 目录项时间戳取 CMOS RTC（`drivers::rtc` + `task::time::fat_now`），RTC 不可用时回退固定时间 | `drivers/rtc.rs`、`fs/fat32/mod.rs` | 声明 |
| `snake-demo` 在阶段 9 迁移前仍与内核同地址空间，`host.rs` 为临时适配层（`StorageHost` 只传裸字节，存档路径与文本格式归 `snake-demo`） | 本文、`host.rs` 模块注释 | 声明 |
| BIOS stage2 的 ISO-9660/ELF 加载与 loader 各一份实现；`BootConfig` 偏移断言在 `boot-abi` 与 stage2 各一份；`tools/mkbios.py` 仍直接调 rustc 编译 `src/bios/src/lib.rs` 与 `src/bios/mbr/src/lib.rs`（与 workspace 共用同一源码） | `src/bios/src/lib.rs`、`src/bios/mbr/src/lib.rs`、`src/loader/src/`、C-ABI-1、C-TEST-5 | 声明 |
| 内核树自阶段 7.0 起纳入 `rustfmt --check` 基线（覆盖 `kernel`/`user-abi`/`src/user`/`logic`/`boot-abi`/`demo`/`loader`/`bios`，共 94 文件）；`snake-loader`（x86_64-unknown-uefi）无法用 `clippy-driver` 包装（`can't find crate for uefi`），clippy 覆盖 `kernel`/`demo`/`logic`/`user-abi`/`bios`/`bios-mbr`（`scripts/lib/clippy-wrapper.{cmd,py}` 把工作区构建脚本转发给宿主 `rustc`、其余交 MSVC `clippy-driver`，使 `src/kernel/build.rs` 可在 GNU 宿主下编译），`src/user` 不在 clippy 范围（与内核同 triple 会继承根 `.cargo/config.toml` 的 codegen rustflags），改由 `tools/mkuser.py --build`（以 `RUSTFLAGS` 覆盖 codegen 与链接布局）构建并用 `validate_user_elf()` 校验产物（含 `PT_NOTE` ABI note）；内核链接脚本 `src/kernel/linker.ld` 与 `-z max-page-size=4096` 由 `src/kernel/build.rs` 输出 `cargo:rustc-link-arg`（`CARGO_MANIFEST_DIR` 绝对路径 + `cargo:rerun-if-changed`），根 `.cargo/config.toml` 只保留内核 codegen rustflags（`relocation-model=static`/`code-model=large`/`panic=abort`/`no-redzone=y`），不再全局注入链接脚本参数 | `scripts/lib/check-lint.ps1`、`scripts/check.ps1`、`tools/mkuser.py` | 声明 |
| `brk`/`mmap` 按需分页无 swap/页回收：合法 VMA 缺页若物理内存耗尽无法分配零页，直接终止当前进程（`faulted(14)`）而不返回 `ENOMEM` | §5.7 C-SYS-1.5、`docs/abi/syscalls.md` | 声明 |
| `/dev/console` 输入与 `/dev/input` 队列为全局共享队列、多读者竞争消费（`POLLIN` 为查询时刻快照，非每 fd 队列）；`/dev/input` 只读打开 | §5.7 C-SYS-1.4、C-IO-1.1、`docs/abi/syscalls.md` | 声明 |
| BIOS stage2 保持精简汇编 `#![no_std]` 加载链（暂不引入完整宿主式 ELF/ISO 解析器重写的汇编版本），其 ELF/ISO 规则与 `snake-logic::{elf,iso9660}` 的差异做契约对照说明；内核 `selftest` 门控点位较多，按“自测代码只存在于 selftest 构建”原则长期收敛而非一次性大清洗 | `src/bios/src/lib.rs`、§4 `C-TEST-2`、`docs/ROADMAP.md` 持续治理项 | 声明 |
| ACPI 失败注入未做（ACPI 解析只靠正常固件表与 QEMU 链路覆盖） | `arch/acpi.rs`、C-TEST-4 | 声明 |
| `edu` 设备保持单实例（QEMU 仅一个 edu 设备） | `drivers/edu.rs` 模块文档、C-DEV-2 | 声明 |
| 同步原语双轨与锁顺序：`arch::sync::IrqLock` 供 `arch` 与跨上下文切换路径，`task::sync::SpinLock` 为其薄封装并附加 lock-depth/重入检测；`mm::heap` 的合法锁顺序为 `HEAP → PHYS`；日志底座 `log.rs` 保留唯一专用 `RingCell`（只依赖 `core`，IRQ 保存/恢复依赖倒置） | §5.4 C-CONC-1、§5.3 C-MEM-2、§5.2 C-LAYER-2、§6 结构债 | 声明 |

## 8. 评审五问

1. 违反这条契约时，哪个断言/测试会红？答不上来，它还是契约吗？
2. 边界有名字、有类型、有失败语义吗？失败是停机/报告，还是静默降级？
3. 两套后端都在同一条回归里吗？能否分别强制选择？
4. 全局前提（G1–G4）还成立吗？是否把测试/临时设施留在了产品路径？
5. 是否破坏了设备或固件原有状态？写盘策略是否仍独立于测试开关？

## 9. 变更记录

- **v0.2.28（2026-12-24）**：8.1 进程表与 8.3 非阻塞状态转换，更新 C-PROC-1.1/1.2。
- **v0.2.27（2026-12-24）**：按新路线图修订阶段编号。7.4–7.5 加入私有匿名 VMA 和非活动地址空间的按需页解析。
- **v0.2.26（2026-12-24）**：7a.1 实施独立低半区页表、逐级权限查询、ABI 直接依赖与重复定义检查，更新 C-MEM-5、C-SYS-1.1。
- **v0.2.25（2026-12-24）**：7.1.8 修订 C-MEM-5、C-SYS-1.1 至 1.6，统一用户复制和按需分页、权限、短传输与偏移溢出规则。宿主规则与内核实施状态分开记录。
- **v0.2.24（2026-12-24）**：更新 C-IN-1 的输入仲裁和设备边界、C-CONC-1 的锁与守卫约束、C-MEM-4 的新映射失败语义。线程子模块拆分保持调度策略不变。
- **v0.2.23（2026-12-24）**：阶段 7.1.2 结构复审收口批次 C（`docs/REVIEW-2026-12-24.md` S-3、S-4、S-1、S-6）：**S-3 块设备中立层与驱动生命周期**——`fs/block.rs` 提升为顶层 `block.rs`（只依赖 `task`/`error`），`fs` 依赖 `block`，`drivers` 删除 `fs` 依赖与 `check_layers.py` 的 `drivers → fs::block` 特例；`Driver` 描述符新增 `start_phase`/`start_thread`/`poll`（`START_PHASE_NONE`/`START_PHASE_STORAGE`/`START_PHASE_INPUT`），`drivers::init` 按 phase 稳定排序调用回调、`drivers::poll` 汇总轮询、新增 `drivers_snapshot()`，NVMe/AHCI/xHCI/edu 改为描述符声明，删除 `drivers/mod.rs` 手写名单与 `xhci::init` 重导出；**S-4 VFS 运行时与分区缓存**——`runtime` 的 `stat`/`list_dir`/`remove` 去掉 `selftest` 门控并新增 `mkdir`（生产构建无调用者处以局部 `#[allow(dead_code)]` 注明供 7c/7e），`FsInfo` 新增 `device_id` 且 `free_clusters: Option<u32>`（不再 `unwrap_or(0)`），`selftest_api` 增加 `mkdir("/APIDIR")` 与目录元数据校验；`partition::PROBED` 改为 `Mutex<Vec<(block::DeviceId, Option<PartitionTable>)>>`、`cached_table(DeviceId)` 精确匹配，`runtime::find_and_mount` 按设备 id 取回；**S-1 启动编排上下文**——`kernel.rs` 更名 `boot.rs`，`Kernel` → `BootContext`（模块文档明确子系统单例是单核架构的正式状态所有权、上下文只负责启动顺序与快照），删除 `drivers_register_all`/`drivers_selftest`/`drivers_init` 纯转发包装与 `wait_for_demo`，启动控制台事件循环移入 `ui::console::run_boot_screen_until_enter`；**S-6 demo 适配层与 UI 依赖面**——`ui/demo_host.rs` 提升为顶层 `host.rs`，`StorageHost` 收敛为裸字节块 I/O（`read_file`/`write_file`/`storage_writable`）与报告钩子（`on_session`/`on_high_score`），存档路径/文本格式/解析格式化移回 `snake-demo`（`HISCORE_PATH`/`BOOTLOG_PATH`/`parse_first_u32`/`format_counter`），状态栏块设备改取 `runtime::info().device_id`；`ui` 依赖白名单收窄为 `{arch, diag, drivers, error, input, log, mm, task}`（去掉 `fs`），`console::attach(g)` 显式接收渲染目标，`ui::gfx::install(gfx, init)` 单所有者安装并回调初始化 console；`check_layers.py` 模块表/白名单同步（69 文件/16 模块/57 边）；同步 §5.2/§5.3/§5.4/§5.5/§6/§7。
- **v0.2.22（2026-12-24）**：阶段 7.1.1 结构复审收口批次 B（`docs/REVIEW-2026-12-24.md` S-2、S-7.1、S-7.2、S-7.4）：**S-2 守卫与汇编归属**——`CURRENT_FX_PTR` 由 `task/thread/mod.rs` 移入 `arch/cpu/idt.rs` 为私有 `#[no_mangle]` 静态，新增 `arch::cpu::set_current_fx_ptr` 供调度器更新，消除 `arch → task` 汇编链接边；`scripts/check_layers.py` 重写为完整 `use` 树 token 解析（`super::` 逐级、`as` 别名归一、`pub(crate) use`、本地 `mod` 遮蔽排除）并新增 `global_asm!` 外部符号归属检查（`#[no_mangle]`/汇编标签/本地 `extern "C"`，跨模块仅白名单 `entry → main::kmain`，`arch` 禁止未拥有符号），新增 `--selftest` 6 个负向用例并接入 `check.ps1`（`C-LAYER-1`/`C-LAYER-3`）；**S-7.1 链接参数归属**——`-T src/kernel/linker.ld` 与 `-z max-page-size=4096` 从根 `.cargo/config.toml` 迁入新建 `src/kernel/build.rs` 输出 `cargo:rustc-link-arg`（`CARGO_MANIFEST_DIR` 绝对路径 + `cargo:rerun-if-changed`），config 只保留 codegen rustflags（`relocation-model=static`/`code-model=large`/`panic=abort`/`no-redzone=y`）；**S-7.2 BIOS 标准布局**——`src/bios/stage2.rs` → `src/bios/src/lib.rs`、`src/bios/mbr.rs` → `src/bios/mbr/src/lib.rs`，两个 `Cargo.toml` `[lib] path = "src/lib.rs"`，`tools/mkbios.py`/`mkiso.py`/`make-iso.ps1`/`mkuser.py` 与注释同步；**S-7.4 声明**——`C-CONC-1` 明确 `IrqLock`（`arch` 及跨切换路径）与 `SpinLock`（附加 lock-depth/重入检测）双轨边界，`C-MEM-2` 明确 `HEAP → PHYS` 锁顺序与禁止反序的机制，§6 结构债说明 `log.rs` `RingCell` 为日志底座唯一专用 `UnsafeCell`（只依赖 `core` + `BUSY` 自旋 + 注入 IRQ 保存/恢复）并更新 §7 声明；同步 §6 表与 §7 路径。
- **v0.2.21（2026-12-24）**：阶段 7.1.0 结构/ABI 复审收口批次 A（`docs/REVIEW-2026-12-24.md` U-1..U-8 与 `_start` 对齐补充）：**按需分页（U-1，用户选定改承诺）**——`brk`/`mmap` 只建 VMA 不预分配物理页，首次访问 `#PF` 分配清零页；`ENOMEM` 仅用于 VMA/页表元数据失败，`MAP_FIXED` 原子性改为“区间 VMA 替换原子化”；合法 VMA 缺页物化 OOM 终止进程为 `faulted(14)`（`C-MEM-5`/`C-PROC-2`/`C-SYS-1.5` 与 §7 同步）；**参数位宽（U-2）**——`u32` 列表加 `cmd`/`arg`，`argc`/`nfds`/`len` 明确按完整 `u64` 解释（`C-SYS-1.2`）；**ELF 配额与 note（U-3）**——新增 `MAX_USER_VM_PAGES = 2048`，`MAX_USER_IMAGE`/`MAX_USER_VM_PAGES` 由 `mkuser.py` `validate_user_elf()` 强制超限报错，内核 `SYS_EXEC` 映射为 `ENOEXEC`；`PT_NOTE` 只按 `p_offset`/`p_filesz` 解析、`p_vaddr` 不映射，`user.ld` note 移至 `.text` 之后（`C-USER-1`）；**`SYS_FCNTL`（U-4）**——新增 `SYS_FCNTL = 27`（`SYSCALL_MAX = 27`，`F_GETFD`/`F_SETFD`/`F_GETFL`/`F_SETFL`），`syscall.rs` 常量 rustdoc 瘦身指向 `docs/abi/syscalls.md`（`C-SYS-1.6`）；**`KEY_*`（U-5）**——内核 `Key` 改 `#[repr(u8)]` 显式 HID usage 判别值并加 `key_hid_usage()`，`types.rs` 导出 120 个 `KEY_*` 并由 `check_abi_docs.py` 交叉核对（新增第 6 个自测用例）；**设备/控制台（U-6）**——console 写 `0x7F` 与 `0x08` 同样退格擦除，`/dev/input` 仅 `O_RDONLY`，console/input 输入为全局共享队列、多读者竞争消费（`C-SYS-1.4`）；**errno/status 辅助与文档（U-7/U-8）**——`errno` 按私有上限 4095 安全判定（`check` 越界负数兜底 `EIO`），`status` 新增 `ExitStatus`/`decode` 严格无重叠分类（`is_killed` 仅 `0x100`、`is_faulted` 仅 `0x200..=0x21F`，`faulted` 拒绝 `vector > 31`）；**`_start` 对齐**——`snake-user-libc` 新增 `entry!` 宏生成 `global_asm!` 对齐蹦床，`init`/`sh`/`snake` 改用它；`snake-user-abi` 宿主测试为 26 项，`check_fixtures.py` 用户比对增至 17 项并支持简单常量算术表达式。
- **v0.2.20（2026-12-24）**：阶段 7.0.6 ABI 复审收口（`docs/ABI-REVIEW.md` S-P3-2..S-P3-6）：**参数位宽（S-P3-3）**——寄存器传入的 `u32` 语义参数（`flags`/`prot`/`request`/`whence`/`clock_id`）取低 32 位、高 32 位不参与检查（`C-SYS-1.2`、`syscalls.md` 总览“参数位宽”、`structs.md` 标志节与 `syscall.rs` 模块文档同步）；**`len == 0` 与 `EBADF` 优先级（S-P3-4）**——`SYS_READ`/`SYS_WRITE` 的 `len == 0` 仍先校验 `fd`（无效或方向不符返回 `EBADF`），有效则返回 0 且不触碰缓冲区或设备（`C-SYS-1.4` 失败语义、`syscalls.md` 指针表与逐条契约、`syscall.rs` 同步）；**`SYS_PIPE` 校验顺序与原子性（S-P3-4）**——`flags`（`EINVAL`）→ FD 表空位（`EMFILE`）→ 缓冲分配（`ENOMEM`）→ 写出 `[read_end, write_end]`（`EFAULT`），任一失败不安装任何 fd、不占槽位、不泄漏缓冲（`C-IPC-1`、`syscalls.md`、`syscall.rs` 同步）；**`ROADMAP` 7e `/dev/input`（S-P3-2）**——补 `len == 0` 返回 0 例外；**守卫夹具加固（S-P3-5）**——`check_fixtures.py` 的 note `namesz` 改为由 `ABI_NOTE_NAME` 推导（`len(padded)`），不再硬编码 8；**守卫负向自测（S-P3-6）**——`check_abi_docs.py` 与 `check_fixtures.py` 新增 `--root`/`--selftest`（临时目录注入缺 `offset_of!`/缺 `align_of!`/号表空洞/小写常量未登记/非整数常量类型/`user.ld` desc 改动 6 种破坏并断言拒绝），`check.ps1` 在两个正向守卫后各增一步 `--selftest`。
- **v0.2.19（2026-12-24）**：阶段 7.0.5 ABI 复审收口（`docs/ABI-REVIEW.md` R-P1-1/R-P1-2/R-P2-1..6/R-P3-1/R-P3-2）：**管道 flags（R-P1-1）**——`SYS_PIPE(*mut [i32; 2], flags)` 新增 `flags`（允许 `O_NONBLOCK`/`O_CLOEXEC`，设在两端，未知位 `EINVAL`），管道非阻塞与 `CLOEXEC` 变为可达；**控制台读字节流（R-P1-2）**——`/dev/console` 读删除“按键字节整体入队、不拆开转义序列”，明确为字节流（允许短读、可拆开转义序列，调用方用增量状态机拼装；无行规程/termios），写方向无转义状态机（`0x1B` 忽略）；**守卫加固（R-P2-3）**——`check_abi_docs.py` 强制每个 `pub struct` 具备 `size_of`/`align_of!`/覆盖全部字段的 `offset_of!` 断言（缺失报错，不再静默跳过）、校验 `SYS_*` 编号 `1..=SYSCALL_MAX` 连续无重复、`CONST_RE` 识别任意拼写的 `pub const`；**夹具加固（R-P2-1/R-P2-2）**——`validate_user_elf()` 按 name+type 只统计 SnakeOS ABI note（其他 note 忽略），`p_align` 文档与实现统一为 `0/1/4/8`；`check_fixtures.py` 解析 `user.ld` 的 `.note.snakeos.abi` `LONG(...)` 值并与 crate/`mkuser.py` 逐项比对（14→15 项）；**文档自洽（R-P2-4/R-P2-5/R-P2-6/R-P3-1/R-P3-2）**——`SYS_POLL` 的 `Users` 行删“子进程回收”、`/dev/input` 明确 `len == 0` 优先返回 0、errno 集合措辞含“明确保留”、`DESIGN.md` §5.7 引言与 `docs/abi/README.md`/`syscalls.md` 统一权威划分并压缩 `C-SYS-1.4/1.5/1.6` 复述，补 `MAP_FIXED` 原子失败、`O_APPEND` 无写权限 `EINVAL`、`SYS_POLL` 超时 `TICK_HZ` 精度；`docs/ABI-REVIEW.md` 处理状态 10 行改为已修复。
- **v0.2.18（2026-12-24）**：阶段 7.0.4 ABI 评审收口（`docs/ABI-REVIEW.md` P0-1/P0-2/P1-1..7/P2-1..4）：**阻塞模型（P0-1）**——`snake-user-abi` 新增 `O_NONBLOCK`、`SYS_POLL = 26`（`SYSCALL_MAX`）、`PollFd`（8 B，唯一用户传入结构体）与 `POLLIN`/`POLLOUT`/`POLLERR`/`POLLHUP`/`POLLNVAL`，`syscall_stability` 改为逐项 `match`（26 项全 `Testing`）；**控制台语义（P0-2）**——`/dev/console` 读为内核翻译的最小字符流（US 布局 + Shift/CapsLock/Ctrl、Enter/Backspace/Tab/Esc、方向/Home/End/Ins/Del/PgUp/PgDn 转义序列，其余丢弃，无行规程/回显/自动重复），写接受 `\n`/`\r`/`\t`/`0x08`/可打印 ASCII，其余忽略，不解释 ANSI/CSI/UTF-8；**单一来源与收缩（P1-2/P1-3/P1-7/P2-4）**——§5.7 只保留边界级承诺并拆为 `C-SYS-1.1..1.6`、`C-PROC-1.1/1.2`、`C-IO-1.1..1.3`，`C-IPC-1` 收缩为管道语义、`wait`/`kill` 归 `C-PROC-1.2`，逐条语义以 `docs/abi/` 为唯一来源、删除 `arch/x86_64.md` §6 状态表；**ELF ABI note（P1-4）**——`layout` 新增 `ABI_NOTE_NAME`/`ABI_NOTE_TYPE`，`user.ld` 生成 `PT_NOTE` 段（24 字节：头 12 + `SnakeOS\0` + `desc=1`），`mkuser.py` 占位 ELF 与 `validate_user_elf()` 强制校验，`check_fixtures.py` 增 4 项至 14 项；**守卫加固（P1-5）**——`check_abi_docs.py` 逐项解析稳定性/errno 集合/`syscall_name` 返回名/逐条 `Stability` 与 `Errors` 互查/常量类型与归属/重复行冲突/结构体布局存在性，汇总按稳定性计数；**语义补全（P1-6/P2-3）**——`SYS_WRITE`/`SYS_READ` 非阻塞 `EAGAIN`、`/dev/input` `len < 24` 为 `EINVAL`、`SYS_PIPE` `ENOMEM`、`SYS_UNLINK` 目录 `EISDIR`（`ENOTEMPTY` 保留）、`wait` 先写 status 再回收、`kill` 唤醒可中断阻塞、`lseek` 越 EOF 补零无稀疏、`CLOCK_REALTIME` 按 UTC 秒精度；`docs/abi/` 四份文档全量同步，`docs/ABI-REVIEW.md` 处理状态更新；`snake-user-abi` 宿主单测 22 项、`snake-logic` 32 项、fixtures 14 项用户夹具。
- **v0.2.17（2026-12-24）**：阶段 7.0.3 可审计 ABI 文档：新增 `docs/abi/`（`README.md` 稳定性分级与维护流程、`syscalls.md` 25 个调用的总表/指针安全前提表/逐条契约、`structs.md` 4 个结构体偏移表与常量/状态编码/errno 表、`arch/x86_64.md` 寄存器 ABI/地址空间/初始栈/资源上限）；`snake-user-abi::syscall` 新增 `Stability`（`Stable`/`Testing`/`Deprecated`）与 `syscall_stability(nr)`（阶段 7 全部 `Testing`，undefined 为 `None`），宿主单测 20→22；新增 `scripts/check_abi_docs.py` 并接入 `check.ps1`（在 fixtures guard 之后），核对 `docs/abi/` 每个数字与 crate 常量、`syscall_name`/`syscall_stability`、`size_of`/`align_of`/`offset_of!` 断言一致；C-SYS-1/C-SYS-2 强制方式与 §5.7 引言同步；`README.md` 文档列表与 DESIGN 版本号同步。
- **v0.2.16（2026-12-24）**：文档一致性修正（不改任何契约承诺与冻结值）：`C-USER-1` 正文状态由“未强制”改为“部分强制”，与 §6 状态表及 §5.7 引言（`snake-logic::elf` 单测 + `check_fixtures.py` 常量/占位 ELF 校验已落地，加载器在 7d）对齐；`ROADMAP.md` 头部补 7.0.2 并改日期为 2026-12-24，`README.md` 阶段 7 进度补 7.0.2，`docs/ABI-REVIEW.md` 处理状态与 `docs/HISTORY.md` 7.0.1 条目日期按实际提交时间（2026-12-24）修正；`snake-user-libc` 补重导出 `status`（用户程序侧取退出状态编码不再绕 `abi`）。
- **v0.2.15（2026-12-24）**：7.0.1 后的“去矛盾”修订（不改任何冻结数值，只改 ABI 注释与 §5.7 表述）：`MAX_ARGS` 明确为含内核写入的结尾 NULL 槽，故 `argc < MAX_ARGS`（`argc >= MAX_ARGS` → `E2BIG`）；`/dev/console` 读统一为**阻塞**直到至少 1 字节可用后返回可用字节（原始字节、无行规程/无回显，行编辑由 `sh` 处理），无 `O_NONBLOCK`、阻塞调用不返回 `EAGAIN`；删除“栈增长”合法 VMA 说法（用户栈固定 64 KiB + 4 KiB guard，不可增长）；`SYS_BRK` 明确 `addr == 0` 仅查询、其余越界 `-EINVAL`、`-ENOMEM` 保持原值；ramfs 文件数超限统一为 `ENOSPC`（`EFBIG` 仅单文件），`ENFILE`/`EAGAIN` 标为保留；`SYS_OPEN` 打开目录改用已冻结的 `EISDIR`；`SYS_MMAP` 明确 `MAP_PRIVATE`/`MAP_SHARED` 恰带其一及 `fork` 后共享语义（`C-PROC-1` 同步）；`SYS_WAIT`/`SYS_KILL` 补边界（`pid == 0`/`< -1` → `EINVAL`，`kill(1)` → `EPERM`，僵尸空操作，`kill(self)` 允许）；`AT_ABI_VERSION` 明确是 auxv 键 `0x534E_0001`、其值为 `USER_ABI_VERSION`（1）；管道阻塞写允许短写（≥1 字节可写即返回）；`SYS_DUP2` 清 `O_CLOEXEC`；`CLOCK_REALTIME` 在 RTC 不可用时返回 `-ENOSYS`。
- **v0.2.14（2026-12-23）**：阶段 7.0.1 契约补齐（按 `docs/ABI-REVIEW.md`）：`snake-user-abi` 补齐为五模块（新增 `status` 退出状态编码、syscall 19–25 `TIME_MS`/`DUP2`/`LSEEK`/`FSYNC`/`UNLINK`/`MKDIR`/`FSTAT`、errno `ESRCH`/`E2BIG`/`ENOEXEC`/`ENOTTY`/`EFBIG`/`ESPIPE`/`EROFS`/`ENOTSUP`、`O_CLOEXEC`/`SEEK_*`/`CLOCK_*`/`MODE_*`/`EV_*`/`BTN_*`/`REL_*`/`ABS_*`/`SRC_*`、`InputEvent`、`MAX_PATH`=1024、`MAX_ARG_BYTES`、`RAMFS_*`、初始栈 auxv `AT_*`），所有字面值与结构偏移由宿主单测冻结（`snake-user-abi` 20 项、`snake-logic` 32 项）；`tools/mkuser.py` 新增 `validate_user_elf()` 校验占位与构建产物，`scripts/check_fixtures.py` 扩展为 10 项用户夹具检查（`layout.rs`/`mkuser.py`/`user.ld` 常量一致、占位 ELF 通过校验）；§5.7 各契约补齐语义（新映射用户页清零、PID 单调递增/孤儿重挂/PID 1 退出停机、`proc.fault` 报告键、调用约定与嵌套指针/路径/短读写规则、`[USER_BASE, USER_BRK_LIMIT)` 窗口与初始栈布局、只读仅限 FAT32/ramfs 上限与 `EROFS`/`EFBIG`/`ENOTTY`、单参 `kill(pid)`/`-ESRCH`、无 `getdents`），§6/§7 同步；`d664097` 先定 ramfs `/tmp` 布局与持久化回落。
- **v0.2.13（2026-12-23）**：阶段 7.0 启动：新增共享 ABI crate `src/user-abi`（`snake-user-abi`，`#![forbid(unsafe_code)]`，`layout`/`syscall`/`errno`/`types` 四模块，编译期断言 + 宿主单测，`cargo test -p snake-user-abi` 接入 `check.ps1`，clippy/`rustfmt --check` 门禁同步，`cafed7e`）；G1 修订为内核 ring 0 + 用户 ring 3（阶段 7 起），§4 反目标行同步；新增 §5.7 契约 C-MEM-5/C-PROC-1/C-PROC-2/C-SYS-1/C-SYS-2/C-USER-1/C-IO-1/C-IPC-1（C-SYS-1/2 部分强制，其余未强制）；C-TEST-1 补充阶段 7 报告键前缀约定（`user.*`/`proc.*`/`syscall.*`/`sh.*`）；C-TEST-5 纳入 `snake-user-abi`；§6/§7 同步（KPTI 不做、仅非 PIE ET_EXEC、信号简化）。
- **v0.2.12（2026-12-23）**：随 `drivers/xhci/mod.rs` 拆分更新（`c14a404`）：`mod.rs` 3710 行拆为 `xhci/{mod,regs,ctrl,xfer,enumerate,hub,hid}.rs`（`mod.rs` 344 行：驱动注册/共享状态/ISR/probe/poll/重导出；`regs.rs` 178 行常量；`ctrl.rs` 944 行控制器生命周期与事件轮询；`xfer.rs` 609 行命令环/EP0/上下文；`enumerate.rs` 799 行端口与设备枚举；`hub.rs` 391 行 USB2 Hub；`hid.rs` 507 行 HID 接口 setup/报告解码/恢复），`on_hid_transfer` 解码块提取为 `HidEndpoint::handle_report`，跨模块项统一 `pub(super)`，对外 API 不变；同步 §6 结构债说明。四种特性组合 0 警告，`check_layers.py` 69 文件/14 模块/42 边，完整回归 17/17 PASS。
- **v0.2.11（2026-12-23）**：随 REVIEW P1-9/P2-1/P2-4 收口更新：**构建与验证结构（P1-9）**——`src/bios`（`snake-bios`）与 `src/bios/mbr`（`snake-bios-mbr`）纳入 workspace members，`cargo check` 0 警告；纯逻辑抽为宿主可测 crate `src/logic`（`snake-logic`，`#![cfg_attr(not(test), no_std)]`/`#![forbid(unsafe_code)]`，`elf`/`fat`/`hid`/`iso9660`/`partition`/`path` 六模块与 30 个 `#[cfg(test)]` 测试），内核的 VFS 路径规范化、`fat32`、分区解析、HID report map 与 loader 的 ELF/ISO-9660 改为复用 `snake_logic`；`scripts/check.ps1` 拆为入口 + `scripts/lib/{check-helpers,check-modes,check-runner,check-assertions,check-lint}.ps1`，回归顺序为 layering/fixtures guard → `cargo test -p snake-logic` → `Invoke-Lint`（clippy 经 `RUSTC_WORKSPACE_WRAPPER=clippy-driver.exe` 覆盖 `kernel`/`demo`/`logic`/`bios`/`bios-mbr`，`rustfmt --check` 覆盖 15 个小 crate 文件）→ 构建 → 15 条 QEMU 链路 + 2 条 ACPI 动作；内核链接参数迁入 `.cargo/config.toml` 并删除 `src/kernel/build.rs`；C-TEST-1 就绪判定用 `report.json` 的 `kernel.ready=1`+`boot.source`。**设备实例（P2-1）**——`Device` 增加类型化 driver data（`set_driver_data`/`driver_data`/`driver_data_mut`、表级 `with_driver_data`/`with_driver_data_mut`），`device::init` 按值接管 `Vec<PciDevice>`（`Kernel` 先 `mem::take` 跑 `pci::selftest`）；NVMe/AHCI 删除 `find_controller()`、按设备实例持有 `Arc<Mutex<Ctrl>>` driver data（AHCI 每槽独立 MSI 向量 `isr0..isr3`），xHCI 删除全局 `CONTROLLERS`、经 `XhciDevice`+`SLOT_DEVICE`+`ctrl(ci)` 支持最多 4 个实例，edu 单实例声明。**错误信号（P2-4）**——`error::Error` 增加 64 字节内联动态上下文（`context`/`context_str`/`context_text`，`Display`/`Debug` 带上下文），新增 `error::best_effort()`，`let _ =`/`unwrap_or` 逐类审计，局部 `allow(dead_code)` 精简到 27 处并逐项注明，clippy 0 警告纳入回归。同步 C-ABI-1、C-DEV-1/2、C-TEST-1/4/5、§4 两行、§6 表与结构债、§7 声明限制；完整回归 17/17 PASS。
- **v0.2.10（2026-12-23）**：随 REVIEW P1-4/P1-5/P1-8/P2-3/P2-5/P3-2/P3-6 收口更新：`task::thread` 的 ready/sleep/wait 队列全部改为 TCB 内嵌侵入式链（`WaitQueue`、双向 sleep 链、`wake_ref` O(1) 摘链），`Mutex`/`Semaphore`/`Completion` 去掉 `VecDeque`，`Mutex::unlock` 直接移交所有权，`join` 挂 `joiner: *mut Thread` 阻塞等待、`exit` 直接 `wake_ref(joiner)`；`fs::runtime` 写操作统一 flush 并在模块文档写明 Durability；`PhysAllocator::init` 先合并再判断上限并报告丢弃区间/最大连续块，`heap::grow` 折半降级，`Gfx` 后缓冲 16 段分块 + `present_rows`；`allocate_zeroed` 覆盖堆新段与后缓冲，栈显式清零；`snake-demo` 的 `StorageHost` 收敛为 `session()`/`save_high_score()`，文件路径/格式/报告回调移入 `ui::demo_host`，`draw_scene` 拆分为五个绘制函数；`ui/console` 按脏行 `present_dirty`→`present_rows` 局部刷新；`input` 的 `Key` 扩展为完整 HID usage page 0x07（含修饰键），HID 解码器解析修饰位图、PS/2 补齐主键区/修饰键/小键盘/扩展键，新增 `LedState`/`input::leds()` 与 PS/2 `0xED` LED 同步；同步 C-MEM-1/3、C-CONC-1/2、C-FS-2、C-IN-1、§4、§6、§7。
- **v0.2.9（2026-12-23）**：随 REVIEW P1-3 收口更新：`drivers/device.rs` 新增 `try_enable_msi`/`try_enable_msix`（APIC 后端 + 能力检查 + 向量分配与编程，失败记录并释放向量；PIC 后端或无能力返回 `None`）；`drivers/ahci.rs` 接入 MSI（`PxIE` 使能 D2H/PIO/DMA/SDB/错误位、`GHC.IE`，ISR 回写 `PxIS` 完成位并 `notify_io()`，失败路径清 `PxIE`/`GHC.IE` 并释放向量）；`drivers/nvme.rs` 接入 MSI-X（表项 0）/MSI（`INTMC` 解除屏蔽、I/O CQ `IEN=1`，ISR `notify_io()`，失败路径 `INTMS` 屏蔽并释放向量）；新增报告键 `ahci.irq`/`nvme.irq`（`msi`/`poll`/`skipped`/`none`）与 `check.ps1` 对应断言；同步 C-IRQ-3 与 §6 状态表。
- **v0.2.8（2026-12-23）**：随 REVIEW P0-3 收口更新：新增 `kernel.rs`（`Kernel` 上下文对象与 `Kernel::boot`，承接原 `main.rs` 的全部初始化序列与 `fatal`/`on_timer_tick`/`wait_for_demo`），`main.rs` 收缩为模块声明、日志宏（`selftest!` 改为 `#[macro_export]` 供 `kernel.rs` 导入）、`panic_handler` 与 `kmain -> Kernel::boot`；`Kernel` 持有 `boot`/`mem`/`paging`/`acpi`/`pci_devices`/帧缓冲事实/`ps2`/`loop_note`，初始化拆为 `init_devices_and_interrupts`/`run_selftests`/`start_storage`/`enter_demo` 四步固定顺序；`scripts/check_layers.py` 的 `MODULES`/`ALLOWED` 新增 `kernel`（组装点，允许全部）；同步 C-LAYER-1 依赖表、C-LAYER-2/3/4 状态、C-MEM-4、C-DEV-1 与 §6 结构债说明。`check_layers.py` 文件数 62→63，模块 13→14，依赖边 38→42。
- **v0.2.7（2026-12-23）**：随 REVIEW P0-3 第二步与 P0-4 收口更新：`task::thread::SCHED` 由 `SchedCell` 迁移到 `IrqLock<Scheduler>`（`IrqLock` 新增 `lock_irq_off`/`release_irq_off` 供跨上下文切换路径释放/重取锁标志；`with_sched`、`wake_locked`、`try_reap_locked` 消除嵌套加锁），自造 `XxxCell` 清零；`input/mod.rs` 拆为 `input/{mod,hid,ps2,ring,selftest}.rs`，`arch/cpu.rs` 拆为 `arch/cpu/{mod,io,features,gdt,idt,probe,crash}.rs`（`arch::cpu::*` 公开路径不变）；同步 C-LAYER-3、§6 结构债说明。`check_layers.py` 文件数 53→62，模块 13 与依赖边 38 不变。
- **v0.2.6（2026-12-23）**：随 REVIEW P0-3 第一步更新：新增 `arch::sync::IrqLock`（共享 IRQ 临界区原语，`lock`/`try_lock`），`task::sync::SpinLock` 改为其薄封装；`ui::console::CONSOLE`、`input::RING`、`ui::gfx::GFX`、`mm::heap`（`PHYS`/`HEAP`）、`arch::cpu` 的 GDT/TSS/IST/PROBE/IDT 全部改用 `IrqLock`，删除 `ConsoleCell`/`RingCell`/`GfxCell`/`PhysCell`/`KernelHeap`/五个 cpu `XxxCell`；同步 C-LAYER-3、C-OWN-1、C-MEM-2、C-CONC-1、§6 表与结构债说明。`check_layers.py` 文件数 52→53（`arch/sync.rs`），模块与依赖边不变。
- **v0.2.5（2026-12-23）**：随评审批量修复与 REVIEW P0-2 收尾更新：P0-2 已修复——`diag` 模块、`xhci` 诊断记录/样本缓冲、PS/2 诊断计数器与访问器、`log::dropped`、`apic::x2apic_enabled`、`HidMapDecoder` 诊断方法只在 `selftest` 构建编译，生产构建无诊断汇总/每帧轮询/诊断计数；同步 C-LAYER-1/2/3、C-MEM-1/2/3、C-OWN-1/2、C-IRQ-1/3、C-FS-3/4/5、C-TEST-2、§4、§6 与 §7（EBR 链、RTC 时间戳、`_S5_` 上下文校验、WASD 别名）。
- **v0.2.4（2026-12-22）**：随 REVIEW P0-2 收尾更新：移除 `main.rs` 的 crate 级 `#[cfg_attr(not(feature = "selftest"), allow(dead_code))]`，把仅自测使用的模块/函数/字段/常量逐项 `cfg(feature = "selftest")` 门控（`task/{thread,sync}`、`drivers/{device,pci}`、`fs/{block,block_cache,fat32,partition,vfs}`、`input/mod.rs`、`mm/{dma,heap,mem}`、`arch/{acpi,cpu,interrupts,paging,vmem}`），删除 `block_cache`/`fat32`/`partition`/`vfs` 的非 selftest 空实现；生产构建不再输出 `ahci.selftest`/`nvme.selftest` 报告键；C-TEST-2 与 §4 两行同步。四种特性组合 0 警告，模块依赖图不变。
- **v0.2.3（2026-12-22）**：随 REVIEW P0-1 修复更新：新增 `log.rs` 日志/报告底座（仅依赖 core，sink 与 IRQ 守卫由 `main.rs` 注册），宏不再引用 `ui`（C-LAYER-2）；`arch::interrupts` 改为 timer/keyboard/mouse/preempt 注册 hook、ISR 未处理向量只计数，PIT/LAPIC timer 编程与 `TICK_HZ` 归 `arch`（C-LAYER-3）；`arch::paging::PageAlloc` trait 断开 `arch↔mm`，`mm→drivers` 的 selftest 边移除，依赖图成为 DAG；C-LAYER-1 依赖表新增 `log.rs` 并更新守卫方式；C-LAYER-4、C-IRQ-1、C-IRQ-2、§4 与 §6 同步。
- **v0.2.2（2026-12-22）**：随 REVIEW P0-2 首批修复更新：C-FS-1 写盘策略改为独立 `disk-write` feature（与 `selftest` 正交）；`edu` 与各驱动/运行时自测入口 `cfg(feature = "selftest")`；诊断收敛到顶层 `diag.rs`（C-LAYER-1 依赖表新增 `diag.rs` 行、消费层与守卫说明更新）；§4 两行与 §6 表（C-FS-1、C-TEST-2）同步。
- **v0.2.1（2026-12-22）**：与 `docs/REVIEW.md` 及代码现状同步：修正 C-TEST-3 可强制选择范围、C-TEST-2 状态、C-DEV-1 债务链接、C-IN-1 类型名 `AbsPointerEvent`、C-LAYER-1 `serial.rs` 与守卫扫描范围、C-MEM-4 SMEP/SMAP 措辞；§4 补充自测门控说明；§6 补充未映射结构债。
- **v0.2（2026-12-22）**：重写为“规范 + 编号契约 + 状态汇总”。原“实现依据”拆为证据指针与债务链接；新增全局前提 G1–G5、反目标检验表、范围与限制表、契约状态汇总；契约编号与 `docs/REVIEW.md` 的 P0–P3 对齐。
- **v0.1**：从代码实现归纳四条支柱、实现依据与已知债务（初版）。
