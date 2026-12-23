# SnakeOS-rs 代码评审（结构专题）

> 评审基线：`HEAD f4e41cf`（`kernel: move input core to top-level input/ module; enforce one-way layering`）
> 评审范围：workspace 配置、`docs/DESIGN.md`、`src/kernel` 全部模块、`src/loader`、`src/boot-abi`、`src/demo`、`src/bios`、`scripts/` 与 `tools/`。
> 规模：`src/` 约 29,800 行（内核约 25,850 行、40 个 `.rs` 文件；整个 `src/` 共 49 个 `.rs` 文件）。
> 方法：阅读模块顶层结构，扫描模块间 `use crate::` 依赖边、全局 `static`、`unsafe`/`UnsafeCell`、`selftest` 分布、宏展开路径与回归脚本守卫。
> 文档同步（2026-12-22）：与 `docs/DESIGN.md` v0.2.1 及代码现状对齐——修正对 DESIGN 的引用与统计口径（15 条 QEMU 链路 + 2 条 ACPI 动作、日志宏 242 处、`let _`/`unwrap_or` 94 处、局部 `allow(dead_code)` 26 处），P1-10 随 README/DESIGN 重写关闭。
> 修复同步（2026-12-22）：P0-2 部分修复（`disk-write` 独立特性、测试设施与仅自测项 `cfg(feature = "selftest")` 门控、`diag.rs` 收敛；crate 级 `allow(dead_code)` 已移除，四种特性组合 0 警告；剩余生产诊断计数器/汇总）；P0-1 已修复（`log.rs` 底座、中断注册 hook、`PageAlloc` trait、`scripts/check_layers.py` 真实依赖图守卫）；P1-7 部分修复。以下“问题”小节保留评审基线（`f4e41cf`）记录。
> 修复同步（2026-12-23）：P0-3 第一步已做——新增共享 `arch::sync::IrqLock`（`lock`/`try_lock`），`task::sync::SpinLock` 改为其薄封装；`console::CONSOLE`、`input::RING`、`ui::gfx::GFX`、`mm::heap`（`PHYS`/`HEAP`）、`arch::cpu` 的 GDT/TSS/IST/PROBE/IDT 全部迁移到 `IrqLock`，删除 `ConsoleCell`/`RingCell`/`GfxCell`/`PhysCell`/`KernelHeap`/五个 cpu `XxxCell`（自造 `XxxCell` 仅余 `thread::SchedCell`）；剩余全局单例（`thread::SCHED`、`device`/`block`/`runtime` 注册表、`xhci` 控制器表、`pci`/`apic`/`hpet` 状态）与统一 `Kernel` 上下文对象留待后续。P0-2 已修复（`diag` 模块、`xhci` 诊断记录与样本缓冲、PS/2 诊断计数器与访问器、`log::dropped`、`apic::x2apic_enabled`、`HidMapDecoder` 诊断方法均只在 `selftest` 构建编译；生产构建无诊断汇总/每帧轮询/诊断计数，四种特性组合 0 警告）；同步 2026-12-23 评审批量修复的状态变化（P0-3/P0-4 部分修复；P1-1、P1-2、P1-6、P1-7、P2-2、P2-6、P2-7、P3-1、P3-3、P3-4、P3-5、P3-7、P3-8 已修复；P1-3、P1-8、P2-5 部分修复）。以下“问题”小节保留评审基线（`f4e41cf`）记录。
> 修复同步（2026-12-23，P0-3 第二步 / P0-4 收口）：P0-4 已修复——`input/mod.rs` 拆为 `input/{mod,hid,ps2,ring,selftest}.rs`，`arch/cpu.rs` 拆为 `arch/cpu/{mod,io,features,gdt,idt,probe,crash}.rs`（公开 API 经 `arch::cpu::*` 重导出不变），既有 `xhci`/`fat32`/`vfs`/`sync`/`thread` 目录模块保持。P0-3 大部分修复——最后一个自造 `XxxCell`（`thread::SchedCell`）改为 `IrqLock<Scheduler>`，新增 `lock_irq_off`/`release_irq_off` 支持跨上下文切换释放/重取锁标志（`with_sched` 用于不切换路径，`wake_locked`/`try_reap_locked` 避免嵌套加锁）；`device`/`block`/`runtime`/`xhci`/`pci`/`apic`/`hpet`/`vmem` 等剩余全局状态均为 `SpinLock`/`Mutex`/`IrqLock`/原子量，自造 `XxxCell` 清零（仅 `entry.rs` 启动栈 `static mut` 由汇编专用，`Mutex`/`Semaphore`/`Completion` 保留阻塞原语内部 `UnsafeCell` 状态）；未做：统一 `Kernel` 上下文对象与手工初始化顺序下沉。以下“问题”小节保留评审基线（`f4e41cf`）记录。
> 修复同步（2026-12-23，P0-3 收口）：新增 `src/kernel/src/kernel.rs`（`Kernel` 上下文对象与 `Kernel::boot`），承接原 `main.rs` 的全部初始化序列与 `fatal`/`on_timer_tick`/`wait_for_demo`：`Kernel` 持有 `boot`/`mem`/`paging`/`acpi`/`pci_devices`/帧缓冲事实/`ps2`/`loop_note`，`boot` 校验 `BootConfig` 并依次调用 `init_devices_and_interrupts`（驱动注册/设备模型/输入/中断 hook 与后端/post_action）→ `run_selftests`（`cpu::sti` 后全部自测）→ `start_storage`（`drivers::init`/分区探测/FAT32 数据盘/`runtime::mount`）→ `enter_demo`（`kernel.ready`、`diag::boot_summary`、`wait_for_demo`、`snake_demo::run`）；`main.rs` 收缩为模块声明、日志宏（`selftest!` 改为 `#[macro_export]`）、`panic_handler` 与 `kmain -> Kernel::boot`；`scripts/check_layers.py` 新增 `kernel` 模块（组装点，允许全部）；同步 DESIGN v0.2.8（C-LAYER-1/2/3/4、C-MEM-4、C-DEV-1、§6）。P0-3 至此已修复（全局单例仍由各模块标准原语持有，中断上下文/热路径经模块级静态访问）。> 修复同步（2026-12-23，P1-3 收口）：`drivers/device.rs` 新增 `try_enable_msi`/`try_enable_msix`（APIC 后端 + 能力检查 + 向量分配与编程，失败记录并释放向量；PIC 后端或无能力返回 `None`，调用方保留轮询兜底）；`drivers/ahci.rs` 接入 MSI（`PxIE`/`GHC.IE` 使能，ISR 回写 `PxIS` 完成位、错误位留给 `issue()` 检查并调用 `notify_io()`，bring-up 失败清中断并释放向量）；`drivers/nvme.rs` 接入 MSI-X（表项 0 优先）/MSI（`INTMC` 解除屏蔽、I/O CQ `IEN=1`，ISR `notify_io()`，失败路径 `INTMS` 屏蔽并释放向量）；新增 `ahci.irq`/`nvme.irq` 报告键，`check.ps1` 在 `storage-apic`/`storage-sata`/`uefi-hdd` 断言 `msi`、`bios-hdd` 断言 `poll`。以下“问题”小节保留评审基线（`f4e41cf`）记录。
> 修复同步（2026-12-23，P1-4/P1-5/P1-8/P2-3/P2-5/P3-2/P3-6 收口）：P1-4 已修复——`task::thread` 的 ready 队列、sleep 链表（双向）与等待队列全部改为侵入式 TCB 内嵌链，新增 `WaitQueue`（`push_current`/`remove_current`/`front_tid`/`wake_front`/`wake_all`，IF=0/IRQ 下不分配）；`Mutex`/`Semaphore`/`Completion` 去掉 `VecDeque` 与堆分配；`Mutex::unlock` 经 `wake_front` 直接移交所有权；`wake_ref` 直接操作目标 TCB，`sleep_unlink` O(1)；`join` 以 `joiner: *mut Thread` 阻塞在退出事件上，`exit` 直接 `wake_ref(joiner)`。P1-5 已修复——`runtime::write_file`/`mkdir`/`remove` 返回前均 flush，`fs/runtime.rs` 模块文档明确 Durability。P1-8 已修复——`PhysAllocator::init` 先合并再判断上限、丢弃区间计入 `mem.dropped_regions`/`mem.dropped_bytes`、summary 只统计实际入账并报告 `largest_contiguous_bytes`；`heap::grow` 连续分配失败按 `pages/2` 降级到 `need_pages`；`Gfx` 后缓冲改为最多 16 段分块 + `present_rows`。P2-3 已修复——`allocate_zeroed` 用于堆新段与帧缓冲后缓冲，接口注释写明清零契约，栈在 `alloc_stack` 显式清零。P2-5 已修复——`StorageHost` 只暴露 `session()`/`save_high_score()`，`/SNAKE.HI`、`/SNAKE.LOG` 路径、文本格式与 `[report]` 回调全部移入 `ui::demo_host::KernelHost`；`Snapshot` 按 8 个子结构分组，`draw_scene` 拆为 `draw_top_bar`/`draw_info_panel`/`draw_play_field`/`draw_footer`/`draw_cursor`。P3-2 已修复——`console` 维护 `dirty_top`/`dirty_bottom` 并经 `present_dirty`→`Gfx::present_rows` 局部刷新。P3-6 已修复——`Key` 扩展为完整 HID usage page 0x07（0x04..=0x73 + 0xE0..=0xE7 修饰键），HID boot/generic 解码器解析修饰位图与 `mods_bit`/`mods_count`，PS/2 补齐主键区/修饰键/小键盘/扩展键；新增 `LedState`（Caps/Num/Scroll）与 `input::leds()`，PS/2 在 `poll_ps2` 用 `0xED` 同步键盘 LED（USB HID LED 输出报告与 PS/2 Pause 键未实现，已在 DESIGN 声明）。四种特性组合 0 警告；完整回归 17/17 PASS。以下“问题”小节保留评审基线（`f4e41cf`）记录。

> 修复同步（2026-12-23，P1-9/P2-1/P2-4 收口）：P2-4 已修复——`error::Error` 增加 64 字节内联动态上下文（`context(fmt::Arguments)`/`context_str`/`context_text`，`Display`/`Debug` 带上下文），块 I/O、VFS、FAT32、分区、驱动 bring-up、PCI 能力等关键失败点附加上下文；新增 `error::best_effort()`，94 处 `let _ =`/`unwrap_or` 逐类审计（清理/回滚/轮询路径改 `best_effort()` 或保留 `let _ =` 并注明原因，真实错误改为向上传播）；局部 `allow(dead_code)` 由 40 处精简到 27 处（删除真实死代码，仅留数据模型字段/公开 API/仅 selftest 项并逐项注明）；clippy 0 警告并纳入回归。P2-1 已修复——`Device` 增加类型化 driver data（`set_driver_data<T>`/`driver_data<T>`/`driver_data_mut<T>`，表级 `with_driver_data`/`with_driver_data_mut`），`device::init(root, pci_devs: Vec<PciDevice>)` 按值接管设备表（`Kernel` 先跑 `pci::selftest` 再 `mem::take`）；NVMe/AHCI/xHCI 统一为“每个绑定设备一个实例、状态挂 driver data”：NVMe/AHCI 删除只取首个匹配的 `find_controller()`（AHCI 每槽独立 MSI 向量 `isr0..isr3`），xHCI 删除全局 `CONTROLLERS`、按 `XhciDevice` + `SLOT_DEVICE` 槽位表经 `ctrl(ci)` 取实例；edu 单实例并在文档声明。P1-9 已修复（构建与验证结构）——`src/bios`（`snake-bios`）与 `src/bios/mbr`（`snake-bios-mbr`）纳入 workspace；纯逻辑抽为宿主可测 crate `src/logic`（`snake-logic`，6 模块 30 个 `#[cfg(test)]` 测试），内核的 VFS 路径/`fat32`/分区解析/HID report map 与 loader 的 ELF/ISO-9660 均复用 `snake_logic`；`scripts/check.ps1` 拆为入口 + `scripts/lib/{check-helpers,check-modes,check-runner,check-assertions,check-lint}.ps1`，回归先跑 `cargo test -p snake-logic` 并接入 clippy（`RUSTC_WORKSPACE_WRAPPER`）与 `rustfmt --check`；C-TEST-1 就绪判定使用 `report.json` 的 `kernel.ready=1`+`boot.source`（`entering demo loop` 仅展示）。完整回归 17/17 PASS。以下“问题”小节保留评审基线（`f4e41cf`）记录。

> 修复同步（2026-12-23，P0-4 补充）：`drivers/xhci/mod.rs`（3710 行、85 处 `cfg(feature = "selftest")`）拆为 `xhci/{mod,regs,ctrl,xfer,enumerate,hub,hid}.rs`（`mod.rs` 344 行；另有既有 `diag.rs`/`selftest.rs`），`on_hid_transfer` 的解码块移入 `hid.rs::HidEndpoint::handle_report`；四种特性组合 0 警告，`check_layers.py` 69 文件/14 模块/42 边，完整回归 17/17 PASS（`c14a404`）。

## 总评

工程的文档纪律、类型化错误、编译期 ABI 断言和整机回归在同类项目中明显靠前；主要问题不是“写得乱”，而是**边界靠注释和脚本约定、不靠编译器**：模块依赖实际存在环、日志宏绕过分层守卫、测试特性同时承担生产安全策略、十几个全局单例靠手工顺序初始化、多个巨型文件把驱动/协议/诊断/测试混在一起。此外还有若干并发与生命周期上的隐患，以及文档与实现漂移。

下面按重要程度分四级列出全部问题（P0 最高，P3 最低）。每条给出证据、影响和建议；已在 `DESIGN.md` 中明确声明为范围限制的 MVP 取舍（8.3 短名、FAT32-only、单核 ring 0、暂无用户态等）不计入缺陷，见文末说明。

## 问题索引

| 编号 | 问题 | 层面 |
| --- | --- | --- |
| P0-1 | 模块依赖图存在环，日志宏绕过分层守卫 | 架构 / 分层 |
| P0-2 | 测试特性与生产安全策略、生产行为耦合，诊断与测试设施留在产品路径 | 构建特性 / 产品边界 |
| P0-3 | 全局单例 + 手工初始化顺序 + 自造 Cell 并发单元 | 状态管理 |
| P0-4 | 巨型文件与职责混杂 | 模块划分 |
| P1-1 | `heap::with_phys` 与堆分配共享 `UnsafeCell<Heap>`，闭包内分配即 UB | 内存 / 健全性 |
| P1-2 | 控制台全局 `*mut Gfx` 与 `KernelHost` 的 `&mut Gfx` 别名，挂载靠 `Box::leak` | 所有权 / 生命周期 |
| P1-3 | I/O 完成全靠 1ms 轮询，`Completion`/MSI 没有闭环 | 驱动 / 中断 |
| P1-4 | 同步原语等待队列设计 + `join` 忙等 | 并发 |
| P1-5 | 文件系统持久化语义不一致 | 存储语义 |
| P1-6 | VFS 抽象与生产路径脱节（`MountTable` 只给自测用；分区扫描重复且结果丢弃） | 文件系统 |
| P1-7 | 中断/异常上下文调用 `kprintln!`，违反内核自定规则 | 中断 / 规则一致性 |
| P1-8 | 物理页分配器静默丢弃区域；连续物理页依赖无降级 | 内存管理 |
| P1-9 | 构建与验证结构：bios 不在 workspace、加载器逻辑双份、无宿主单测、脚本无 clippy/fmt | 构建 / 验证 |
| P1-10 | 文档失真：README 严重过期，`DESIGN.md` 多处漂移（已随 2026-12-22 文档同步修复） | 文档 |
| P2-1 | 设备实例状态无统一归属，多实例支持不一致 | 设备模型 |
| P2-2 | 块设备裸下标句柄 + 全局锁跨整次 I/O | 存储接口 |
| P2-3 | 页清零责任无统一契约 | 内存接口 |
| P2-4 | 编译告警与错误信号被削弱（`allow(dead_code)`、`Error` 无动态上下文、吞错） | 错误处理 |
| P2-5 | `snake-demo` 的 `Host`/`Snapshot` 过宽且承担持久化/报告职责；demo 单文件巨型绘制函数 | 上层接口 |
| P2-6 | 工具链未固定：`rust-toolchain.toml` 使用浮动 `stable`，无 `rust-version` | 可复现性 |
| P2-7 | MBR 扩展分区（EBR 链）不支持且未在文档声明 | 存储 / 真机兼容 |
| P3-1 | FAT32 文件时间戳硬编码 | 文件系统细节 |
| P3-2 | 控制台每行日志 `present()` 整帧 | 性能 |
| P3-3 | 测试夹具与格式定义双份维护 | 工具链 |
| P3-4 | `scripts/run.ps1` 硬编码个人机器路径 | 工具链 |
| P3-5 | `docs/ROADMAP.md` 把计划、状态与逐提交排查日记混在 146 KB 单文件 | 文档组织 |
| P3-6 | 输入键码模型只有 6 个键，不足以支撑控制台/用户态 | 输入抽象 |
| P3-7 | ACPI `_S5_` 采用字节模式扫描，无 AML 上下文校验 | 固件健壮性 |
| P3-8 | 工具脚本：QEMU 下载无校验和；运行产物固定文件名不支持并行 | 工具链 |

---

## P0 — 高（结构性 / 正确性 / 安全策略）

### P0-1 模块依赖图存在环，日志宏绕过分层守卫

**状态（2026-12-22）**：已修复。新增顶层 `src/kernel/src/log.rs`（只依赖 `core`）：固定 sink 表 `register_sink`，`set_irq_guard` 注入 `arch::cpu::irq_save/irq_restore`，`write_fmt`/`write_line`/`report` 在 IF=0 临界区内把格式化片段直接扇出到已注册 sink（不分配、不截断），无 sink 时丢弃并计入 `log::dropped()`。`kprint!`/`kprintln!`/`report!` 只调用 `log`；`serial::sink` 与 `ui::console::sink` 由 `main.rs` 注册，`SerialGuard`/`ConsoleWriter` 删除。`arch/interrupts.rs` 去硬编码：`set_timer_hook`/`set_keyboard_handler`/`set_mouse_handler`/`set_preempt_hook` 由 `main.rs` 注册（timer hook = `advance_tick` + `thread::on_tick`，PS/2 = `input::on_irq`/`on_mouse_irq`，抢占点 = `thread::preempt_point`）；PIT/LAPIC timer 编程与 `TICK_HZ` 归 `arch::interrupts`，`task::time` 只保留单调时钟并重导出 `TICK_HZ`；`arch` 自持 `IrqLock`（不再依赖 `task::sync`）；ISR 未处理/意外向量只计 `unhandled_irqs()`/`last_unhandled_vector()`（`interrupts::selftest` 报 `irq.unhandled`）。`arch↔mm` 由 `arch::paging::PageAlloc` trait 断开（`PhysAllocator` 在 `mm/mem.rs` 实现，`paging`/`vmem`/`acpi` 收 `&mut dyn PageAlloc`）；`mm→drivers` 的 selftest 边改为 `drivers::selftest()` 调 `edu::dma_selftest()` 并用 `dma::pool_snapshot()` 校验平衡。守卫改为 `scripts/check_layers.py`：扫描全部内核 `.rs` 的 `crate::`/`$crate::`、`crate::{...}`、crate 根 `use mod::` 与 `macro_rules!` 体，按 DESIGN 依赖表白名单逐边校验（`drivers→fs` 仅 `fs::block`，宏仅 `$crate::log`）并做环检测；当前 42 个文件、13 个模块、38 条边、无环。剩余：`arch/cpu.rs` 异常处理仍有 `kprintln!`（P1-7 部分修复）。以下为基线记录。

**问题**
`docs/DESIGN.md`（v0.2 C-LAYER-1）已不再声称依赖图是 DAG，而是承认“部分强制”并列出 `arch↔mm`、`arch↔task`、`arch↔input` 三个常驻环（`mm→drivers` 仅在 `selftest` 构建存在）；但 `scripts/check.ps1` 的 layering guard 只扫描 `arch/`、`drivers/`、`fs/`、`mm/`、`task/`、`input/` 六个目录里的字面量 `crate::ui` 与 `input/` 里的 `crate::drivers`，不扫描 `serial.rs`/`diag.rs`/`main.rs`，也查不出宏展开与 `use crate::{...}` 花括号导入。实际情况：

- `arch ↔ mm`：`arch/{paging,vmem,acpi}.rs` 接收 `mm::mem::PhysAllocator`（`arch/paging.rs:32`、`arch/vmem.rs:28`、`arch/acpi.rs:22`）；`mm/{heap,mem}.rs` 又使用 `arch::cpu`、`arch::paging::phys_to_virt`（`mm/heap.rs:24,27`、`mm/mem.rs:131`）。
- `arch ↔ task`：`arch/interrupts.rs` 使用 `task::sync::SpinLock`、`task::time`（`arch/interrupts.rs:35-36`），并直接调用 `task::thread::on_tick`、`preempt_point`（`arch/interrupts.rs:294,467`）；`task/{thread,sync,time}.rs` 使用 `arch::{cpu,paging,vmem,apic}`（`task/thread.rs:52-57`、`task/sync.rs:31`、`task/time.rs:16-17`）。
- `arch ↔ input`：`arch/interrupts.rs:34` 引入 `crate::input` 并调用 `input::init/on_irq/on_mouse_irq`；`input/mod.rs:47` 使用 `arch::cpu::{inb,outb}` 与 `irq_save`。
- `mm → drivers`（仅 `selftest` 构建）：`mm/dma.rs` 的 `selftest()` 调用 `drivers::edu::dma_selftest()`；该函数现已随 `dma::selftest()` 的 `#[cfg(feature = "selftest")]` 门控只存在于自测构建，生产构建不再有这条边。

更隐蔽的是**日志宏是绕过守卫的依赖通道**：`kprintln!`/`report!` 定义在 `src/kernel/src/main.rs:64-109`，展开后引用 `$crate::ui::console::ConsoleWriter`。因此 `arch/mm/task/fs/drivers/input` 全部在编译期依赖 `ui`，而 `scripts/check.ps1:173-193` 只 grep 字面量 `crate::ui`，永远查不出宏展开后的依赖。全仓库共有 351 处 `report!`、242 处 `kprintln!/kprint!`，分布在所有层（drivers 140 处 `report!`、fs 69、arch 57、main 39…）。

同时 `arch/interrupts.rs` 的 `dispatch_apic`/`dispatch_pic` 把 timer/keyboard/mouse 路由硬编码为 `match vector` 并直接调用 `input::on_irq`、`thread::on_tick`，而设备/MSI 走 `VECTOR_HANDLERS` 注册表（`arch/interrupts.rs:478-570`）：同一个中断层里“硬编码路由”与“注册表”两套机制并存，最底层 `arch` 知道调度器和 PS/2 细节。

**影响**
- 分层规则只存在于文档和两条正则里，实际依赖图不是 DAG，重构时“下层不能依赖上层”的假设不成立。
- 日志/报告是横切关注点，却被做成了直接调用具体 UI 类型的宏，任何下层模块改日志都要拉着 `ui::console` 一起编译。
- `arch` 无法独立复用或替换（例如换一个调度器或去掉 PS/2 就要改中断分发）。

**建议**
1. 新建不依赖任何上层的 `log`（或 `klog`）底座：宏只调用 `log::write(level, target, args)`，sink（serial / console）由上层注册，宏不再引用 `ui`。
2. 中断分发改为 handler 注册 + timer hook（`arch` 只负责控制器与 EOI，不知道 `input`/`thread` 具体模块）。
3. 守卫改为检查真实依赖闭包：至少同时扫描 `$crate::` 展开结果和 `use crate::{...}` 花括号导入，或直接用 `cargo-modules`/自写脚本对 `mod` 依赖建图查环。

### P0-2 测试特性与生产安全策略、生产行为耦合，诊断与测试设施留在产品路径

**状态（2026-12-23）**：已修复。写盘策略为独立 `disk-write` feature（`runtime::WRITE_ENABLED = cfg!(feature = "disk-write")`；`check.ps1` 用 `--features selftest,disk-write`，单独打开 `selftest` 仍只读）；`edu` 模块与注册、`drivers::selftest`、`xhci::selftest`、`dma::selftest`、`runtime::selftest_api` 均 `#[cfg(feature = "selftest")]`；`ahci`/`nvme` 的非 selftest `skipped` 分支已删除；`xhci.selftest` 报告键从 `init()` 移入 `selftest()`。crate 级 `#[cfg_attr(not(feature = "selftest"), allow(dead_code))]` 已移除，仅自测模块/函数/字段/常量逐项 `cfg(feature = "selftest")`；生产构建不再输出 `ahci.selftest`/`nvme.selftest` 报告键。**收尾**：诊断收敛到顶层 `diag.rs` 并只在 `selftest` 构建编译（`main.rs` 的 `mod diag`、`boot_summary`/`poll` 调用与 `demo_host::pop_event` 的 `diag::poll` 均门控）；`xhci` 的诊断记录（`SkippedHid`/`HubDiag`/设备标识/报告描述符/样本缓冲/报告计数/错误计数/`SAMPLE_PENDING`）与 `diag.rs` 子模块同样只在 `selftest` 构建存在；`input` 的 PS/2 诊断计数器（IRQ/轮询命中、首字节、8042 命令字节）与 `ps2_status`/`ps2_cmd_debug`/`ps2_port_status` 访问器只在 `selftest` 构建编译，`on_irq`/`poll_ps2` 热路径无诊断计数；`log::dropped`、`apic::x2apic_enabled`、`HidMapDecoder` 诊断方法与 `EnumOutcome.slot` 也只在 `selftest` 构建编译。生产构建（无特性）无诊断汇总、无每帧轮询、无诊断计数器，四种特性组合编译 0 警告；QEMU 生产内核冒烟启动到 `kernel.ready`/demo loop 且串口无 `[input] ready`/`[input] ps2`/`[usb] ep slot` 诊断行。以下为基线记录。

**问题**
- **只读安全策略由测试特性决定**：`fs/runtime.rs:43` 的 `pub const WRITE_ENABLED: bool = cfg!(feature = "selftest");`。生产构建“不写盘”这一真机安全策略不是独立配置项，而是绑在 `selftest` 上；为回归或调试在生产镜像打开 `selftest` 就会同时变成可写盘。
- **生产代码分支依赖 selftest**：`drivers/ahci.rs:676-689`、`drivers/nvme.rs:751-763` 用 `#[cfg(not(feature = "selftest"))]` 输出 `skipped`；`fs/runtime.rs:374-386` 的 `selftest_api()` 在非 selftest 下是空实现。
- **诊断/测试设施进入产品路径**：
  - `input/mod.rs` 导出 7 个诊断查询函数：`ps2_status`、`ps2_irq_hits`、`ps2_first_byte`、`ps2_poll_hits`、`ps2_poll_first`、`ps2_cmd_debug`、`ps2_port_status`（`input/mod.rs:1084-1140`），且 `on_irq`/`poll_ps2` 在热路径无条件累加诊断计数器。
  - `drivers/xhci.rs` 尾部约 480 行是诊断格式化/输出（`ready_summary`、`dump_input`、`dump_new_samples`，`drivers/xhci.rs:3574-4054`）。
  - `main.rs:443-480` 直接调用上述驱动内部诊断函数；`ui/demo_host.rs:238` 在 demo 主循环 `pop_event` 里**每帧**调用 `drivers::xhci::dump_new_samples()`（每帧锁 `CONTROLLERS`）。
  - `drivers/mod.rs:25-30` 把 QEMU 测试设备驱动 `edu` 无条件注册进生产内核。
- `main.rs:24` 用 `#![cfg_attr(not(feature = "selftest"), allow(dead_code))]` 全局静音未使用代码，另有 26 处局部 `#[allow(dead_code)]`。

**影响**
- 安全策略（只读挂载）与测试开关耦合，是实际的真机数据安全风险。
- 与 `DESIGN.md` 自己写的“不把测试/临时设施留在产品路径”“测试只在 selftest 特性下编译”直接冲突。
- 生产启动路径承担诊断开销和驱动内部细节依赖，`check.ps1` 断言依赖这些输出，进一步固化耦合。

**建议**
1. 把写盘策略拆成独立 feature（如 `disk-write`）或 `BootConfig` 字段，与 `selftest` 正交。
2. 诊断接口移到 `#[cfg(feature = "selftest")]` 模块，或收敛为独立的 `diag` 接口由主循环显式拉取；`demo_host`/`main` 不再直接调 `xhci::dump_*`。
3. `edu` 的注册加 `#[cfg(feature = "selftest")]`。
4. 去掉 crate 级 `allow(dead_code)`，按模块保留必要的局部 allow，恢复“编译零警告”信号。

### P0-3 全局单例 + 手工初始化顺序 + 自造 Cell 并发单元

**状态（2026-12-23，P0-3 收口后）**：已修复。`acpi::INFO` 已移除（`AcpiInfo` 由 `kernel.rs` 显式传给 `apic`/`poweroff`/`reboot`）；`Gfx` 改为单所有者（`ui::gfx::install`/`with_gfx`，`KernelHost` 用 `GfxProxy`）；`block` 注册表每设备独立锁；`runtime` 复用共享 `MountTable`；`partition` 缓存分区表。**自造 `XxxCell` 模板清零**：新增 `arch::sync::IrqLock<T>`（`lock`/`try_lock` + 面向上下文切换的 `lock_irq_off`/`release_irq_off`），`task::sync::SpinLock` 改为 `IrqLock` 的薄封装（仅叠加 lock-depth 与误用检测）；`ui::console::CONSOLE`、`input::RING`（辅助函数收 `&mut Ring` 避免嵌套加锁）、`ui::gfx::GFX`（`try_lock` 保留重入返回 `None`）、`mm::heap` 的 `PHYS`/`HEAP`（`try_lock`/`lock`）、`arch::cpu` 的 `GDT`/`TSS`/`IST1_STACK`/`PROBE`/`IDT` 与 `task::thread::SCHED`（`Scheduler`）均迁移到 `IrqLock`；删除 `ConsoleCell`/`RingCell`/`GfxCell`/`PhysCell`/`KernelHeap`/`SchedCell` 与五个 cpu `XxxCell`。调度器：不切换路径用 `with_sched`（guard 持有期间 IF=0 且不切换），切换路径用 `lock_irq_off` 取裸指针、`schedule_locked` 在 `snake_context_switch` 前 `release_irq_off`、恢复后重取标志（IF 全程为 0），`thread_trampoline` 读入口后释放；`exit` 用 `wake_locked`、`join` 用 `try_reap_locked` 避免嵌套加锁；`join` 注册 joiner 到 `block_current` 之间保持 IF=0。`Mutex`/`Semaphore`/`Completion` 保留内部 `UnsafeCell` 状态（阻塞原语的 owner/等待队列）；`entry.rs` 启动栈 `static mut` 仅由汇编引用。剩余全局单例（`device` 的 `DEVICES/DRIVERS/ROOT`、`block` 注册表、`runtime` 挂载表、`xhci` 控制器表、`pci`/`apic`/`hpet`/`vmem` 状态）均已使用 `SpinLock`/`Mutex`/原子量（无自造 Cell）。**统一 `Kernel` 上下文对象**：新增 `kernel.rs`（`Kernel` 持有 `boot`/`mem`/`paging`/`acpi`/`pci_devices`/帧缓冲事实/`ps2`/`loop_note`），`Kernel::boot` 校验 `BootConfig` 并按 `init_devices_and_interrupts`→`run_selftests`→`start_storage`→`enter_demo` 固定顺序驱动初始化，`main.rs` 只保留入口、日志宏与 `panic_handler`；全局单例仍由各模块标准原语持有（中断上下文与热路径经模块级静态访问），`check_layers.py` 将 `kernel.rs` 与 `main.rs` 一并列为组装点（允许全部）。

**问题**
内核至少 15 个独立全局状态：`acpi.rs:163 INFO`、`thread.rs:191 SCHED`、`input/mod.rs:1050 RING`、`console.rs:67 CONSOLE`、`device.rs:123-126 DEVICES/DRIVERS/ROOT`、`block.rs:56 DEVICES`、`runtime.rs:109 MOUNT`、`heap.rs:87 HEAP`、`xhci.rs:262-269,633 CONTROLLERS/OP_BASE/IR0_BASE/EVENT_PENDING/IRQ_COUNT`、`vmem.rs:41 NEXT_MMIO_VA`、`hpet.rs:20-22`、`apic.rs:55-59`、`pci.rs:37-39`、`fs/runtime.rs` 等。

- 初始化顺序只存在于 `main.rs`（576 行）的调用序列和注释里；测试与生产共享全局状态并产生顺序约束：`main.rs:418-423` 明确写着 `drivers::init` 必须在 selftest 之后，因为测试要求空 vector pool 和平衡 DMA 池。各 selftest 还要手工 `reset_ring()` 等复位。
- 有 10 个自造的 `XxxCell(UnsafeCell<T>) + unsafe impl Sync`（`acpi InfoCell`、`cpu GdtCell/TssCell/IstCell/ProbeCell/IdtCell`、`input RingCell`、`thread SchedCell`、`console ConsoleCell`、`heap KernelHeap`），已有 `SpinLock`/`Mutex` 却不用，安全性全靠“单核 + IF=0”注释。
- `acpi::info()` 返回 `&'static AcpiInfo`，在 `init` 之前也会返回 `EMPTY` 合法引用（`arch/acpi.rs:159-174`）；`arch/apic.rs:249,303,306` 仍在绕过参数偷用全局 `acpi::info()`。

**影响**
- 子系统之间靠全局变量隐式通信，初始化顺序、测试隔离、错误恢复都不可靠；任意一个 `init` 失败只能 `fatal`。
- `UnsafeCell` 单元的安全论证不可编译期检验，新增调用点很容易破坏“单核/IF=0”前提。
- 无法在宿主上实例化内核子系统做测试。

**建议**
- 引入显式的 `Kernel`/handles 上下文对象，`init` 产出资源句柄并向下传递；只读后不变的全局用 `Once` 语义。
- 先消灭 `acpi::info()`（改为传 `&AcpiInfo`）、`console::CONSOLE`、`input::RING` 三个最明显的隐式全局。
- 统一用 `SpinLock`/`Mutex`/IRQ 临界区原语，删除重复的 `XxxCell` 模板。

### P0-4 巨型文件与职责混杂

**状态（2026-12-23）**：已修复（核心巨型文件拆分完成）。后续（`c14a404`）把 `drivers/xhci/mod.rs`（3710 行）按职责拆为 `xhci/{mod,regs,ctrl,xfer,enumerate,hub,hid,diag,selftest}.rs`：`mod.rs` 344 行（驱动注册/共享状态/ISR/probe/poll/重导出）、`regs.rs` 178 行（寄存器与描述符常量）、`ctrl.rs` 944 行（控制器状态/环/bring-up/MSI/事件轮询）、`xfer.rs` 609 行（命令环/EP0/上下文/Configure Endpoint）、`enumerate.rs` 799 行（端口复位/Address Device/描述符/配置解析）、`hub.rs` 391 行（USB2 Hub）、`hid.rs` 507 行（HID 接口 setup/报告解码 `HidEndpoint::handle_report`/端点恢复）；原 `on_hid_transfer` 的报告解码块提取为 `HidEndpoint::handle_report`，跨模块项统一 `pub(super)`，对外 API 不变。`drivers/xhci`、`fs/fat32`、`fs/vfs`、`task/sync`、`task/thread` 已拆分为目录模块；本轮将 `input/mod.rs` 拆为 `input/{mod,hid,ps2,ring,selftest}.rs`（`mod.rs` 保留事件类型与重导出，`hid.rs` HID 解码/report map，`ps2.rs` 8042 驱动与 PS/2 解码器，`ring.rs` 事件环与生产/消费入口，`selftest.rs` 独立），`arch/cpu.rs` 拆为 `arch/cpu/{mod,io,features,gdt,idt,probe,crash}.rs`（`mod.rs` 只做重导出与 `init()`，`io` 端口/CR/MSR/CPUID/IF/停机循环，`features` PAT/PCID/SMEP/SMAP，`gdt` GDT/TSS/IST1，`idt` IDT/异常与 IRQ stub/`ExceptionFrame`，`probe` 可恢复故障探测，`crash` COM1 异常输出与 `exception_handler`）；`arch::cpu::*` 公开路径经重导出保持不变。其余中型文件（`partition`/`ahci`/`acpi`/`nvme`/`pci` 等）本轮未再拆。

**问题**

| 文件 | 行数 | 混杂的职责 |
| --- | --- | --- |
| `drivers/xhci.rs` | 4054 | 寄存器/TRB 原语 + 控制器状态机 + 端口/设备/Hub 枚举 + HID setup/recovery + 约 480 行诊断 dump + selftest |
| `input/mod.rs` | 2073 | 8042/PS-2 硬件驱动（端口 I/O、init、IRQ）+ HID boot 解码 + HID report descriptor 解析器（约 320 行）+ 事件环 + 7 个诊断 accessor + 约 500 行 selftest（1573-2073） |
| `task/thread.rs` | 1903 | 调度器/TCB/汇编切换 + 睡眠等待 + `lock_depth` + 4 个 selftest 入口（1044-1903，约 45%） |
| `fs/fat32.rs` | 1888 | 核心约 1100 行 + 测试约 750 行（1140-1888） |
| `fs/vfs.rs` | 993 | VFS 核心约 320 行 + 测试约 670 行（322-993，测试比核心还大） |
| `arch/cpu.rs` | 1185 | CR/MSR/CPUID + GDT/TSS/IDT + 异常 stub + `ProbeCell` 自测状态 |
| `task/sync.rs` | 990 | 原语约 560 行 + 测试约 420 行（569-990） |
| `drivers/edu.rs` | 433 | QEMU 测试设备驱动，其中 113-433 约 320 行为 selftest |

另有 `fs/partition.rs` 742、`drivers/ahci.rs` 734、`arch/acpi.rs` 794、`drivers/nvme.rs` 809、`drivers/pci.rs` 756 等。`docs/DESIGN.md` v0.2 的契约表没有为“巨型文件与职责混杂”设立条目（见其 §6 未映射结构债）。约 5–6 千行测试代码内嵌在产品模块里，靠 `cfg` 门控。

**影响**
- 单文件认知负担高、审阅困难、并行修改冲突多；协议解析、硬件访问、诊断和测试互相牵扯。
- `input/` 名义上是“输入核心”，实际含硬件驱动、纯解析逻辑、事件队列和诊断状态，无法单独做宿主单测。

**建议**
- 先拆 `xhci.rs`：按 `regs/ring/context/control/slot/enum/hub/hid/diag/selftest` 分子目录，先把 `diag`、`selftest` 搬出去。
- `input/` 拆 `ps2/`、`hid/`、`ring/`（含事件类型与队列）。
- 各模块的 selftest 移到独立的 `tests.rs` / `selftest/` 文件，核心文件只留接口。

---

## P1 — 中高

### P1-1 `heap::with_phys` 与堆分配共享 `UnsafeCell<Heap>`，闭包内分配即 UB

**状态（2026-12-23）**：已修复。`heap::with_phys` 使用独立 `PhysCell`（`UnsafeCell<PhysAllocator>` + `busy` 重入保护），与 `GlobalAlloc` 的堆状态分离；`heap::selftest` 覆盖闭包内分配。

**问题**
`HEAP` 是单个 `UnsafeCell<Heap>`（`mm/heap.rs:71-87`）；`GlobalAlloc::alloc/dealloc` 与 `with_phys` 都直接取 `&mut *HEAP.inner.get()`（`mm/heap.rs:223-286`）。`with_phys` 的约定“闭包不得从堆分配”只写在注释里。`thread::alloc_stack`（`task/thread.rs:289-330`）、`free_stack`、`device::init` 的 BAR 映射都依赖这个约定。

**影响**
闭包内一旦出现 `Vec`/`Box`/`String`（例如 `vmem::map_at`/`paging` 以后加日志或收集统计），就会重入 `alloc`，同时存在两个 `&mut Heap`，编译器不报错，直接破坏 free list 或触发未定义行为。

**建议**
把物理分配器从 `Heap` 中拆出，成为独立可锁状态（例如 `Mutex<PhysAllocator>` 或单独的无锁槽位）；`with_phys` 只借用物理分配器，不再整体借用 `Heap`。

### P1-2 控制台全局 `*mut Gfx` 与 `KernelHost` 的 `&mut Gfx` 别名，挂载靠 `Box::leak`

**状态（2026-12-23）**：已修复。`Gfx` 由 `ui::gfx::install(gfx)` 单所有者安装，控制台与 `KernelHost`（`GfxProxy`）经 `with_gfx`（IF=0 临界区）转发，内核无 `*mut Gfx`，`Box::leak` 已移除。

**问题**
- `ui/console.rs:67` 的全局 `CONSOLE` 保存 `gfx: *mut Gfx`；`main.rs:317` 调用 `console::attach(&mut gfx)` 指向 `kmain` 栈上的 `let mut gfx`，`main.rs:486` 又用 `KernelHost::new(&mut gfx, ...)` 同时持有 `&mut Gfx`。demo 中 F1 触发 `console::show()` 经裸指针再创建 `&mut Gfx`，与 `KernelHost` 的 `&mut` 形成别名（时间上错开，但违反 Rust 别名模型；`Gfx` 一旦移动或析构即悬垂）。`Console` 还依赖具体 `Gfx` 类型而非 `Canvas`/文本 sink trait。
- `fs/runtime.rs:182` 用 `Box::leak` 把分区设备泄漏成 `'static`，以满足 `Fat32<BlockCache<'static>>`；`runtime.rs:190` 的 label 同样泄漏。`MountTable` 的借用设计也导向“泄漏即所有权”。

**影响**
- 生命周期逃逸和别名依赖单线程时序，属于潜在 UB，且未来把 `Gfx` 放进结构体或支持用户态时会直接暴露。
- 内存泄漏式挂载不可卸载，限制了多卷/重挂载。

**建议**
- 让 `Gfx` 的所有权清晰：要么 console 拥有渲染目标（或持有 `Rc<RefCell>`/句柄），要么 `KernelHost` 通过 trait 把日志输出转发给 console，删除全局 `*mut Gfx`。
- `runtime` 用 `Arc<dyn BlockDevice>`/自有包装类型替代 `Box::leak`，或把 `Fat32`/`BlockCache` 的生命周期参数改为 owned。

### P1-3 I/O 完成全靠 1ms 轮询，`Completion`/MSI 没有闭环

**状态（2026-12-23）**：已修复。`device::notify_io()`（递增 `IO_GENERATION` 并唤醒 `IO_WAITERS`）唤醒 `device::wait_until`；`device::try_enable_msi`/`try_enable_msix` 在 APIC 后端统一分配向量并编程；`xhci`（MSI-X/MSI）、`ahci`（MSI，ISR 回写 `PxIS` 完成位、错误位留给 `issue()` 检查）与 `nvme`（MSI-X 表项 0 优先、MSI 回退；`INTMC` 解除屏蔽、I/O CQ `IEN=1`）的 ISR 均调用 `notify_io()`；legacy PIC 后端或无 MSI/MSI-X 能力时保留 1 tick 轮询兜底；新增 `ahci.irq`/`nvme.irq` 报告键（`msi`/`poll`/`skipped`/`none`），`check.ps1` 在 `storage-apic`/`storage-sata`/`uefi-hdd` 断言 `msi`、`bios-hdd` 断言 `poll`。以下为基线记录。

**问题**
`device::wait_until` 的实现是 `cond()` + `thread::sleep_ms(1)`（`drivers/device.rs:404-415`），NVMe、AHCI、xHCI 的每条命令/控制传输都走它（`drivers/nvme.rs:176-198,341-380,417-450`、`drivers/ahci.rs:254-296,360-365`、`drivers/xhci.rs:1787-1813`）。xHCI 的 `wait_transfer` 在条件闭包里每次还要 `CONTROLLERS.lock()`；ISR 只置 `EVENT_PENDING`，等待方从不被中断唤醒。`Completion`、MSI/MSI-X 中断目前只在 `edu` 自测里使用。

**影响**
- 每次 I/O 最坏多等 1ms（`sleep_ms(1)` 粒度），命令/控制传输枚举设备时延迟累积明显，吞吐受限。
- “中断驱动”只在 HID 输入通知上成立，块设备和 USB 控制路径实际是轮询 + 睡眠。
- `wait_until` 依赖 `time::uptime_us()`（1ms 分辨率），µs 级超时参数名不副实。

**建议**
把 MSI 向量与 `Completion` 接到驱动等待上：xHCI 的 `send_command`/`control_in`、NVMe/AHCI 的 CQ 完成都用 `Completion::wait_timeout`，轮询只保留为超时兜底或 legacy 无 MSI 路径。

### P1-4 同步原语等待队列设计 + `join` 忙等

**状态（2026-12-23）**：已修复。`task::thread` 的就绪队列（`ready_next`）、睡眠链表（`sleep_next`/`sleep_prev` 双向）与阻塞原语等待队列（`wait_next`）全部为 TCB 内嵌侵入式链，新增 `WaitQueue`（`push_current`/`remove_current`/`front_tid`/`wake_front`/`wake_all`），入队/出队/唤醒不分配、可在 IF=0 与 IRQ 上下文调用；`Mutex`/`Semaphore`/`Completion` 去掉 `VecDeque`；`Mutex::unlock` 经 `front_tid`+`wake_front` 直接移交所有权，等待者按 FIFO 无插队；`wake_ref` 直接操作目标 TCB，`sleep_unlink` O(1) 摘链（`wake(tid)` 仅按 tid 查 TCB）；`join` 用 `joiner: *mut Thread` 注册到目标 TCB 并阻塞在 `block_current()`，`exit` 直接 `wake_ref(joiner)`，不再在 ready 队列空转。以下为基线记录。

**问题**
- `Mutex`/`Semaphore`/`Completion` 的 `waiters` 都是 `Vec<u64>`：`lock`/`acquire`/`wait` 在 `irq_save()` 临界区里 `push(tid)`，可能触发堆分配；`unlock`/`release` 用 `remove(0)` 搬移整个队列；`thread::wake(tid)` 线性扫描全部线程和睡眠链表（`task/sync.rs:167-291,325-470`，`task/thread.rs:681-727`）。
- `unlock` 先把 `owner` 清 0 再唤醒一个等待者，允许其他线程插队（barging），不保证 FIFO/公平。
- `thread::join` 循环 `try_reap` 失败就 `yield_now()`（`task/thread.rs:861-876`），被等线程未退出时 join 线程在 ready 队列里空转。

**影响**
线程少时可用，但作为内核同步基础设施：OOM 时 `push` 直接 panic 而不是返回错误；线程数增长后等待路径 O(n²)；无公平性；`join` 空转消耗调度。后续任何复杂子系统（用户态、阻塞文件 I/O 并发）都会放大。

**建议**
等待队列改为侵入式链表（TCB 内置 wait link），`wake` 直接操作目标线程；`unlock` 直接移交所有权；`join` 挂到线程退出事件（`Completion` 或 exit wait list）上阻塞等待。

### P1-5 文件系统持久化语义不一致

**状态（2026-12-23）**：已修复。`fs/runtime.rs` 的 `write_file`/`mkdir`/`remove` 在返回前均调用 `m.table.flush(m.mount_id)`，模块文档明确 Durability 语义（修改操作成功返回即已落盘，只读构建统一返回 `Unsupported`）。以下为基线记录。

**问题**
`runtime::write_file` 结尾调用 `m.fs.flush()`（`fs/runtime.rs:331`），但 `runtime::mkdir`/`remove` 只调用 `Fat32::mkdir/unlink`（`fs/runtime.rs:348-361`），而 FAT32 的目录项/FAT 修改只进入 write-back 的 `BlockCache`；`Fat32::flush()`（`fs/fat32.rs:819-822`）是唯一写回入口，只在 `write_file` 和测试中被调用。`Fat32` 自身没有在 `mkdir`/`unlink`/`close` 里 flush。

**影响**
`remove`/`mkdir` 返回 `Ok` 不代表已落盘，掉电或直接关机即丢失，与 `write_file` 的持久性承诺不一致。

**建议**
统一在 runtime 层对“修改卷”的 VFS 操作包一层 flush，或在 `Fat32` 的修改操作返回前 flush；在模块文档中明确持久性保证（write-through vs flush-on-close）。

### P1-6 VFS 抽象与生产路径脱节（`MountTable` 只给自测用；分区扫描重复且结果丢弃）

**状态（2026-12-23）**：已修复。`runtime` 复用 `partition::cached_table(index)` 并挂入共享 `MountTable`，与 `vfs::selftest` 共用同一挂载表；分区探测结果缓存。

**问题**
- 全仓库只有 `fs/vfs.rs` 自己的 selftest 使用 `MountTable`（`fs/vfs.rs:662,954`）；生产路径 `runtime` 直接 `Mutex<Option<Mounted>>` 持有 `Fat32`（`fs/runtime.rs:109`），从不经过挂载表；`docs/DESIGN.md` 的 C-FS-3 却把“挂载经 `MountTable`/VFS 抽象完成”写成契约。非 selftest 构建里 `MountTable` 靠全局 `allow(dead_code)` 静音。
- `partition::probe_all()`（`fs/partition.rs:377-421`）只打印和 report，不保存分区表；`runtime::mount()`（`fs/runtime.rs:145-200`）又独立遍历所有块设备、重新 `partition::probe` 并读 boot sector，两处策略还不一致（runtime 额外要求 512 字节扇区、至少 16 块）。

**影响**
“为测试造的抽象”与生产实现并存，两套路径迟早分叉；分区探测逻辑重复，且“已探测到的分区”没有单一事实来源。

**建议**
二选一：让 `runtime` 真正使用 `MountTable`（为多卷和统一路径解析做准备），或删除 `MountTable` 只保留 `Vfs` trait。`probe_all` 产出并缓存分区表，`runtime::mount` 从缓存中挑卷。

### P1-7 中断/异常上下文调用 `kprintln!`，违反内核自定规则

**状态（2026-12-23）**：已修复。`arch/interrupts.rs` 的 IRQ 分发不再 `kprintln!`（未注册/意外向量改为 `unhandled_irqs()`/`last_unhandled_vector()` 计数）；`arch/cpu.rs` 的异常处理路径改用 COM1 `0x3F8` 直写的最小辅助（`crash_putc`/`crash_str`/`crash_hex`/`crash_dec`），文件内已无 `kprintln!`，不经过 `log`/控制台。以下为基线记录。

**问题**
`main.rs:13` 写明“interrupt handlers never draw, print normal logs or allocate”。但：
- `arch/interrupts.rs:505-510`（APIC 未注册向量）与 `559-566`（PIC 未处理 IRQ）在 IRQ 上下文 `kprintln!`；
- `arch/cpu.rs:1072-1090` 的 `exception_handler` 在 #PF/异常上下文 `kprintln!`。

`kprintln!` 会写 serial 并走 `ui::console`（换行时 `gfx.present()` 整帧拷贝），既是绘制也在中断里做慢操作。

**影响**
违反自身设计契约；中断延迟变长；异常路径依赖 console/serial 全局状态，若异常发生在这些状态被破坏之后可能二次故障。

**建议**
IRQ 路径只置标志/计数，打印交给主循环；异常路径使用不经过 console 的最小裸串口输出（或仅写内存缓冲）。

### P1-8 物理页分配器静默丢弃区域；连续物理页依赖无降级

**状态（2026-12-23）**：已修复。`PhysAllocator::init` 在插入时先合并相邻/重叠区间再判断 `MAX_REGIONS` 上限，超限区间计入 `dropped_regions`/`dropped_bytes`，summary 只统计实际入账区间并报告 `largest_contiguous_bytes`；`heap::grow` 连续页分配失败时按 `pages/2` 降级到 `need_pages`；`Gfx` 后缓冲改为最多 `MAX_BACK_SEGMENTS`（16）段分块分配并通过 `present_rows` 分段呈现；堆新段/后缓冲改用 `allocate_zeroed`。以下为基线记录。

**问题**
- `PhysAllocator::init` 中 `if count < MAX_REGIONS { ranges[count] = ...; count += 1; }`（`mm/mem.rs:134,310-345`），超过 64 个 conventional 区域的描述符被静默丢弃，但 `conventional_bytes` 仍然累加它们，summary 与实际可分配不一致；截断发生在排序合并之前，本可合并的相邻碎片段也会丢。`placed_all == false` 时直接返回 0 可用区（`mm/mem.rs:434-449`），无诊断信息。
- 连续物理页依赖散落多处且无回退：`Gfx::new` 用 `phys.allocate(pages)` 要整段连续页做后缓冲（`ui/gfx.rs:42-80`，4K 屏约 8100 页 ≈ 31.6 MiB 连续，失败即 `fatal`）；堆 `grow` 每次至少 16 页连续（`mm/heap.rs:46,196-216`），大 `Vec` 单次分配要 `need_pages` 连续；DMA 缓冲同样要求连续且 <4 GiB。

**影响**
固件内存映射碎片化或多段时：可用内存被悄悄少算/丢弃；高分屏真机可能因找不到 32 MiB 连续物理页而启动失败；堆大对象分配易失败。QEMU 环境掩盖了这些路径。

**建议**
超限时先合并再判断，仍超限则返回错误或在启动日志明确报告丢弃量，summary 按实际入账统计；启动时报告“最大连续物理块”；给后缓冲/大分配提供分块或多段回退方案。

### P1-9 构建与验证结构

**状态（2026-12-23）**：已修复（构建与验证结构）。`src/bios`（`snake-bios`，`stage2.rs`）与 `src/bios/mbr`（`snake-bios-mbr`，`mbr.rs`）纳入 workspace members，`cargo check --target x86_64-unknown-none --release` 0 警告；纯逻辑抽为 `src/logic`（`snake-logic`：`#![cfg_attr(not(test), no_std)]`、`#![forbid(unsafe_code)]`，`elf`/`fat`/`hid`/`iso9660`/`partition`/`path` 六模块 30 个宿主单测，`cargo test -p snake-logic` 秒级通过），内核的 VFS 路径规范化、`fat32`、分区解析、HID report map 与 loader 的 ELF/ISO-9660 均改为复用 `snake_logic`（内核/loader 只留包装与硬件侧逻辑）；`scripts/check.ps1` 拆为入口（参数/流程/汇总）+ `scripts/lib/{check-helpers,check-modes,check-runner,check-assertions,check-lint}.ps1`，新增 `Invoke-Lint`：clippy 经 GNU cargo + `RUSTC_WORKSPACE_WRAPPER=clippy-driver.exe` 覆盖 `kernel/demo/logic/bios/bios-mbr`（`selftest,disk-write`，0 警告），`rustfmt --check` 覆盖小 crate 共 15 个文件；内核链接参数迁入 `.cargo/config.toml` 并删除 `src/kernel/build.rs`；C-TEST-1 的时序依赖已消除（`scripts/run-qemu.py` 以 `report.json` 的 `kernel.ready=1` + `boot.source` 判就绪，`entering demo loop` 仅作展示文案）。保留未做：ABI 偏移断言在 `boot-abi` 与 stage2 仍各写一份；BIOS stage2 的 ISO-9660/ELF 加载仍是独立实现（未链接 `snake-logic`）；内核树（约 1,400 处差异）未批量 rustfmt，`loader` 因 `uefi` crate 不在 clippy wrapper 范围；`tools/mkbios.py` 仍直接调 rustc 编译 stage2/mbr（与 workspace 共用同一源码）。以下为基线记录。

**问题**
- `src/bios`（`stage2.rs` 1571 行 + `mbr.rs` 192 行）不在 Cargo workspace（根 `Cargo.toml` 的 members 只有 `boot-abi/loader/kernel/demo`），由 `tools/mkbios.py` 直接调 rustc，`cargo check/clippy` 与 rust-analyzer 覆盖不到；ABI 偏移断言在 `boot-abi` 和 stage2 各写一份。
- loader（`src/loader/src/{elf,iso9660}.rs`）与 BIOS stage2 各自实现 ISO-9660 + ELF 加载，跨语言重复。
- 没有 `#[cfg(test)]`，kernel bin 设了 `test = false`；FAT32、VFS 路径规范化、HID report map 解析、MBR/GPT、ISO-9660、ELF 等纯逻辑都只能整机 QEMU selftest，无法在宿主秒级回归。
- `scripts/check.ps1` 851 行同时承担 layering guard、15 条 QEMU 链路（另有 2 条 ACPI 关机/重启动作）与断言，没有 clippy/fmt 检查；layering guard 是两条正则且存在 P0-1 的宏盲区；回归时序仍依赖自由日志文案 `entering demo loop`（`docs/DESIGN.md` 的 C-TEST-1 自认）。
- `error::Error` 只有 `Kind + &'static str`，无法携带动态上下文（设备/LBA/路径）；全内核 94 处 `let _ =`/`unwrap_or` 吞错需逐类区分是否合理（selftest 中 13 处 `unwrap/expect/panic` 纪律良好）。

**影响**
BIOS 引导代码是回归盲区（只能靠 QEMU 链路间接验证）；纯逻辑改动回归成本高；脚本继续膨胀且无静态检查。

**建议**
把 `src/bios` 纳入 workspace 或至少 CI 做 `cargo check`；把纯逻辑抽成宿主可测的 crate（fat32、partition、hid parser、vfs path、iso9660、elf），用 `cargo test` 秒级回归，QEMU 只保留硬件集成；`check.ps1` 拆分模块并接入 clippy/fmt。

### P1-10 文档失真：README 严重过期，`DESIGN.md` 多处漂移（已修复）

**状态**：已随 2026-12-22 文档同步提交修复——README 按当前实现重写；`DESIGN.md` 重写为 v0.2 规范（C-DOC-1：不写死行数/链路数等易变事实），v0.1 的漂移随之消除；本评审的引用与统计口径同步。以下保留基线 `f4e41cf` 时的问题记录。

**问题（基线时）**
- `README.md` 仍描述：FAT16 磁盘镜像（28-31、69 行）、`BIOSBOOT.IMG` 为 1.44 MiB 软盘格式且内含 stage1+stage2+kernel.elf（70、98-99、111 行）、ISO 约 7.2 MiB 且 BIOS 走软盘仿真（71、102、192 行）、`check.ps1` 只跑三条链路共 25 项断言（82、181 行）、“双引导仅覆盖光盘启动路径…把 ISO 写到 U 盘 BIOS 无法启动、缺少 isohybrid MBR”（193 行），以及“内核单线程、关中断、轮询键盘、没有文件系统驱动”（184-195 行）。这些都与当前实现（hybrid ISO、BIOS stage2 从 ISO-9660 流式读内核、FAT32 数据盘、15 条 QEMU 链路 + 2 条 ACPI 动作、高半区内核 + 调度器/线程/同步/文件系统）相反。
- `DESIGN.md` 小漂移：`main.rs` 写“已从 712 行降到约 392 行”（216 行）实际 576 行；同一篇 113 行“14 条 QEMU 链路”与 143 行“8 条主链路”并存；54-55 行称 `device::init` 成为设备表“唯一持有者”，实际 `device::init(root, &pci_devs)` 是拷贝，`main.rs` 之后仍持有 `pci_devs` 传给 `pci::selftest`（`main.rs:408`）。v0.2 重写后这些行号与说法已不存在。

**影响**
这个项目的设计哲学靠文档传递，“明约”文档失真会直接误导后续开发与评审；README 是入口文档，过期最伤新读者。

**建议**
按当前实现重写 README 的“快速开始/产物/启动链路/已验证/已知边界”各节（已完成）；`DESIGN.md` 中的行数、链路数、所有权描述改为不写死数字或随代码更新（C-DOC-1），并在回归里加一条“文档引用文件/数字”的轻量检查（可选）。

---

## P2 — 中

### P2-1 设备实例状态无统一归属，多实例支持不一致

**状态（2026-12-23）**：已修复。`Device` 增加类型化 driver data（`set_driver_data<T: 'static>`/`driver_data<T>()`/`driver_data_mut<T>()`，表级 `with_driver_data<T, R>(index, f)`/`with_driver_data_mut<T, R>(index, f)`），驱动状态按设备实例归属；`device::init(root, pci_devs: Vec<PciDevice>)` 按值接管设备表（`Kernel` 在 `device::init` 前用 `core::mem::take` 取出 `pci_devices` 跑 `pci::selftest`）；多实例统一为“每个绑定设备一个驱动实例，运行时状态为 driver data 中的 `Arc<Mutex<Ctrl>>`，注册到 `block` 的是薄句柄”：NVMe/AHCI 删除只取首个匹配的 `find_controller()`，改为遍历设备表按 driver data 取实例（AHCI 每个控制器槽独立 MSI 向量 `isr0..isr3`）；xHCI 删除全局 `CONTROLLERS`，每个控制器挂 `XhciDevice` driver data 并经 `SLOT_DEVICE` 槽位表 `ctrl(ci)` 访问（最多 4 个控制器，bring-up 失败回滚槽位）；edu 保持单实例（QEMU 仅一个 edu 设备，已在模块文档声明）。以下为基线记录。

**问题**
`drivers/device.rs:55-72` 的 `Device` 只有匹配信息和资源表（mmio/io/vector/state/driver 名），没有 driver-private data 槽位。于是实例状态分散在四处：NVMe/AHCI 把控制器对象放进 `block::DEVICES`（`drivers/nvme.rs:715`），xHCI 放全局 `CONTROLLERS`（`drivers/xhci.rs:633`），edu 用静态 `MSI_*`（`drivers/edu.rs:51-53`）。NVMe/AHCI 各自 `find_controller()` 只取第一个匹配设备（`drivers/nvme.rs:143-154`、`drivers/ahci.rs` 同名函数），而 xHCI 支持最多 4 个控制器（`drivers/xhci.rs:259`）。另外 `device::init` 是拷贝设备表而非接管所有权，与 `DESIGN.md:54-55` 描述不符。

**影响**
设备模型只完成“匹配 + 资源分发”，没有“驱动实例”概念；多实例设备支持不一致；驱动无法通过设备句柄拿到自己的状态。

**建议**
给 `Device` 增加类型化 driver data（`Option<Box<dyn Any>>` 或带类型的实例句柄），驱动按设备实例持有状态；统一多实例策略；`device::init` 改为按值接管 `Vec<PciDevice>` 或更新文档。

### P2-2 块设备裸下标句柄 + 全局锁跨整次 I/O

**状态（2026-12-23）**：已修复。块设备句柄改为 `DeviceId { slot, generation }`，每设备独立锁（注册表锁不跨 I/O），`&mut D` 转发实现；`BlockCache<D>` 按值持有设备。

**问题**
`block::DEVICES` 是 `Mutex<Vec<Box<dyn BlockDevice>>>`（`fs/block.rs:56`）。`remove(index)` 会平移后续索引（`fs/block.rs:69-77`），而 `runtime::mount` 的 `KernelPartition` 长期保存 `index`（`fs/runtime.rs:60-68`）；`block::with_device` 在持有全局 `DEVICES` 锁期间执行整个读写（`fs/block.rs:87-90`），驱动在等待 I/O 时一直持锁，其他线程连 `block::info` 都拿不到。目前只有 selftest 会 `remove`，所以未暴露。

**影响**
API 已暴露“可移除注册表 + 长期下标引用”的危险组合（以后加热插拔/卸载会指向错误设备）；所有设备 I/O 被一把全局锁串行化。

**建议**
用 generation id 或 `Arc<dyn BlockDevice>` 作为句柄；锁只覆盖查找/克隆句柄阶段，I/O 在锁外进行。

### P2-3 页清零责任无统一契约

**状态（2026-12-23）**：已修复。`PhysAllocator::allocate` 注释明确返回内容未定义、需要确定性清零时用 `allocate_zeroed`；堆新段（`heap::grow`）与帧缓冲后缓冲（`Gfx` 各段）改用 `allocate_zeroed`，线程栈在 `alloc_stack` 分配后显式清零，DMA 缓冲在自测/使用前清零；清零责任按调用方逐项写入接口注释与 DESIGN C-MEM-3。以下为基线记录。

**问题**
`PhysAllocator::allocate` 明确返回未清零页（`mm/mem.rs:521` 注释），清零靠调用方自觉：`alloc_stack` 清零（`task/thread.rs:306-310`），堆新段不清，`Gfx` 后缓冲不清。

**影响**
当前功能无害，但一旦有用户态或跨域复用就是信息泄漏面，且“谁负责清零”没有接口层面的约定。

**建议**
提供 `allocate_zeroed`，或统一在分配器层清零并写入接口文档；明确 DMA/堆/栈各自的安全前提。

### P2-4 编译告警与错误信号被削弱

**状态（2026-12-23）**：已修复。`error::Error` 增加 64 字节内联动态上下文（`context(fmt::Arguments)`/`context_str`/`context_text`，`Display`/`Debug` 带上下文），块 I/O、VFS、FAT32、分区、驱动 bring-up、PCI 能力等关键失败点附加上下文；新增 `error::best_effort()`（24 处调用），52 处 `let _ =`/25 处 `unwrap_or` 逐类审计：清理/回滚/轮询/格式化到 `String` 等尽力而为路径改 `best_effort()` 或保留 `let _ =` 并注明原因，真实错误改为向上传播；局部 `allow(dead_code)` 由 40 处精简到 27 处（删除真实死代码，仅留数据模型字段/公开 API 常量/仅 selftest 使用项并逐项注明）；clippy（内核/demo/logic/bios/bios-mbr）0 警告并纳入回归。以下为基线记录。

**问题**
- `main.rs:24` 全局 `#![cfg_attr(not(feature = "selftest"), allow(dead_code))]`，另有 26 处局部 `#[allow(dead_code)]`（如 `fs/runtime.rs:336-372` 的 5 个 API、`drivers/device.rs` 多处、`ui/gfx.rs:260,269`），真实死代码和“仅 selftest 使用”的代码被一起静音。
- `error::Error` 只有 `Kind + &'static str`（`error.rs:44-47`），无法携带设备地址、LBA、路径等动态上下文，复杂失败只能靠日志。
- 94 处 `let _ =`/`unwrap_or` 忽略错误，需区分 best-effort 清理（如恢复设备状态）与遗漏处理。

**影响**
“编译零警告”这一信号失效；错误诊断信息不足；吞错点缺乏统一审计。

**建议**
移除 crate 级 allow，按项标注；给 `Error` 增加可选动态上下文（或错误上下文栈）；对 `let _ =` 加注释说明或改为显式 `best_effort()` 辅助函数。

### P2-5 `snake-demo` 的 `Host`/`Snapshot` 过宽且承担持久化/报告职责

**状态（2026-12-23）**：已修复。`Host` 拆出 `StorageHost`，且只暴露 `session()`（返回 `Session { high_score, boot_count }`）与 `save_high_score(score)`；`/SNAKE.HI`、`/SNAKE.LOG` 路径、十进制文本格式、读写与 `fs.hiscore.*`/`fs.bootlog*` 报告回调全部移入 `ui::demo_host::KernelHost`，demo 核心不再接触文件系统或报告契约；`Snapshot` 拆为 `BootInfo`/`VideoInfo`/`MemInfo`/`HeapInfo`/`ThreadInfo`/`SyncInfo`/`PlatformInfo`/`StorageInfo` 8 个子结构；`draw_scene` 拆为 `draw_top_bar`/`draw_info_panel`/`draw_play_field`/`draw_footer`/`draw_cursor`。以下为基线记录。

**问题**
- `Snapshot` 平铺 45 个字段（`src/demo/src/lib.rs:69-116`），`demo_host.rs:119-220` 用约 80 行逐字段映射所有子系统内部统计；每加一项统计要同时改 demo crate、`demo_host` 和绘制代码。
- `Host` trait（`src/demo/src/lib.rs:130-166`）混了画布、事件、帧同步、文件服务，以及 `on_high_score`/`on_boot_log` 这类明确为内核 `[report]` 契约服务的回调；`run()` 里还硬编码 `/SNAKE.HI`、`/SNAKE.LOG` 并负责写文件（`run()` 337-492 行，`draw_scene` 492-769 行一个函数 277 行）。
- 这与 `main.rs:18-20` 及 `DESIGN.md` 声称的“`snake-demo` 只依赖 `Host`/`Canvas`、不假设任何内核特权”的定位不符——demo 实际知道内核的持久化路径和报告契约。

**影响**
demo 与内核统计结构强耦合，子系统增减会波及示例程序；示例程序的职责不纯（游戏 + 持久化 + 报告）。

**建议**
`Snapshot` 按子系统分组（Boot/Heap/Thread/Storage/Video）或改为键值对列表；把持久化和报告回调移出 demo 核心，由 host 侧拦截事件完成；`draw_scene` 按面板拆分。

### P2-6 工具链未固定：`rust-toolchain.toml` 使用浮动 `stable`，无 `rust-version`

**状态（2026-12-23）**：已修复。`rust-toolchain.toml` 固定 `1.100.1-x86_64-pc-windows-gnu`，`Cargo.toml` 设置 `rust-version = "1.100"`；`common.ps1::Show-Toolchain` 校验实际 rustc 与锁定通道。

**问题**
`rust-toolchain.toml` 只写 `channel = "stable-x86_64-pc-windows-gnu"` 和两个 target，没有固定版本号；`Cargo.toml` 也没有 `rust-version`。仓库内 `.tools` 当前实际是 `rustc 1.100.1 (20ddd0171 2026-11-25)`，但 `Cargo.lock` 只锁 crate 版本，锁不住编译器。内核依赖 `-C code-model=large`、`-C no-redzone=y`、`global_asm!`、内联汇编、自定义 `linker.ld` 和 `-C panic=abort` 等对编译器/链接器行为敏感的特性。

**影响**
任何一次 `rustup update` 或换机器安装最新 stable 都可能改变代码生成、段布局、内联汇编约束检查或链接结果，回归结论不可复现；出问题时无法判断是代码改动还是编译器漂移。

**建议**
把 `channel` 固定到具体版本（如 `1.100.1-x86_64-pc-windows-gnu`），workspace 增加 `rust-version`；`check.ps1` 开头打印 `rustc -Vv`，并在版本不符时提示。

### P2-7 MBR 扩展分区（EBR 链）不支持且未在文档声明

**状态（2026-12-23）**：已修复。`partition` 支持 MBR 扩展分区（EBR 链，类型 0x05/0x0F/0x85，最多 32 个逻辑分区）并缓存分区表；`partition::selftest` 覆盖。

**问题**
`parse_mbr` 只遍历 MBR 分区表的 4 个主分区项（`fs/partition.rs:158-189`）；扩展分区类型 `0x05`/`0x0F`/`0x85` 落入 `_ => PartitionKind::Other`，从不遍历 EBR 链。`DESIGN.md` 只写“`partition.rs` 解析 MBR/GPT”，没有说明逻辑分区不支持。另外 `parse_mbr` 只要发现任意一条主分区项 `start + count` 越界就整盘返回 `Corrupt`（`fs/partition.rs:170-175`），一个脏项会让 `runtime::mount` 跳过整块盘。

**影响**
真机 MBR 磁盘/启动盘上 FAT32 卷位于逻辑分区时永远挂载不到，且日志里只显示 `other` 分区，容易被误判为“没有 FAT32 分区”。这属于真机兼容性缺口，不是 QEMU 夹具能覆盖的路径。

**建议**
实现有界 EBR 链遍历（限制深度/环检测），或在文档与启动日志中明确声明“仅扫描主分区”；`parse_mbr` 对单条越界项改为跳过并告警，而不是整盘失败。

---

## P3 — 低（清理 / 细节）

### P3-1 FAT32 文件时间戳硬编码

**状态（2026-12-23）**：已修复。新增 `arch/rtc.rs`（CMOS RTC）与 `task::time::fat_now()`，FAT 目录项时间戳取当前时间，RTC 不可用时回退固定时间（2024-01-01 09:17:02）。

`FIXED_TIME`/`FIXED_DATE`（`fs/fat32.rs:53-54`）在创建目录项时直接写入（`fs/fat32.rs:684`），内核没有 RTC 驱动，新建/修改文件时间永远是固定值。对演示无影响，但接用户态工具后会暴露；建议至少在 scope 注释中注明，或预留 RTC 接口。

### P3-2 控制台每行日志 `present()` 整帧

**状态（2026-12-23）**：已修复。`ui/console.rs` 维护 `dirty_top`/`dirty_bottom` 脏行范围，换行与重绘路径调用 `present_dirty` → `Gfx::present_rows(y0, y1)` 只拷贝脏行；整帧 `present()` 仅用于初始清屏/模式切换。以下为基线记录。

`ui/console.rs:333-360` 的 `write_str` 在每个换行且可见时调用 `g.present()`，为全屏后缓冲拷贝；4K 下每次约 32 MB，启动日志数百行时开销明显。建议按脏行局部刷新或限频 present。

### P3-3 测试夹具与格式定义双份维护

**状态（2026-12-23）**：已修复。新增 `scripts/check_fixtures.py`，由 `check.ps1` 在构建前校验 4 个 FAT32 夹具常量与 `tools/mkfat.py` 一致。

`fs/fat32.rs:35` 注释明写 “Test volume contents shared with tools/mkfat.py (keep in sync)”，`HELLO.TXT` 等夹具在 Rust 与 Python 各一份；GPT/MBR/ISO 结构也在 `fs/partition.rs` 与 `tools/mkdisk.py`/`mkiso.py` 各实现一遍。建议由脚本生成共享清单文件，或加一条回归断言校验两边一致。

### P3-4 `scripts/run.ps1` 硬编码个人机器路径

**状态（2026-12-23）**：已修复。新增 `scripts/common.ps1`（`Find-Python`/`Show-Toolchain`），`run.ps1`/`check.ps1`/`make-iso.ps1` 不再硬编码个人路径。

`scripts/run.ps1:22` 的 Python 兜底路径写死为 `C:\Users\WYB51\AppData\Local\Python\pythoncore-3.15-64\python.exe`，并带 `-3.15` 参数；换机器或进 CI 即失效。建议只保留 `Get-Command` 查找并给出清晰报错。

### P3-5 `docs/ROADMAP.md` 把计划、状态与逐提交排查日记混在 146 KB 单文件

**状态（2026-12-23）**：已修复。逐提交开发记录拆到 `docs/HISTORY.md`，`docs/ROADMAP.md` 只保留路线与状态。

`docs/ROADMAP.md` 共 380 行、约 146 KB，前半是阶段路线图与能力对照，305-380 行却按提交追加了“真机输入排查/启动屏幕控制台/xHCI Hub 枚举”等逐条排查日记（含背景、根因、改动、验证）。两类内容生命周期不同（计划会更新，日记只增不改），混在一起既难检索也难维护。建议拆为 `docs/ROADMAP.md`（计划与状态）与 `docs/journal/`（按日期/提交的记录）或 `CHANGELOG.md`。

### P3-6 输入键码模型只有 6 个键，不足以支撑控制台/用户态

**状态（2026-12-23）**：已修复。`Key` 扩展为完整 USB HID usage page 0x07（0x04..=0x73：字母/数字/标点/锁键/F1..F24/PrintScreen/Pause/Menu/Power/导航/小键盘/国际反斜杠，加 0xE0..=0xE7 修饰键）；`map_hid_key` 提供完整 usage→`Key` 表；`HidKeyboardDecoder` 与 `HidMapDecoder` 解析修饰位图（描述符新增 `mods_bit`/`mods_count`）并对修饰键做 make/break diff；PS/2 `map_make`/`map_extended` 补齐主键区、左右修饰键、锁键、小键盘与扩展键；新增 `LedState`（Caps/Num/Scroll）由锁键按下切换、`input::leds()` 暴露实时状态，PS/2 在 `poll_ps2` 通过 `0xED` 命令同步键盘 LED；`input::selftest` 覆盖修饰键、完整 usage 表样本、锁键 LED 与 PS/2 扩展键。剩余限制（已在 DESIGN §7 声明）：USB HID 输出报告（SET_REPORT 写键盘 LED）尚未发送，PS/2 `Pause`（`0xE1` 序列）未解码。以下为基线记录。

`input/mod.rs:65-78` 的 `Key` 只有 `Up/Down/Left/Right/Enter/F1` 六个值；`map_hid_key`（`input/mod.rs:246-256`）和 PS/2 的 `map_make`/`map_extended`（`input/mod.rs:1546-1572`）只映射这几个键（WASD、方向键、Enter、F1），其余键在解码阶段被直接丢弃；也没有修饰键、LED 状态和完整 USB HID usage 表。当前只服务 demo，够用；但既然 `input/` 定位为“统一输入核心”，在接控制台或用户态之前需要先补全键码模型（至少字母/数字/修饰键 + usage→Key 表），否则 input 层无法被复用。

### P3-7 ACPI `_S5_` 采用字节模式扫描，无 AML 上下文校验

**状态（2026-12-23）**：已修复。`parse_s5` 增加 AML 上下文校验（`NameOp` 前缀与包边界）。

`arch/acpi.rs:344-366` 的 `parse_s5` 在 DSDT 字节流里用 `windows(4)` 找第一处 `_S5_`，然后假定紧跟 `0x12` 包并读两个整数；没有校验前面是否是 `NameOp`（`0x08`）、是否位于字符串字面量/方法名中、包长度是否越界，也不看 SSDT。多数固件能工作（注释已称 “minimal AML scanner”），但真机遇到多定义或字符串误匹配时可能取到错误的 `SLP_TYP`。建议至少校验 NameOp 前缀与包边界，或优先使用 FADT reset register 做兜底，并在文档中标明这一限制。

### P3-8 工具脚本：QEMU 下载无校验和；运行产物固定文件名不支持并行

**状态（2026-12-23）**：已修复。`fetch_qemu.py` 增加 SHA-256 校验；`run-qemu.py` 支持 `--run-dir`、`--monitor-port`、`--prepare-images`，`check.ps1` 默认并行链路。

`tools/fetch_qemu.py:83-98` 从镜像站下载 QEMU 包时只检查文件大小 `> 1000`，没有 sha256/签名校验（解压用了 `filter="data"`，有基本路径防护）；`scripts/run-qemu.py` 的中间产物固定写在 `build/` 下同名文件（`esp.img`、`serial.log`、`screen-1.png` 等），同时跑两条链路会互相覆盖。建议在脚本里固定并校验包哈希；运行产物按链路/临时目录隔离。

---

## 做得好的地方

- `boot-abi` 对 `BootConfig`/`EfiMemoryDescriptor` 做 `offset_of!`/`size_of` 编译期断言，UEFI loader 与 BIOS stage2 共用同一 ABI（stage2 的偏移常量取自 `boot_abi`）。
- `error::Kind` 类型化错误、调用方按 `kind()` 分支而不是比较字符串；panic/unwrap 极少且集中在测试。
- 模块级文档非常完整，多数非显然的硬件/并发不变量都有注释（这反而让本次评审更容易定位问题）。
- `selftest` 编译特性 + `[report] key=value` 机器契约 + `check.ps1` 15 条 QEMU 链路（另有 2 条 ACPI 动作）的整体“自证”思路；`DESIGN.md` 主动列出部分债务。
- 双后端（PIC/PIT 与 APIC/IOAPIC/LAPIC timer；ECAM 与 legacy PCI；PS/2 与 USB HID；NVMe 与 AHCI）都进同一条回归，可强制选择。
- `snake-demo` 独立 crate 的方向正确（尽管接口过宽，见 P2-5）。

## 建议的修复顺序

1. **P0-1** 日志/报告从 `ui` 解耦 + 加固 layering guard（已完成，2026-12-22：独立 `log` 底座、中断注册 hook、`PageAlloc` trait、真实依赖图守卫；剩余异常打印见 P1-7）。
2. **P0-2** `WRITE_ENABLED` 与 `selftest` 解耦，诊断钩子与 `edu` 纳入 feature 门控（部分完成：写盘策略拆为 `disk-write`、`edu`/自测入口门控、诊断收敛到 `diag`；crate 级 `allow(dead_code)` 已移除、仅自测项逐项门控、四种特性组合 0 警告；剩余生产诊断计数器/汇总）。
3. **P1-1、P1-2** 拆 `heap::with_phys` 的共享 `&mut Heap`；理清 `Gfx`/console 所有权，去掉 `Box::leak`。
4. **P0-4** 拆 `xhci.rs`、`input/mod.rs`，把 `diag`/`selftest` 移出产品文件（已完成，2026-12-23：`xhci`/`fat32`/`vfs`/`sync`/`thread` 目录模块 + `input/{hid,ps2,ring,selftest}` + `arch/cpu/{io,features,gdt,idt,probe,crash}`）。
5. **P0-3** 收敛全局状态：先 `acpi::info()`、`console::CONSOLE`、`input::RING`，再 `device`/`block`/`runtime` 注册表（已完成，2026-12-23：自造 `XxxCell` 清零、`thread::SCHED` 迁 `IrqLock`、其余全局单例统一为 `SpinLock`/`Mutex`/原子量；新增 `kernel.rs` 的 `Kernel` 上下文对象并下沉初始化顺序，`main.rs` 仅留入口/宏/panic handler）。
6. **P1-3、P1-5、P1-6** 驱动等待接入 `Completion`/MSI；统一持久化 flush 语义；让 VFS 挂载表或分区缓存真正进入生产路径。
7. **P1-4、P1-8** 同步原语换侵入式等待队列；物理页分配器超限报错 + 连续块降级。
8. **P1-9、P2-\*** 纯逻辑抽宿主可测 crate、bios 入 workspace、清理告警与 demo 接口（已完成，2026-12-23：`snake-logic` 宿主单测、bios 入 workspace、`check.ps1` 拆分 + clippy/fmt、`Error` 动态上下文与吞错审计、driver data 与多实例统一）；固定工具链版本（P2-6）、demo 接口（P2-5）已完成；P1-10（README 重写与 DESIGN 重写）已随 2026-12-22 文档同步完成。

## 专题建议：日志子系统（固定输出 vs dmesg 式）

现状是“格式化即输出”：`kprintln!`/`report!` 同时写 serial 和 `ui::console` 的 240×80 字符网格 + 16 KB 预缓冲，滚屏即丢；为弥补这点已经长出大量驱动内诊断接口（见 P0-2）。建议采用 Linux dmesg 的骨架但分阶段，不要照搬全部复杂度：

- **阶段 1（现在）**：新建独立 `log` 模块，不依赖 `ui`/`serial`；固定大小静态 ring（32–64 KiB），记录 `{ seq, tick_us, level, target, kind: Log | Report, text }`，写满覆盖最旧并记 `lost`；写入走 IF=0 临界区、不分配。serial / console / ring 三个 sink 由外部注册。`report!` 记为 `Report` 类型并照旧向 serial 输出 `[report] key=value`，`check.ps1` 零改动。控制台 F1 重放改为从 ring 取末尾 N 行，删除 `PRE_BUF` 与网格历史双份存储。这同时直接解决 P0-1 的宏依赖和 P1-2 的一部分 console 耦合。
- **阶段 2（有用户态后）**：暴露按 `seq` 续读的 `klog_read(cursor, buf)` / `klog_size` / `klog_clear`，用户态 `dmesg` 只负责读取与格式化，天然支持 `dmesg -w` 式跟随；级别过滤放在读取侧与 console sink 侧。不要把日志写进文件系统（早期无 FS，生产 FAT32 只读），持久化交给用户态工具。
- **边界**：`[report]` 是回归契约，保持 key 固定、独立于自由文案；重复日志（绝对指针、xHCI 轮询）在 log 层提供可选 ratelimit，替换现在散落在 `demo_host` 的手工限流。

## 附：未列为缺陷的已知范围限制

以下均在代码或 `DESIGN.md` 中明确声明为当前阶段的范围取舍，不计入本次问题清单：

- 单核、ring 0、暂无 SMP/用户态/POSIX 兼容层。
- FAT32 仅支持 512 字节扇区、8.3 短名、无 LFN 创建、文件上限 4 GiB−1。
- BIOS stage2 仅处理前 4 GiB 的 E820 区间；VBE 仅支持 32bpp direct-color 线性帧缓冲。
- `snake-demo` 目前与内核同地址空间链接，`demo_host.rs` 是临时适配层，待用户态落地后替换。
- 文件系统运行时只挂载首个 FAT32 分区、不卸载。
