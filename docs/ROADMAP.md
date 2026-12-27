# SnakeOS-rs 路线图

**定位**　以 Rust 开发通用操作系统，沿用 Unix 使用习惯，逐步兼容 POSIX 源代码，保持原生 ABI、SDK 和应用生态独立。优先实现可使用、可开发、可自举。Linux 二进制兼容在自举后评估。

**当前**　11.5 已完成。下一步是 11.6，拆分独立命令并实现原生 UTF-8 编辑器。

阶段 0–6 已建立双引导、中断与时钟、物理内存和页表、内核线程、设备模型、键鼠及存储基线。7.0–7.1 完成用户 ABI 与模块重构。早期编号对照见 [里程碑](HISTORY.md)。

每项以 [设计契约](DESIGN.md) 和 [ABI](abi/README.md) 为准。纯逻辑跑宿主单测，内核行为加入双后端 QEMU 回归，用户态行为须由 Ring 3 程序验收。同步更新清单和测试，按功能提交。

## 阶段 7：虚拟内存和第一个 Rust 用户程序

- [x] 7.2 地址边界与页表权限。`UserPages` 检查窗口、对齐、溢出，守卫检查 ABI 数字重复定义。
- [x] 7.3 独立页表基础（原 7a.1，`8983ae8`）。`vmem.user_roots` 验证两个 CR3 同址异页、只读保护、上级权限和页表回收。
- [x] 7.4 私有匿名 VMA 管理。按地址排序，检查越界与重叠，拆分、合并、解除映射及栈保护区。
- [x] 7.5 按需分页。管理私有匿名页归属、首次清零和失败回滚，接入用户缺页处理。
  - [x] 非活动页表的私有页解析与替换。`vmem.vma` 检查首次清零、权限、守卫页和回收。
  - [x] 在已切离的进程上模拟用户缺页，验证合法重试、内存耗尽时退出与页回收。
  - [x] Ring 3 自测验证栈缺页重试、写只读页和内存耗尽退出。
  - [x] 生产内核在恢复内核页表后处理用户缺页。PID 1 退出触发关机。
- [x] 7.6 私有页用户复制。`vmem.user_copy` 验证 VMA 与页表权限、跨页短传输、固定记录写回、地址溢出及物化失败。
- [x] 7.7 Ring 3。
  - [x] `user.ring3` 验证 `iretq` 的 CS/SS、TSS.RSP0、IST1、异常隔离及寄存器恢复。进入前同步高半区，恢复内核 CR3 后再处理缺页。
  - [x] 每个测试线程使用自己的内核栈。用户 IRQ 恢复内核 CR3 后分发，验证抢占返回及 `SYSRET` 的 CS/SS。
  - [x] 启动阶段复制引导参数，解析 ACPI。用户页表只共享内核高半区，分发 IRQ 和访问固件数据前恢复内核 CR3。
- [x] 7.8 最小系统调用自测。配置 STAR/LSTAR/FMASK/EFER，校验返回地址与标志，验证 yield、exit、getpid 和限长 ASCII 标准输出。未知或未实现的号返回 `-ENOSYS`。
- [x] 7.9 双后端验收。`user.rust` 验证故障 ELF 因 #UD 退出后，正常 Rust ELF 校验初始栈、让出 CPU、写入标准输出并以 0 退出。

## 阶段 8：进程与 ELF 执行

- [x] 8.1 进程表与 PID。分离进程槽和不可复用的正 PID，验证容量、父子关系、失败回滚。
- [x] 8.2 用户线程和调度。
  - [x] `user.preempt` 验证两个独立地址空间、内核栈、TSS.RSP0、通用寄存器、XMM 和定时器抢占。
  - [x] 进程表绑定 TID，首次调度将映像交给所属线程。正常退出与用户故障共用回收路径。
- [x] 8.3 exit/wait。恢复内核页表后释放地址空间，切换线程后回收内核栈，交付状态后回收僵尸。
  - [x] `ProcessTable::try_wait` 支持指定或任一子进程，写回失败保留僵尸，孤儿重挂 PID 1。`proc.table` 验证父进程跨页接收退出状态及失败重试。
  - [x] `user.wait` 验证 Ring 3 阻塞唤醒、错误地址重试和正常、异常状态。最小 PID 1 退出后通过 ACPI 关机。
  - [x] 8.3a–c 分离进程管理、用户上下文和 `sys` 分发。守卫检查反向依赖，系统调用在可阻塞的线程上下文执行。
  - [x] 8.3d–e 区分 errno、退出和用户故障。`proc.rollback` 验证线程分配失败回滚、状态写回缺页失败和孤儿回收。
  - [x] 8.3f–g 启动时安装常驻入口，移除内核五秒限时。PID 1 使用独立内核栈，退出由启动线程收取状态。
  - [x] `proc.init_reaped` 验证 PID 1 终止后不再绑定已回收线程，启动监督者只能收取一次状态。
- [x] 8.4 ELF64。共用静态 ET_EXEC 校验，支持多个 Note、非零页内偏移和同页权限合并。拒绝字节重叠、W+X 和超额映像，装载时清零 BSS。
- [x] 8.5 初始化用户栈。64 KiB 栈、4 KiB guard、入口 16 字节对齐。`user.rust` 和 `user.argv` 验证空参数与满 4096 字节参数、空 envp 和 auxv。
- [x] 8.6 每进程 FD 表和共享 OpenFile。接通 `close`、`dup2`、`fcntl`、`lseek` 和基于 FD 的 `write`。`user.fd` 验证独立标志、共享偏移与状态、满表和退出回收。
- [x] 8.7 exec。先准备完整新映像再替换，成功后处理 CLOEXEC。失败保留旧进程。
  - [x] 8.7a–c 按页读取 NUL 字符串，启动与 `exec` 共用带大小上限的 FAT32 读取。`Outcome::Replaced` 直接恢复新上下文。
  - [x] 8.7d–e `user.exec_rollback` 验证新栈分配失败时旧映像和 FD 不变。NVMe 与 SATA 用 `DISK → EXEC → DISK` 验证入口、数据段、BSS、PID、参数和 CLOEXEC。错误语义见 [ABI](abi/syscalls.md#14-sys_exec--exec)。
- [x] 8.8 `brk`、匿名 `mmap`、`munmap` 和 `fork`。非固定映射选首个空洞，固定映射可跨区替换。独立页表、私有页 COW 和共享匿名页均通过验证。
  - [x] `vmem.cow`、`proc.fork_rollback` 验证跨代共享、分配失败和回收。`user.fork` 通过只读测试 FD 验证 `read` 写入未触碰页、COW 页及只读页拒写。磁盘程序验证 `fork → exec → wait`。
- [x] 8.9 `kill`、孤儿与 PID 1。`user.kill_wait` 验证中断 `wait` 和 `sleep_ms`，`user.wait` 验证自杀、抢占终止和僵尸状态。PID 1 回收孤儿，退出后由监督线程终止并回收剩余进程，再关机。
- [x] 8.10 `STRESS.ELF` 填满并回收进程槽，再跑 64 轮 `fork → exec → exit/异常 → wait`。两种磁盘链路逐轮比对物理页、进程槽、TCB、内核栈和 FD，退出后核对监督线程基线。

## 阶段 9：用户态 I/O 与 Shell

- [x] 9.1 VFS 接入 OpenFile。支持 FAT32 只读 `open/read/lseek/close`，验证共享偏移、短读、EOF、CLOEXEC 和退出回收。
- [x] 9.2 `/tmp` 挂载限额 ramfs。支持创建、截断、追加、空洞补零、`mkdir` 和 `unlink`，最后关闭时回收已删除文件。
- [x] 9.3 devfs 提供 `/dev/console`、`/dev/input`、`/dev/null`。标准 FD 接入控制台，`TTY.ELF` 验证 PS/2 和 USB 输入。
- [x] 9.4–9.5 文件、设备、时钟、`dup2` 和 `fcntl`。验证共享偏移、溢出回滚及描述符标志。
- [x] 9.6–9.7 匿名管道和 `poll`。覆盖短传输、跨页故障、非阻塞、就绪竞争、EOF、EPIPE 和中断等待。
- [x] 9.8–9.10 libc 覆盖 ABI v1 初始 27 项调用。`DISK.ELF` 检查调用覆盖和错误路径，`SH.ELF` 验证磁盘程序、管道、Ctrl+C 与回收。
- [x] 9.11 initramfs 格式与打包工具。`snake-logic::initramfs` 严格解析未压缩 cpio `newc`（无压缩、`TRAILER!!!` 收尾、拒绝越界/重复/非法路径与 `..`），`tools/mkinitramfs.py` 确定性打包并配跨语言 fixture 守卫。
- [x] 9.12 BIOS、UEFI 加载 initrd。Boot ABI v5（`BootConfig` 136 B，追加 `initrd_base`/`initrd_size`）；UEFI 从 ESP 或 ISO 读取到 4 GiB 以下 `EFI_LOADER_DATA` 页，BIOS stage2 加载到固定 128 MiB 并按 E820 RAM 校验后切分为 LoaderData 内存描述符；打包进 `initrd.img` / ISO `INITRD.IMG;1`。
- [x] 9.13 VFS 挂载只读内存根文件系统。`InitRamFs` 后端全量校验后零拷贝挂载：普通/生产启动挂 `/`、FAT32 挂 `/mnt`、`/tmp` ramfs 与 `/dev` devfs；显式 FAT32 ELF 测试保持 FAT32 `/` 并把 initramfs 挂 `/initrd`；无有效 initrd 时回退 FAT32 或空 ramfs 根。
- [x] 9.14 正式的常驻 PID 1。`INITD.ELF` 打包为 initramfs `/init`，断言 PID 1，拉起并监督 `/BIN/SH.ELF`，回收孤儿与任意子进程，Shell 退出后重新拉起；`verify` 模式验证孤儿状态码与两轮 Shell 生命周期后退出 0。
- [x] 9.15 生产版默认启动 Shell。无 `selftest` 生产构建 `post_action=0` 默认挂载 initramfs 根并运行常驻 `/init`（Shell）；`post_action=5`（fw_cfg `initrd`）运行 `init verify` 验收后 ACPI 关机。`selftest` 的 `post_action=0` 仍进入内核诊断控制台。
- [x] 9.16 initrd 缺失、损坏或 `/init` 无法运行时进入诊断控制台，报告 `boot.recovery=console`。
- [x] 9.17–9.19 UEFI 绑定启动介质和根卷，分配前校验文件大小。BIOS 允许 initrd 读取失败，PID 1 对 Shell 异常退出限次退避。
- [x] 9.20–9.21 initramfs 关闭后拒绝旧句柄。区分交互启动和键盘验收，补充双介质、读取失败、缺少 Shell 和 Shell 崩溃回归。

## 阶段 10：用户态图形与 Snake

- [x] 10.1 `/dev/fb0` 提供屏幕查询、独占显示和矩形提交。验证越界、跨页错误、描述符副本、子进程隔离及异常退出恢复。
- [x] 10.2 `libgfx` 支持软件双缓冲、点、线、填充矩形和裁剪。运行 `gfxtest` 查看示例，BIOS 和 UEFI 回归检查实际像素和控制台恢复。
- [x] 10.3 `libgfx` 支持 8×16 位图字符、字符串、整数缩放和换行。`gfxtest` 展示标题和按键提示，回归检查字形及背景像素。
- [x] 10.4 `libgfx` 接入独占原始键鼠事件，支持相对和绝对指针。BIOS 用 PS/2、UEFI 用 USB 验证移动、点击及退出后的终端输入。
- [x] 10.5 `FrameClock` 用单调时钟和 `poll` 控制软件帧率、跳过过期帧，暂停时等待输入。
- [x] 10.6 最高分双文件轮换，默认保存在 `/tmp`。启用 `-EnableSaves` 且数据卷可用时写入 `/mnt/SAVES`。
- [x] 10.7 `snake` 作为 Ring 3 ELF 从 Shell 启动。移除内核游戏适配层，PS/2 和 USB 回归覆盖移动、得分、暂停、重开、退出及读档。
- [x] 10.8.1 控制台增量解析 CSI，支持前景色、清屏、光标移动与显隐。
- [x] 10.8.2 用户态 `libline` 提供跨行编辑、16 条会话历史、反向搜索与常用 Ctrl 快捷键。
- [x] 10.8.3 Shell 整行预解析，支持引号、转义、顺序重定向、管道和 `;`、`&&`、`||`。
- [x] 10.8.4 彩色路径提示符、终端列表配色、命令和路径 Tab 补全。
- [x] 10.8.5 新增 `clear history which cp wc head stat uptime true false`。工具暂随 Shell 构建，更多文件工具、进程查询和作业控制随阶段 11、12 推进。

### 10.9–10.11　多语言与终端

- [x] 10.9.1 UTF-8 流式解码、异常恢复与中英文列宽。
- [x] 10.9.2 initramfs 中文点阵、ASCII 回退、控制台与 `libgfx` 共用字形。
- [x] 10.9.3 双列字符覆盖、换行、删除、Shell 编辑与中英文混排回归。 用 `clear;cat /UTF8.TXT` 和 `gfxtest` 验收。
- [x] 10.9.4 Shell 按 ASCII 大小写补全并恢复目录中的拼写，双 Tab 列出候选。修正 `cp` 对仅大小写不同路径的判断。
- [x] 10.10 用户态 `liblocale`、消息标识和英文回退。Shell 使用 `locale zh_CN` / `locale en_US` 切换会话语言，内核诊断与机器报告保持稳定。环境继承见 12.1。
- [x] 10.11 双终端、独立输入队列、128 行滚屏历史。Alt+F1/F2 切换，Shift+PageUp/PageDown 翻页。前台作业控制随 12.2 完成。

## 阶段 11–12　开发环境

| 阶段 | 交付和验收 |
| --- | --- |
| 11.1 | 已完成。`statx` 提供挂载内文件身份、权限位和 UID/GID 预留。路径和分量上限为 1024 和 255 字节。 |
| 11.2 | 已完成。UTF-8 路径与 FAT32 长文件名互转，覆盖中文补全、重挂读写、短名冲突和别名识别。 |
| 11.3a | 已完成。`/tmp` 和 `/src` 支持普通文件硬链接、原子重命名和非阻塞建议锁。新增私有文件映射。 |
| 11.3b | 已完成。评估 ext2 后实现独立源码卷、持久化日志与 tar 导出，通过 `rust-src` 导入、重启和回读测试。 |
| 11.3c | 已完成。用 Rust 1.85.0 完整发布源码包验收 267,602 个条目，验证挂载、修改、重启和导出。符号链接保留目标，内核暂不跟随。 |
| 11.4 | 已完成。可选持久化根卷、`/etc/locale`、`/home`、多个 FAT32 数据卷。启动程序取自 Live，根卷异常回退只读系统。 |
| 11.5 | 已完成。只读 `/proc`、`/sys`，提供 `ps`、`free`、`mount`、`lsblk`、`lspci` 和 `lscpu`。 |
| 11.6 | 独立 Coreutils、原生 UTF-8 编辑器，在系统内保存和修改源码。 |
| 12.1 | 进程工作目录与环境继承，支持 PATH、LANG、LC_*、TZ。 |
| 12.2 | 信号、进程组、会话、TTY 行规程与 Shell 作业控制。 |
| 12.3 | 线程、TLS、同步等待、随机源与资源限制，运行多线程文件处理程序。 |
| 12.4 | 用户账户、登录会话、凭据继承和文件权限检查。 |
| 12.5 | 用户态键盘布局、拼音输入法、时区、区域格式和个人偏好。 |
| 12.6 | PID 1 服务监督、日志、系统配置与关机清理。 |

## 阶段 13–19　Rust 原生开发、自举与长期扩展

| 阶段 | 交付和验收 |
| --- | --- |
| 13 Rust 目标与标准库 | 早期可先用 `no_std + alloc`，再移植 `x86_64-unknown-snakeos`、libc 和 std。通过文件、线程和子进程测试。 |
| 14 SMP 与大内存 | 审计单核锁假设，启动 AP，建立每核 GDT/TSS、IPI、TLB shootdown 与多核调度。在四核和超过 4 GiB 内存下压测。 |
| 15 原生编译 | 交叉构建可运行于 SnakeOS 的 rustc、链接器与后端。在系统内编译并执行 hello。 |
| 16 离线工程构建 | 移植 Cargo 和构建工具，支持 vendor、build.rs、过程宏，包括裸机与 UEFI 交叉目标。 |
| 17 系统自举 | 在系统 A 编译内核、用户程序与双引导镜像 B，从 B 启动并再次构建 C。 |
| 18 编译器自举 | 固定种子和依赖，在 SnakeOS 内完成 stage1、stage2 构建，运行编译器测试并记录差异。 |
| 19+ 应用生态 | 原生 SDK、软件包管理、应用权限、窗口合成器、GUI 工具包与多语言排版。 |

真机兼容贯穿各阶段。持续验证 Intel/AMD、ACPI、USB 热插拔与存储、NVMe/AHCI 和显示，独立推进网络与音频。持久化根卷成熟后增加硬盘安装、升级和回退。

[自举验收细则](BOOTSTRAP.md) 的 B1 对应 7–8，B2 对应 9–13，B3 对应 15–16，B4 对应 17，B5 对应 18。保留外部交叉构建和恢复镜像。
