# SnakeOS-rs 内核设计契约

SnakeOS 是以 Rust 为主要开发语言的通用操作系统。采用 Unix 风格的进程、文件、管道与终端模型，逐步提供 POSIX 源代码兼容能力，独立维护原生 ABI、SDK 和应用生态。

- 内核以版本化的系统调用、定宽整数和明确的 C 布局为边界。原生 Rust SDK 在用户态封装句柄、所有权和错误。libc、Rust std 负责适配标准接口。
- 兼容性按使用习惯、源码重编译、二进制兼容分层验收。优先满足 Rust 工具链和常用 Unix 软件的源码移植需求。Linux 二进制兼容留待自举后评估。
- 设备机制和资源隔离由内核提供，语言、输入法、包管理、桌面及应用策略放在用户态。诊断键和错误码保持稳定，翻译仅影响面向用户的文本。
- `src/user/coreutils/src/bin` 中每个入口独立链接为 `/BIN/*.ELF`，构建脚本按文件名收集。Shell 保留会话内建命令。进程的工作目录与 FD 表同寿命，fork 时独立复制，替换映像时保留。Shell 使用 `execve` 传递环境，所有程序保留原始 `argv[0]`。`LC_ALL`、`LC_MESSAGES`、`LANG` 依次决定消息语言，`TZ` 和其他 `LC_*` 暂只传递。
- `edit` 采用 UTF-8 字节偏移和字符显示列定位。保存以 `O_CREATE | O_EXCL` 新建同目录临时文件，写入、同步、关闭成功后用 `rename` 替换。硬链接的其他名称保留旧内容。未检测并发编辑冲突，后保存者覆盖同一路径。
- 用户态 `liblocale` 按消息常量选择译文，缺失时回退英文。Shell 持有会话语言，独立执行 `locale zh_CN` 或 `locale en_US` 可更改设置，管道内的更改随子进程退出而失效。命令名、路径、文件内容和 errno 名称保持原样。

## 1. 全局前提

- **G1** 单核；内核 ring 0 + 用户 ring 3（阶段 7 起，见 §5.7）；无 SMP、无 POSIX 兼容层（仅 §5.7 声明的子集）。Snake 以独立用户态 ELF 运行。
- **G2** x86-64、4 KiB 页；内核加载在固定物理地址，启动早期建立直接映射；QEMU 为回归夹具，真机为补充验证。
- **G3** 进入 `kmain` 时 IF=0；GDT/IDT、页表、ACPI 解析等只能在关中断下完成的初始化在开中断前结束。
- **G4** 生产构建不带 `selftest` 特性；回归构建带 `selftest`。写盘策略必须与 `selftest` 正交（见 C-FS-1）。
- **G5** 固件经 `BootConfig` 一次性交接，内核随后独立运行。

### 新服务的边界

SnakeOS 保留现有调度、内存、驱动和文件系统。新增功能先评估能否作为独立 Ring 3 ELF 运行。内核检查资源访问和凭据，用户态决定服务启动、重试、输入法和桌面策略。可选服务故障不得阻断启动、诊断和恢复。

首个示例在 [services/log](../src/user/services/log)。`logger` 创建两条 `O_CLOEXEC` 管道并 fork，子进程用 `dup2` 将请求读端和应答写端放到 0、1，再执行 `/BIN/LOGD.ELF`。父进程关闭不用的端点，逐条请求并核对应答，关闭写端后等待子进程。服务读到 EOF 后退出。它只写 `/tmp/logd.log`，不接管内核日志。

[libipc](../src/user/libipc/src/lib.rs) 的管道接口使用单读者、单写者阻塞字节流。帧头以两字节 `SI` 开始，版本号 1 和操作码各占一字节，再跟小端 u32 请求号和负载长度，负载上限 512 字节。日志请求为一行 UTF-8，应答为小端 i32 错误码，0 表示成功。截断帧、版本不符或超长帧结束连接。当前没有服务发现、客户端授权、超时或自动重启。独立地址空间不限制进程访问其他可写文件。

## 2. 设计原则

内核持有运行时资源。模块以显式接口交互。兼容与现代后端共用上层语义，均须有可执行的回归检查。

## 3. 决策优先级

正确性与真机安全优先。显式契约优先于便利，两类后端的回归优先于新功能。开发构建启用自测，生产构建排除自测。强制后端不可用时报告原因并停机。

## 4. 评审要点

变更时检查资源归属、失败回滚、锁与中断上下文、两类后端和生产构建。改变全局前提须复审相关契约。

## 5. 契约清单

### 5.1 启动与 ABI

**C-ABI-1 引导交接布局与版本固定**

引导层写入 `#[repr(C)] BootConfig`，内核核对魔数与版本。当前 v5 共 136 字节，偏移 120/128 存放 `initrd_base`/`initrd_size`，未加载时为 `0/0`。布局变化须提升版本并同步两端断言。

UEFI 只从启动设备的 ESP 或对应 ISO 取内核，initrd 必须与内核同卷。BIOS 从启动盘读取并检查 128 MiB 起的目标区域位于可用 E820 内存且不与内核重叠。两者先检查 32 MiB 上限，再装入低于 4 GiB 的 `EFI_LOADER_DATA` 页。内核要求 `[base, base+size)` 的每个 4 KiB 页（整页）都落在某个此类描述符内（不要求相邻描述符已合并），并在堆初始化完成、中断仍关闭时立即从物理分配器划出常驻物理页拷入挂载，避免后续分配覆盖引导器页。initrd 读取失败时跳过它，内核读取失败则停机。

**C-ABI-2 自持运行时**

`exit_boot_services` 后不调用任何固件服务、不借用固件栈/页表、不读 `fw_cfg` 端口（0x510/0x511）。运行时资源全部由内核建立并持有。固件残留状态视为前提违约，不在运行时降级适配。

**C-ABI-3 启动模式显式传入且可强制选择**

`irq_mode`（auto/legacy/apic）、`ps2_mode`、`post_action`、`flags`、`video` 只经 `BootConfig` 传入（`post_action` 可由 QEMU fw_cfg `opt/snakeos/action` 在引导期选定：`poweroff`/`reboot`/`elf`/`init`/`initrd`；`flags` 占原偏移 116 的 `reserved` 槽位，布局不变，`BOOT_FLAG_RAW_SERIAL=1` 由 fw_cfg `opt/snakeos/serial=raw` 选定，启用 COM2 用户终端）。COM1 始终保留 `[user]` 标签并转义 ESC，供报告解析。`--serial-stdio` 从 COM2 的 `\0SnakeOS-TTY\x01` 标记后开始转发用户输出，跳过固件日志。键盘输入经 QEMU 监视器注入。显式要求 `apic` 而 APIC 不可用时停机，不静默退回 PIC。`ps2_mode` 关闭时内核不触碰 8042。强制后端不可用 → `halt_loop`/`fatal`。不静默降级。`POST_ACTION_USER_ELF`（3）/`POST_ACTION_USER_INIT`（4）为显式 FAT32 测试请求；`POST_ACTION_INITRD_SHELL`（5）为 initramfs PID 1 验收请求。

内核 ELF 的 `.snakeos.build` 节不进入加载段。12 字节依次为 `SNAKEOS\0`、版本 1、功能位（bit 0 为 selftest，bit 1 为 disk-write，bit 2 为 source-write，bit 3 为 persistent-root）和两字节保留零。回归脚本核对功能位，并逐字节比对暂存目录、ISO 和磁盘镜像中的内核。

### 5.2 模块边界

**C-LAYER-1 依赖方向**

依赖白名单见 [check_layers.py](../scripts/check_layers.py)。`block.rs` 是驱动与文件系统共享的块设备接口。`input/` 不依赖 `drivers/`，`ui/` 不依赖 `fs` 或 `block`。`diag.rs` 仅用于自测。回归检查依赖边界和环。

`sys` 驱动用户程序执行并分发系统调用，可依赖 `task`、`mm`、`fs` 和 `input`。`task::process` 管理线程绑定、等待和回收，`task::user` 负责恢复用户上下文并返回陷入原因。`task` 与 `fs` 均不可反向依赖 `sys`。用户页表经 `AddressSpace` 和 `UserRoot` 操作，只有 `arch` 内部能设置映射的用户位。

**C-LAYER-2 日志/报告底座独立于 `ui`**

宏只调用独立 `log` 底座的写入函数。serial / console 等 sink 由上层注册。宏展开不得引用 `ui::console` 或任何具体 UI 类型。写入不分配、不截断，格式化直接扇出到已注册 sink。无 sink 时丢弃并计数，不 panic。写入不分配。

**C-LAYER-3 中断分发只有注册机制**

`arch` 只负责中断控制器、向量分配与 EOI。timer/keyboard/mouse/设备向量一律经注册的 handler 或 hook 接入，`arch` 不引用 `input`、`task` 等上层模块。未注册向量只计数/置标志，不在 ISR 打印。注册冲突返回 `Error`。

**C-LAYER-4 组装点集中**

只有 `boot.rs`（`BootContext` 启动编排上下文）与 `drivers/mod.rs` 负责把具体驱动与后端接起来。`main.rs` 只保留入口、日志宏与 panic handler。驱动线程上下文 bring-up 与轮询经 `Driver` 描述符的 `start_phase`/`start_thread`/`poll` 回调注册，不在 `drivers/mod.rs` 手写驱动名单。子系统之间通过接口/注册表交互，不直接探测对方内部状态。组装失败经 `fatal` 停机并说明阶段。

### 5.3 内存与所有权

**C-MEM-1 物理页账目与实际一致**

物理内存统计只含已入账区域，丢弃或截断须写入启动报告。无可用区或初始化失败时返回错误并停机。

**C-MEM-2 堆与物理分配器不共享可变借用**

加锁顺序为 `HEAP → PHYS`。`with_phys` 只借用物理分配器，闭包内禁止分配堆内存。`try_lock` 拒绝重入，避免可变别名与死锁。

**C-MEM-3 页清零责任明确**

普通物理页内容未定义。调用方使用前须清零或证明无需清零。栈和 DMA 缓冲必须清零，堆新段和帧缓冲按用途使用 `allocate_zeroed` 或等价操作。

**C-MEM-4 地址空间保护与 MMIO 隔离**

内核页表保持 W^X。CPU 支持时启用 SMEP/SMAP。MMIO 只映射到独立窗口（`MMIO_WINDOW_SIZE`），不占用直接映射。`map_at` 只创建新映射，拒绝重叠、地址溢出及跨越非规范地址区间的请求。失败时撤销本次新增的叶映射，允许保留空的中间页表供复用。帧缓冲 WC 仅在 `Kind::Unsupported` 时回退 UC，其余映射错误停机。映射失败 `fatal`。WC→UC 回退必须记录并可通过 `[report] vmem.fb_mem` 观察。

**C-OWN-1 渲染目标唯一所有权**

`Gfx` 同一时刻只有一个所有者或受检借用。console 不保存裸指针。日志输出经 trait/句柄转发，不依赖单线程时序。别名在编译期被拒绝。不得以“时间上错开”作为安全论证。

**C-OWN-2 挂载生命周期不泄漏**

挂载不通过 `Box::leak` 逃逸生命周期。卷可卸载/重挂。设备句柄以 owned 或 `Arc` 持有。卸载后旧句柄的操作返回 `Error`，不悬垂。

### 5.4 中断、时钟与并发

**C-IRQ-1 中断/异常上下文不做慢操作**

中断与异常处理不绘制、不打印普通日志、不分配。只做清中断、置标志、计数与投递事件。异常路径必须输出时只走不经过 console 的最小裸串口或内存缓冲。违反视为契约破坏（可能二次故障或延迟失控）。

**C-IRQ-2 中断向量与 handler 所有权单一**

向量占用与 handler 注册一步完成（`alloc/free_vector_with_handler`）。向量位图与 handler 表由 `interrupts` 独占。驱动不得绕过注册表直接改 IDT。分配失败返回 `Error`（`Exhausted`/`Conflict`）。释放未占用向量返回错误。

**C-IRQ-3 I/O 完成由事件唤醒**

驱动等待完成走中断唤醒（`Completion::wait_timeout` 或等价机制）。轮询只作超时兜底或 legacy 无 MSI 路径。等待超时参数与实现粒度一致。超时返回 `Kind::Timeout`，不得无限等待。

**C-CONC-1 同步原语等待路径可预测**

`IrqLock<T>` 与 `Mutex<T>` 仅在 `T: Send` 时允许共享，锁守卫不得跨任务传递。等待/唤醒路径不在关中断临界区内做堆分配。等待队列 FIFO 或有明确公平策略。`unlock` 直接移交所有权，不先清空再唤醒。`wake(tid)` 不线性扫描全部线程。资源不足返回 `Error` 而非 panic。误用（重复释放、未持有释放）由 selftest 检出。

**C-CONC-2 `join` 阻塞等待**

`join` 挂在线程退出事件上阻塞等待，不在 ready 队列空转。被等线程已退出时立即回收。无效 tid 返回 `Error`。

### 5.5 设备、输入与存储

**C-DEV-1 设备匹配与资源分发**

驱动以 `MatchRule` + `probe` 回调注册。`device::init` 统一映射 MMIO BAR（UC/RW/NX）、记录 I/O 端口范围并匹配驱动。设备表初始化后只读。BAR 映射或匹配失败返回 `Error`。无匹配驱动不是错误。

**C-DEV-2 设备实例状态归属驱动实例**

每个设备实例的私有状态由对应驱动按实例持有，并能从设备句柄取回。多实例策略一致（要么都支持多实例，要么明确单实例并拒绝第二个）。实例状态缺失或类型不符返回 `Error`，不 panic。

**C-DEV-3 不破坏设备原有状态**

BAR 探测先保存 command、关闭 IO/MEM/BusMaster 解码再写全 1 探测、最后恢复。MSI/MSI-X 自测保存 entry、MSI-X ctrl 与 command，所有退出路径恢复并回读校验。MSI 需显式 `enable_bus_master`。恢复失败必须报告，不得静默。

**C-IN-1 输入核心独立且双后端统一事件模型**

`input/` 不依赖具体驱动。统一 `InputEvent`/`MouseEvent`/`AbsPointerEvent` 与 `Source::{Ps2, Usb}`。PS/2 与 USB HID 进入同一有界事件环，来源可区分。USB 指针首次报告后抑制 PS/2 鼠标，保留键盘。相对接口的按钮状态仅覆盖同一 USB 设备的绝对接口。仅合并按钮状态和来源相同的连续绝对位置更新。环满或解码失败策略必须明确（丢最旧/丢新并计数），不得 panic。

**C-FS-1 写盘策略与测试特性正交**

默认镜像只读挂载 FAT32。`disk-write` 独立于 `selftest`，可用 `make-iso.ps1 -EnableSaves` 开启。只读路径上的用户写操作返回 `EROFS`。

**C-FS-2 修改卷的持久化语义一致**

返回 `Ok` 的修改操作要么已落盘（flush 到设备），要么在接口文档中明确为 write-back 并给出唯一 flush 点。同一层 API 不得混用两种语义。flush 失败返回 `Error` 并向上传播。

**C-FS-3 挂载与分区唯一事实来源**

分区探测结果只产出一份并被挂载使用。挂载经 `MountTable`/VFS 抽象完成。系统调用按工作目录解析相对路径，VFS 只接收绝对路径，拒绝空路径、NUL 与超长路径。无 FAT32 卷时仍挂载 `/tmp`，Snake 使用内存存档。

**C-FS-4 块设备句柄稳定且锁不跨 I/O**

长期保存的块设备句柄在注册表增删后仍指向原设备（generation id 或 `Arc`）。全局注册表锁只覆盖查找/克隆，不覆盖实际读写。设备已移除时返回 `Error`（`Missing`），不静默读写到别的设备。

**C-FS-5 存储格式支持范围明确**

支持的格式与边界明确：GPT（头/表项 CRC 校验）与 MBR（主分区 + 扩展分区/EBR 链，类型 0x05/0x0F/0x85，最多 32 个逻辑分区）。FAT32（512 B 扇区、8.3 短名和 UTF-16 长名、单文件 ≤ 4 GiB−1）。Live 和持久化启动按发现顺序挂载至多四个 FAT32 数据卷，不支持热卸载。超出 EBR 链上限等形态在日志/文档中显式声明。分区表损坏/不支持返回 `Error` 并记录。单条脏分区项不应使整盘不可用。

### 5.6 测试、报告与文档

**C-TEST-1 `[report] key=value` 是回归契约**

`[report] key=value` 的键和语义保持稳定。断言使用结构化报告、退出状态和截图差，普通日志可变。用户态报告按 `user.*`、`proc.*`、`syscall.*`、`sh.*` 分组。断言失败或缺失 key 即回归 FAIL。

**C-TEST-2 自测仅开发构建编译、失败响亮**

`selftest!` 只在 `--features selftest` 下展开。生产内核仅在显式启动请求（`POST_ACTION_USER_ELF`/`POST_ACTION_USER_INIT`/`POST_ACTION_INITRD_SHELL`）或生产默认 `post_action=0`（自动运行 initramfs 常驻 PID 1）时执行用户程序。自测返回 `Err` 时由 `fatal` 停机，panic 时由 `panic_handler` 打印 `PANIC` 并停机。

**C-TEST-3 双轨进入同一回归且可强制选择**

双引导、两套中断与 PCI 后端、PS/2 和 USB、NVMe 和 AHCI 以及不同引导介质均纳入回归。`BootConfig` 可强制 IRQ 和 PS/2 模式。任一后端链路失败即回归 FAIL。

**C-TEST-4 关键不变量有可执行检验**

内存保护、分配器账目、线程与同步、PCI/设备、MSI/MSI-X、DMA、输入解码、xHCI 端点、FAT32 卷、数据盘挂载读写等关键不变量至少有一种可执行检验。失败响亮。selftest 返回 `Err` → `fatal`。

**C-TEST-5 纯逻辑可宿主秒级回归**

不依赖硬件的纯逻辑抽为宿主可测单元，`cargo test` 秒级回归。QEMU 回归只覆盖硬件集成。用户态 ABI 的 syscall 号表、errno 编解码、地址空间布局常量与结构大小/对齐同样以宿主单测锁定。宿主测试失败即回归 FAIL。

**C-DOC-1 契约文档不写死易变事实**

`DESIGN.md` 只写规范与符号级证据，不写行数、链路数、断言数等快照。状态变化同步更新 §6 与 `REVIEW.md`。契约变更随版本号或变更记录。文档与实现冲突时以契约条目为准并登记债务，不用现状改写承诺。

### 5.7 进程、用户态与系统调用

本节规定目标行为，覆盖程度见 §6。寄存器、地址范围、常量和逐调用错误以 [ABI 规范](abi/README.md) 为准。

- **C-MEM-5**　每进程独立低半区页表，高半区共享内核映射并禁止用户访问。`UserRoot` 释放页表，`AddressSpace` 释放私有数据页。切离当前 CR3 后才能销毁。启动自测在进入 Ring 3 前同步高半区根项，切回内核页表后再分配或回收。
- **C-PROC-1.1**　PID 为单调正数，不复用。进程持有地址空间、FD、工作目录、作业信息、信号动作和待处理信号。线程持有内核栈、寄存器、FPU 状态、信号屏蔽字和回调返回上下文。创建失败不发布进程。睡眠按 tick 计，可被信号打断。
- `Image` 只用于启动与替换。`sys` 将它拆为 `ProcessResources` 中的地址空间和独立的 `UserThread`。用户栈映射归地址空间，栈指针归线程。`task::process` 的 `Process` 保存进程元数据和主线程 `ThreadBinding`。调度器管理内核线程栈与调度状态。
- **C-PROC-1.2**　`fork` 复制 FD 表，`exec` 成功才关闭 CLOEXEC。退出释放资源并唤醒等待者，`wait` 写回成功才回收槽位。孤儿优先交给 PID 1，否则交给内部监督者（句柄 0）。PID 1 正常退出或故障后禁止新建进程，监督者回收所有后代，取一次 init 状态再关机。
- 进程表锁保护线程绑定、信号与回收预留。单核关中断后，允许在表锁内短暂访问等待队列和调度器，禁止反向获取。阻塞、用户内存写回和 FD 关闭前先释放表锁。启动失败时先解锁再释放未交付的映像与 FD。
- `kill` 标记终止请求，仅唤醒处于可中断等待的目标。单核上，检查请求、登记等待和阻塞在关中断下完成。线程自己退出内核调用并释放资源，返回用户态前检查终止请求。
- **C-PROC-2**　用户异常只终止当前进程，记录 `proc.fault` 和 `faulted(vector)`。内核异常走独立故障路径。
- **C-SYS-1.1–1.2**　编码来自 `snake-user-abi`。启动时安装 `SYSCALL/SYSRET` 入口。恢复内核栈、CR3 和浮点状态后开中断分发，允许阻塞。返回用户态前关中断并检查上下文。分发结果区分普通返回、退出和故障。已提交用户页物化失败触发 `faulted(14)`，普通资源不足保留 `ENOMEM`。
- **C-SYS-1.3–1.4**　嵌套指针、长度和溢出逐项校验。用户复制复用 VMA 权限、物化与 COW 规则。首个传输单位失败返回 `EFAULT`，已有进度返回短传输量。避免错误消费队列或推进偏移。非阻塞操作遵守 `O_NONBLOCK` 与 `poll`。
- **C-SYS-1.5**　`brk/mmap` 先提交区间，首次合法访问分配清零页。替换失败保留原 VMA。私有页写时复制，共享页即使在 fork 后首次访问也须共享。提交前资源不足返回 `ENOMEM`，提交后物化或 COW 耗尽终止进程并记录 `faulted(14)`。
- `AddressSpace` 按虚拟地址跟踪页。共享匿名区提前建立每页的引用，首次访问才分配物理帧。`fork` 先准备子页表，再撤销父进程私有可写页的写权限。用户写故障和内核写回共用 COW 路径，最后一个持有者可直接恢复可写。
- **C-SYS-1.6、C-SYS-2**　文件、设备和时间按[逐条契约](abi/syscalls.md)实现。成功值非负，失败返回负 errno，未知调用计入 `syscall.unknown` 并返回 `-ENOSYS`。
- **C-USER-1**　只接受带匹配 ABI note 的静态非 PIE ELF64 `ET_EXEC`。验证入口、段窗口、重叠、文件与内存配额和逐页 W^X。清零 BSS，按 [x86-64 约定](abi/arch/x86_64.md) 构建栈与 guard。
- **C-IO-1.1–1.3**　挂载布局由 `runtime::MountRequest` 与引导策略显式选择：普通/生产启动（`fat_root=false`）把经 `snake_logic::initramfs` 全量校验的只读 initramfs 挂在 `/`（`fs.root=initramfs`），首个 FAT32 卷（若存在）挂在 `/mnt`（`fat_mount_point()`），`/tmp` 为限额 ramfs，`/dev` 提供 console、input、null、fb0 和 kmsg；显式 FAT32 ELF 测试（`post_action` 3/4）保持 FAT32 `/`（`fs.root=fat32`），有效 initramfs 另挂 `/initrd`。标准 FD 指向控制台。内核 FAT32 API与自测经 `fat_mount_point()`/`fat_path()` 定位 FAT32 挂载点，默认用户态 FAT32 与 initramfs 只读（写操作返回 `EROFS`，`Kind::ReadOnly`），`/tmp` 可写，ramfs 掉电清空。`initrd.state` 区分 `ok`/`missing`/`corrupt`（含越界拒绝或 newc 解析失败），`fs.initramfs` 报告自检结果（`ok`/`absent`）。
- 生产版 `post_action=0` 启动 `/init`，PID 1 用 `wait(-1)` 回收子进程和孤儿。Shell 正常退出立即重启，连续创建失败或异常退出依次等待 250、500、1000、2000 ms，第 5 次失败以状态 125 退出。内核报告 `initrd.pid1=failed` 和 `boot.recovery=console` 并进入恢复界面。
- `post_action=5` 运行 `/init verify`，要求回收状态 42 的孤儿且 Shell 正常退出两次。成功后 ACPI 关机。自测版 `post_action=0` 进入内核诊断控制台。
- 生产版 PID 1 在 fork 前用 `IOCTL_TTY_BIND` 选择终端，分别监督两个 Shell。绑定随 FD 表复制并跨 exec 保留。验证模式仍使用单个 Shell。COM1 用 `[user]` 和 `[tty2]` 区分用户输出，COM2 只镜像第一个终端。
- 常驻 Shell 与 PID 1 通过约定的正常退出码请求关机（240）或重启（241）。PID 1 只转交受监督 Shell 的请求，孤儿和管道子进程的退出码不会触发电源操作。生产内核回收所有剩余进程后再执行 ACPI 操作。验证模式和单独启动的磁盘 Shell 不启用该协议。
- 每个终端独立维护 UTF-8、CSI、光标、彩色网格和 128 行环形历史。查看历史时新输出继续更新实时网格。输入泵将键盘字节和原始事件送入当前终端的队列，Alt+F1/F2 切换，Shift+PageUp/PageDown 翻页。显示或输入独占期间不切换，后台终端无法申请独占。
- `log` 原有 32 KiB 回放环保留串口与控制台的原始格式。另一个 32 KiB 文本环按整行淘汰，存储 `/dev/kmsg` 的等级、启动时间、模块路径和正文。未标注的调用默认 `info`。时钟由启动代码注入，读端仅在日志临界区内复制最多 512 字节到内核缓冲，再向用户空间复制。用户终端输出不写回该环。
- devfs 提供设备标识，`sys::fd` 按设备分发。每个终端分别维护控制台字节队列和原始事件队列，完成复制后才出队。空队列非阻塞读返回 `EAGAIN`，阻塞读释放锁后可中断地睡眠 10 ms，再轮询 PS/2 和 USB。
- 每个 Shell 用 `setsid` 绑定一个终端。`task::process` 保存会话、进程组与暂停状态。`forkpg` 在发布子进程时将其暂停，Shell 建完管道后用 `tcsetpgrp` 交出前台，再向整组发送 `SIGCONT`。普通 `fork` 继承进程组。
- `sys::devices` 将前台作业的 Ctrl+C / Ctrl+Z 转为整组终止或暂停。后台读终端或申请独占权会暂停，输出仍可用。信号只唤醒可中断等待，进程在安全点暂停，睡眠期限按原时钟计算。
- 每条管道有独立等待队列。`poll` 共用一个多路等待队列，唤醒后复查各描述符。先取事件序号再检查就绪，单核关中断复核序号并入队。数据、空间或端点状态改变时通知。控制台、原始输入和内核日志仍按最多 10 ms 的间隔检查。
- Shell 在控制台 fd 上请求 `POLLCHILD`，用 `try_wait` 确认暂停或回收退出状态。前台运行期间同时回收后台任务。控制组交出前台后读终端返回 `EIO`，避免无法恢复前台。普通作业不能用 `kill` 终止首领或其他组。首领退出会终止会话剩余进程，孤儿由 PID 1 或监督者回收。
- 控制台默认按字节读取，不回显。模式和暂存行归进程 FD 表，避免子进程退出或暂停时改变 Shell 的编辑模式。规范模式下 `read` 和 `poll` 共用 `snake_logic::console::line`，只有交付成功才消费已提交的字节。
- 可捕获 INT、TERM 和 TSTP。进程表记录处理函数、屏蔽字和待处理位。回到 Ring 3 前，内核检查入口及栈，保存上下文并进入 libc 回调。`sigreturn` 只从内核恢复寄存器和浮点状态。处理期间不嵌套，等待被打断时返回 `EINTR`。
- 控制台在用户输出流上增量解析 CSI，保留每格前景色。`libline` 管理编辑状态和历史，`sh` 根据 `tty_size` 重绘，按目录枚举补全。整行语法校验通过后才打开重定向文件，管道按末段退出码判断成功。单独的 `cd`、`exit` 在 Shell 中执行，管道内只影响子进程。
- Tab 只补全光标前的最后一个路径分量，优先按原大小写匹配前缀，回退到 ASCII 忽略大小写匹配。执行时保持路径原样。`cp` 截断目标前用 `statx` 比较挂载号和文件编号，拒绝复制到源文件的别名。
- `/dev/input` 可单独申请独占。FD 表按进程和打开文件记录持有者，其他读取者等待释放。独占期间保留修饰键状态更新，暂停向终端写入新按键。图形程序自行处理退出快捷键，最后一个持有副本关闭、成功 `exec` 或进程终止后自动释放。
- `/dev/fb0` 的显示权由进程 FD 表持有，绑定同一次打开的文件。启动时注入显示后端，`sys` 分块复制用户像素，完整复制后才刷新目标矩形。独占期间控制台继续维护文字网格，释放时重绘。用户态 `libgfx` 用借用切片或匿名映射作为后缓冲。
- Snake 用 `libgfx::FrameClock` 计算输入等待超时，运行时目标为 30 FPS，暂停时阻塞等待输入。最高分交替写入 `SNAKE.A` 和 `SNAKE.B`，写后同步并读回校验，加载时取有效记录的最大值。
- `snake-font` 提供 UTF-8 解码、列宽和点阵扫描。Spleen 8×16 ASCII 字形内置。中文点阵来自只读 initramfs 的 `/share/fonts/SnakeCJK.bin`，内核借用已验证归档中的静态切片，`libgfx` 按需读字。缺字或文件不可用时回退到 `?`。
- U+3000–9FFF、U+FF01–FF60、U+FFE0–FFE6 占两列，其余可打印标量一列。网格用首格和续格表示宽字符，覆盖任一格时先清除整字。Shell 以 UTF-8 字节偏移存储光标，按标量编辑、按列绘制。组合序列、字形塑造与双向排版留待后续。
- `O_CLOEXEC` 属于 FD 表项。共享的 OpenFile 持有 VFS 句柄、偏移和状态位。每个槽的互斥锁串行化读写与定位，偏移只推进实际交付的字节数。最后一个引用在释放元数据锁后关文件，此时必须允许阻塞。 initramfs 为每次打开分配独立编号，关闭后即使重新打开同一文件，旧句柄仍无效。
- `/proc` 和 `/sys` 通过现有 VFS 文件接口提供只读文本。按路径查询时长度为 0，打开后 `fstat` 返回快照的实际长度。`dup2`、`fork` 共享原快照和偏移。进程被回收后其目录消失，已打开的文件仍可读取。
- `/proc/processes` 与 `/proc/<pid>/status` 只列用户进程。`live` 包括运行、就绪和普通阻塞，`waiting` 指可中断等待，`killed` 指已请求终止，`zombie` 指已退出待回收。进程名取可执行路径的最后一段，保留最多 48 个 UTF-8 字节，`fork` 继承，成功 `exec` 后更新。回收前的僵尸进程不再保留线程号和程序名。
- 进程表只在复制元数据时关中断。启动层提供 CPU 和 PCI 快照、物理内存和内核堆统计回调，避免文件系统反向依赖驱动。挂载表在启动时固定，块设备和内存统计在打开时采集。内核堆已计入分配器的已用页，不可重复相加。
- 持久化启动由 `persistent-root` 单独启用。仅在 Live 归档有效时选择整盘标识为 `SNAKERO1` 的唯一根卷。验证索引和日志后必须存在 `/etc`、`/home` 两个目录。缺失、重复或校验失败时记录 `fs.root_fallback` 并回退 Live。默认镜像忽略根卷。
- 持久化模式下 `fs.root=persistent`。原始只读归档挂载在 `/live`，其顶层条目在 `/` 优先于磁盘同名项，枚举去重，访问与写权限使用同一挂载编号。`/init` 和 `/BIN/SH.ELF` 始终来自启动归档。独立挂载点按最长前缀匹配。Shell 启动时读取 `/etc/locale`，缺失或无效时使用 `en_US`。`locale` 命令仅修改当前会话。
- FAT32 数据卷依次挂在 `/mnt`、`/mnt2`、`/mnt3`、`/mnt4`。新增卷只读，原有存档策略仅适用于首卷。显式磁盘 ELF 模式仍只挂载首个 FAT32 根卷。
- 源码树要求区分大小写，能保留硬链接和 Unix 模式。FAT32 继续承担交换数据的用途。ext2 适合与宿主共享，但可靠写入还需处理块分配、目录更新和异常中断恢复。现阶段采用独立的 `SNAKESRC` 整盘镜像，按需读原文件，不修改原始数据区。仅 `source-write` 构建允许写入 `/src`。
- `/tmp` 和 `/src` 共享名称与节点实现。`link` 和 `rename` 仅操作同一挂载内的普通文件，持挂载锁完成检查和提交。锁按打开文件描述记录，`dup2`、`fork` 共享，最后一次关闭释放。`mmap_file` 复制文件区间到私有页，快照不回写，不改变 FD 偏移。
- 源码卷按 512 B 扇区寻址。卷头与有序索引带 CRC32，索引最多 32 MiB、30 万个名字。每次变更占一条 4 KiB 日志，先刷新后七扇区再提交首扇区，挂载时校验序号和 CRC 后重放。未提交的尾记录忽略，已提交记录损坏则拒绝挂载。写入失败后禁止继续追加，重新挂载前应保留原镜像。
- 原始数据按需读，首次改写时复制整个文件。可修改单文件上限 16 MiB，修改后的驻留内容合计最多 64 MiB，另受堆容量限制。日志不循环，满后返回 `ENOSPC`。宿主导出保留导入时的权限位和未修改的符号链接，内核把链接目标作为文本读取。普通写入按块记录，大文件整体替换应先写临时文件再 `rename`。
- 用户态写权限按规范化后的挂载点判断。FAT32 默认只读，启用 `disk-write` 时仅独立数据卷的 `/mnt/SAVES` 子树允许用户写入，`/tmp` 可写。`SEEK_END` 查询当前文件大小，追加在同一挂载锁内定位并写入。`unlink` 立即移除名字，旧句柄关闭前仍占用条目和字节配额。
- 绝对路径最多 1024 个 UTF-8 字节，每个分量最多 255 字节。initramfs、ramfs 和 devfs 区分大小写。FAT32 的 8.3 别名忽略 ASCII 大小写，长名按 Unicode 单字符大写比较，不展开多字符映射，也不做规范化。
- FAT32 创建时先写长名记录，最后写短名目录项。枚举时校验顺序、校验和及 UTF-16，长名损坏或超出分量上限时显示短名。文件编号来自短名目录项位置，删除后可能复用。
- `SYS_READDIR` 每次在挂载锁内读取目录并合并直接挂载点，释放锁后逐条复制 `Dirent`。按序号分批读取，目录变化时不保证跨批次快照一致。当前目录保存规范化字符串，暂不跟随目录改名或符号链接。
- **C-IPC-1**　管道用有界缓冲，最后一个写端关闭后读尽返回 EOF，无读端写入返回 `EPIPE`。阻塞等待与 `poll` 必须观察端点关闭。 管道容量 4096 字节，按打开文件描述跟踪两端。等待时释放队列锁，每个 tick 复查就绪状态。

## 6. 契约状态汇总

已强制表示已有自动检查，部分强制表示覆盖不全，未强制表示尚无完整执行验证。表中标注阶段的检查为计划项。

| 编号 | 契约 | 证据或计划 | 状态 |
| --- | --- | --- | --- |
| C-ABI-1 | 引导交接布局与版本固定 | `boot-abi` 编译期断言 + 入口检查 + initrd `EFI_LOADER_DATA` 覆盖/4 GiB 边界校验 | 已强制 |
| C-ABI-2 | 自持运行时 | 评审约定 | 未强制 |
| C-ABI-3 | 启动模式显式传入且可强制选择 | `ModeHint` 分支 + `check.ps1` 链路 | 部分强制 |
| C-LAYER-1 | 依赖方向 | `check_layers.py` 依赖图、汇编和负向用例 | 已强制 |
| C-LAYER-2 | 日志/报告底座独立于 `ui` | `log` 底座 + layering guard | 已强制 |
| C-LAYER-3 | 中断分发只有注册机制 | 注册 hook + layering guard（含 `CURRENT_FX_PTR` 归 `arch` 私有） | 已强制 |
| C-LAYER-4 | 组装点集中 | 评审约定 + 依赖表 + `Driver` 生命周期回调 | 部分强制 |
| C-MEM-1 | 物理页账目与实际一致 | `mem::selftest` + 丢弃区间/最大连续块报告 + `heap::grow`/`Gfx` 降级 | 已强制 |
| C-MEM-2 | 堆与物理分配器不共享可变借用 | `HEAP → PHYS`、`try_lock`，在 `with_phys` 内禁止堆分配 | 已强制 |
| C-MEM-3 | 页清零责任明确 | 接口注释 + `allocate_zeroed`（堆/后缓冲）+ `alloc_stack` 清零 | 已强制 |
| C-MEM-4 | 地址空间保护与 MMIO 隔离 | `paging`/`vmem` selftest（含冲突回滚、地址范围） | 已强制 |
| C-MEM-5 | 用户/内核地址空间隔离 | `vmem.user_roots`、`vmem.vma`、`user.ring3`、`snake-user-abi::layout` | 部分强制 |
| C-OWN-1 | 渲染目标唯一所有权 | `ui::gfx::install(gfx, init)`/`with_gfx` + `console::attach(g)` + `GfxProxy` | 已强制 |
| C-OWN-2 | 挂载生命周期不泄漏 | 共享 `MountTable` + `BlockCache<D>` 按值持有 | 已强制 |
| C-IRQ-1 | 中断/异常上下文不做慢操作 | ISR 计数 + `interrupts::selftest` + COM1 `crash_*` | 已强制 |
| C-IRQ-2 | 中断向量与 handler 所有权单一 | `interrupts`/`edu` selftest | 已强制 |
| C-IRQ-3 | I/O 完成由事件唤醒 | `notify_io` 唤醒（xhci/ahci/nvme ISR）+ `ahci.irq`/`nvme.irq` | 已强制 |
| C-CONC-1 | 同步原语等待路径可预测 | `IrqLock`、`SpinLock`、`WaitQueue`、`sync::selftest` | 已强制 |
| C-CONC-2 | `join` 阻塞等待 | `joiner: *mut Thread` + `block_current`/`wake_ref` + `thread` selftest | 已强制 |
| C-DEV-1 | 设备匹配与资源分发 | `Driver` 回调和 `device/pci` 自测 | 已强制 |
| C-DEV-2 | 设备实例状态归属驱动实例 | `Device` driver data + 驱动 bring-up selftest | 已强制 |
| C-DEV-3 | 不破坏设备原有状态 | `pci`/`edu` selftest | 已强制 |
| C-IN-1 | 输入核心独立且双后端统一 | `input::selftest`（含按钮隔离、事件合并、完整 usage 表/修饰键/LED）+ `check.ps1` | 部分强制 |
| C-FS-1 | 写盘策略与测试特性正交 | 独立 `disk-write`、`source-write`、`persistent-root` 开关和镜像测试 | 部分强制 |
| C-FS-2 | 修改卷持久化语义一致 | `runtime` 写操作统一 flush + 模块 Durability 文档 | 已强制 |
| C-FS-3 | 挂载与分区唯一事实来源 | `vfs`/`partition`/`runtime` selftest（共享 `MountTable`，`DeviceId` 缓存键） | 已强制 |
| C-FS-4 | 块设备句柄稳定且锁不跨 I/O | `DeviceId{slot,generation}` + 每设备锁 | 已强制 |
| C-FS-5 | 存储格式支持范围明确 | `partition`/`fat32` selftest + 数据盘链路 | 已强制 |
| C-TEST-1 | `[report]` 是回归契约 | `check.ps1` + `report.json`（`kernel.ready`/`boot.source`） | 已强制 |
| C-TEST-2 | 自测仅开发构建、失败响亮 | `cfg(selftest)` + `selftest!` | 已强制 |
| C-TEST-3 | 双轨进入同一回归且可强制选择 | `check.ps1` 链路 + `BootConfig` | 已强制 |
| C-TEST-4 | 关键不变量有可执行检验 | 编译期断言 + selftest + `snake-logic` 宿主单测 + report | 部分强制 |
| C-TEST-5 | 纯逻辑可宿主秒级回归 | `cargo test -p snake-logic -p snake-user-abi` | 已强制 |
| C-DOC-1 | 契约文档不写死易变事实 | 评审约定 | 未强制 |
| C-PROC-1.1 | 进程模型与调度 | `snake_logic::process` 单测、`proc.table`、`user.preempt`、`proc.rollback` | 部分强制 |
| C-PROC-1.2 | 生命周期调用（fork/exec/exit/wait/kill） | `proc.table`、`user.fork`、`proc.fork_rollback`、`user.exec`、`user.wait`、`user.kill_wait`、`proc.init_drained`、`user.init.status` | 已强制 |
| C-PROC-2 | 进程崩溃隔离 | `user.ring3` 覆盖 #PF、#UD、#GP。`proc.fault` 记录 PID 和异常向量，`user.wait` 验证父进程收到 #UD 状态 | 部分强制 |
| C-SYS-1.1 | ABI 单一来源与编码冻结 | 内核依赖、宿主冻结测试、`check_abi_docs.py`、`check_fixtures.py` 与 `check_layers.py` 的同名定义检查 | 已强制 |
| C-SYS-1.2 | 调用约定与入口 | `user.syscall`、`user.stdout`、`user.wait` 和磁盘 ELF 共用常驻入口 | 部分强制 |
| C-SYS-1.3 | 用户指针与嵌套数据校验 | `vmem.user_copy`、`proc.table`、`user.exec`（`SYS_EXEC` 先复制指针数组，再按页读取 NUL 字符串）。`user.fork` 覆盖 COW 写回 | 部分强制 |
| C-SYS-1.4 | 路径、短传输与非阻塞等待 | `input_read_capacity`、`user.devices`、`DISK.ELF` 与 `TTY.ELF` | 部分强制 |
| C-SYS-1.5 | 内存调用与写时复制 | `vma` 宿主测试、`vmem.cow`、`user.fork`、`proc.fork_rollback` | 已强制 |
| C-SYS-1.6 | 文件、设备与时间调用语义 | `DISK.ELF`、`TTY.ELF`、`syscall.disk_coverage=65` 与 ABI 守卫 | 部分强制 |
| C-SYS-2 | 错误码与未知调用语义 | `errno` 单测，`syscall.unknown` 检查零号、超界号及未实现调用 | 部分强制 |
| C-USER-1 | 用户程序映像与加载 | `elf::user` 和 `stack` 单测、`validate_user_elf`、`user.rust`、`user.argv`、`user.disk`、`user.exec`、`user.exec_rollback` | 部分强制 |
| C-IO-1.1 | 设备节点与挂载布局 | `DISK.ELF`、`tty-usb`、`tty-ps2`、`fs.root`/`initrd.state`/`fs.initramfs` 与 `initrd-*` 链路断言 | 已强制 |
| C-IO-1.2 | FD 表与文件/设备调用 | `user.fd`、`user.devices`、`DISK.ELF` 和 `TTY.ELF` 验证文件偏移、设备读写与回收 | 部分强制 |
| C-IO-1.3 | ramfs 与只读策略 | `fs.ramfs`、`DISK.ELF` 验证无盘挂载、配额、延迟释放和 FAT32 写保护 | 已强制 |
| C-IPC-1 | 管道语义 | `DISK.ELF` 验证端点及就绪竞争，`shell` 链路验证管道、前台终止和 `proc.disk_reaped` | 部分强制 |

## 7. 范围与限制

- **启动**　BIOS stage2 处理前 4 GiB E820 和 32 bpp 线性 VBE。BIOS、UEFI 分别解析 ISO/ELF，变更格式时核对两套实现和 `BootConfig` 偏移。ACPI `_S5_` 仅做最小 AML 扫描。
- **存储**　最多四个 FAT32 数据卷、一个源码卷和一个持久化根卷。扇区 512 B，8.3 短名和 UTF-16 长名，单文件最多 4 GiB−1。EBR 最多扫描 32 个逻辑分区。FAT 时间戳缺 RTC 时回退固定值。initramfs 为未压缩 cpio `newc`（仅普通文件与目录，无符号链接/设备节点，32 MiB 上限），只读且不可增长；FAT32 只在有数据分区时挂载。
- **输入**　尚未发送 USB 键盘 LED 报告或解码 PS/2 Pause。控制台和输入设备均为多读者竞争消费，键盘布局目前仅输出 US ASCII 和控制序列。
- **进程身份**　进程表保存 root（0）或 guest（1000），主组同号。`fork` 复制、`exec` 保留、线程共享。`setuid` 只能降权，关闭继承的可写普通文件和特权设备。访客可按权限访问普通文件和使用控制台，禁止内核日志、原始输入和帧缓冲。IPC 显式传递的文件保留原访问权。默认控制台仍为 root，`guest` 在子进程应用重定向前降权；[登录版 Live](LOGIN.md) 使用独立的 `/init`，每个终端的子进程在 Ring 3 验证账户，清空输入并设置 UID 后执行 Shell。Shell 以 `setsid` 建立会话，退出后由 PID 1 重新启动登录。
- **文件权限**　`/tmp` 将属主、组和九位权限保存在内存节点上。硬链接、改名和未关闭的已删除文件共享元数据。检查与操作在同一挂载锁内完成。FAT32、启动归档、持久化根卷及源码卷使用固定 root 归属，不写入权限元数据。固定挂载上仅 `/init`、`/live/init` 和 `.elf` 文件可执行。详见 [ABI](abi/syscalls.md#文件访问规则)。
- **消息通道**　`channel` 返回两个双向 FD，`fork` 和 `dup2` 共享端点。每个方向独立排队，整条消息复制成功后才提交。最后一个引用关闭时唤醒对端，已发送的消息仍可读取。`libipc` 的 `send_packet` 和 `receive_packet` 使用同一 12 字节帧头，每次发送一条记录，负载上限 500 字节。管道接口保持兼容。
- **句柄与共享页**　通道只接受普通文件和共享内存，避免端点循环引用。排队时持有打开文件描述，接收时分配带 `CLOEXEC` 的 FD，失败保留记录，关闭时释放未领取的引用。`shm_create` 创建最多 64 KiB 的共享对象，映射复用按需分配和引用计数机制。`IPCSVC.ELF` 是测试盘上的单次请求服务，服务监督留到 12.6。
- **进程资源**　FD 和线程软限制由进程自行调整，`fork` 复制，`exec` 保留。降低上限只影响新分配。`getrandom` 直接读取 RDRAND，每个 64 位字最多尝试 10 次，不支持时返回 `ENOSYS`。暂无系统熵池。QEMU 用 `--rdrand` 启用成功路径。
- **用户同步**　futex 以进程内的虚拟地址为键。每个进程只有一个内核执行线程，比较与登记之间不会运行同进程的用户代码。等待者保存在已有线程槽内，全部阻塞时内核线程睡眠。取消只中断当前等待。libc 互斥锁无竞争时只用原子操作，条件变量在释放锁前读取通知序号，返回前重新加锁。暂不支持跨进程同步和持锁线程异常退出后的锁恢复。
- **用户态**　单核，仅支持可信程序。每个进程由一个内核线程承载最多 16 个用户线程（含已退出未回收者），在中断或系统调用返回时切换。共享地址空间和 FD，各自保存寄存器、栈、FS 基址与信号屏蔽字。多线程下管道和终端阻塞 I/O、`wait`、`poll` 按约 1 ms 间隔重试，其他阻塞内核操作仍可能暂停整个进程。`wait` 找到僵尸后按父进程预留一次回收，释放表锁并开中断写回状态。成功才回收，失败解除预留并保留僵尸。并发 `try_wait` 遇到预留返回 0。工作线程退出后由 `join` 回收，回收前 `fork` 和 `exec` 系列返回 `EBUSY`。`exit` 或未处理故障终止整个进程。`read_bounded` 从查询大小到关闭文件均持有挂载锁。`exec` 释放锁后构建新映像，成功才替换上下文并关闭 CLOEXEC 描述符。仅支持静态 ELF，`exec` 使用空环境，`execve` 可传递环境变量。
- **构建**　Clippy 覆盖内核、逻辑库、用户 ABI、BIOS 和用户程序，尚未覆盖 UEFI loader。`mkuser.py --build` 校验用户 ELF。仅自测内核嵌入[进程测试程序](../src/kernel/src/sys/fixtures.rs)。

变更记录见[里程碑](HISTORY.md)。完整旧版可用 `git show 915e560:docs/DESIGN.md` 查阅。
