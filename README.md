# SnakeOS-rs

一个从零写起的 x86-64 玩具操作系统：**Rust 编写的 UEFI loader + 手写 BIOS stage1/stage2 + 无依赖的裸机 Rust 内核 + 独立的 `snake-demo` 演示 crate**。同一份内核镜像与同一个 `BootConfig` 同时服务 UEFI 与 BIOS 两条引导路径，在 QEMU + OVMF/SeaBIOS 上一键构建、打包、启动并做自动化回归。

这是对原 [SnakeOS](https://github.com/WangYanbo51/SnakeOS)（EDK2 C 引导器 + C 内核）按评审意见重写的版本：修掉了 `ExitBootServices` 内存映射交接、ELF 加载契约、借用的固件栈、没有自己的 GDT/IDT、没有自己的页表与保护等问题，并把整个工程放进一个 Cargo workspace。

> 已完成 [路线图](docs/ROADMAP.md) 7.4 私有匿名 VMA 和 8.1 进程表。内核自测已验证非活动页表按需分配、进程退出与等待回收。Ring 3 和原生 Rust 编译器仍在规划中。详见 [Rust 原生开发与自举](docs/BOOTSTRAP.md)。
>
> 文档：
> - [docs/DESIGN.md](docs/DESIGN.md)：设计契约（v0.2.26，编号契约 C-*、全局前提 G1–G5、契约状态汇总与范围声明）
> - [docs/REVIEW.md](docs/REVIEW.md)：代码评审与债务清单（P0–P3，基线 `f4e41cf`）
> - [docs/ROADMAP.md](docs/ROADMAP.md)：路线图、能力对照与逐提交记录
> - [docs/abi/](docs/abi/README.md)：用户态 ABI 可审计文档（系统调用表、结构体布局、寄存器/地址空间约定与稳定性分级；由 `scripts/check_abi_docs.py` 与 `src/user-abi` 逐项核对）

```
SnakeOS-rs
├─ src/
│  ├─ boot-abi/  Loader 与内核共享的 Boot ABI（BootConfig / VideoConfig / 内存映射迭代器）
│  ├─ loader/    UEFI 引导器（uefi-rs），编译为 BOOTX64.EFI
│  ├─ bios/      传统 BIOS 引导器（workspace 成员 snake-bios / snake-bios-mbr）：mbr/src/lib.rs（hybrid MBR 512 字节引导扇区）+ src/lib.rs（VBE/E820/ISO-9660/ELF/长模式跳板）+ 链接脚本
│  ├─ kernel/    裸机内核（no_std + alloc），高半区 ET_EXEC：VMA 0xFFFF8000_04000000，物理 LMA 0x04000000
│  │  └─ src/    arch/（cpu/interrupts/paging/vmem/acpi/apic/hpet）
│  │             drivers/（pci/device/edu/nvme/ahci/xhci/ps2/rtc）
│  │             fs/（block_cache/partition/vfs/fat32/runtime）
│  │             input/（PS/2 + USB HID 统一输入核心）
│  │             mm/（mem/heap/dma） task/（thread/sync/time） ui/（gfx/console）
│  │             log.rs（日志/报告底座，仅依赖 core）、serial.rs、entry.rs、error.rs、diag.rs（启动/运行期诊断汇总）、main.rs
│  │             block.rs（中立块设备接口/注册表）、boot.rs（BootContext 启动编排）、host.rs（snake-demo 内核适配层）
│  ├─ demo/      与内核解耦的演示程序 crate（snake-demo，只依赖 Host/Canvas trait）
│  └─ logic/     纯逻辑宿主可测 crate（snake-logic：elf / fat / hid / input / iso9660 / partition / path / ps2，`cargo test -p snake-logic` 秒级回归）
├─ scripts/      run.ps1（构建 + 运行）、make-iso.ps1（生产构建 + 生成 ISO）、check.ps1（一键回归基线，拆分模块在 scripts/lib/：helpers/modes/runner/assertions/lint）、check_layers.py（模块依赖图守卫，含 `--selftest` 负向自测）、check_fixtures.py（FAT32 夹具常量与用户 ELF 夹具守卫，含 `--selftest` 负向自测）、check_abi_docs.py（`docs/abi/` 与 `src/user-abi` 防漂移守卫，含 `--selftest` 负向自测）、run-qemu.py（打包 + 启动 + 截图 + 断言）
├─ tools/        mkfat.py（纯 Python FAT12/FAT16/FAT32 镜像生成）、mkdisk.py（GPT/MBR 数据盘）、mkbios.py（组装 BIOS stage2 镜像）、mkiso.py（纯 Python ISO-9660 + El Torito + hybrid MBR/GPT）、ppm2png.py、gen_font.py、fetch_qemu.py、fonts/
├─ docs/         DESIGN.md、REVIEW.md、ROADMAP.md、HISTORY.md、ABI-REVIEW.md、abi/（用户态 ABI 文档）
├─ build/        构建产物（gitignore）：target/、esp.img、SnakeOS.iso、数据盘、报告、截图、日志
├─ .tools/       项目内工具环境（gitignore）：toolchain/（Rust 工具链）、qemu/、ovmf/
└─ README.md
```

## 快速开始

```powershell
# 一键回归基线：编译 loader/kernel（带 selftest 特性），跑 15 条 QEMU 链路 + 2 条 ACPI 动作
scripts\check.ps1

# 一键：编译 → 生成 UEFI 磁盘镜像 → QEMU+OVMF 启动 → 截图 + 键盘验证
scripts\run.ps1 -Keys

# 想看窗口并自己用方向键玩：启动后会一直运行，关掉窗口才退出
scripts\run.ps1 -Gui

# 从光驱启动双引导 ISO，用 UEFI（OVMF）验证
scripts\run.ps1 -Iso -Keys

# 从光驱启动同一个 ISO，用传统 BIOS（SeaBIOS）验证
scripts\run.ps1 -Bios -Keys

# 传统 BIOS 下打开窗口自己玩（关窗口才退出）
scripts\run.ps1 -Bios -Gui

# 只生成双引导 ISO（build\SnakeOS.iso），不启动 QEMU
scripts\make-iso.ps1
```

等价的手动命令：

```powershell
$env:RUSTUP_HOME = "$PWD\.tools\toolchain\rustup"
$env:CARGO_HOME  = "$PWD\.tools\toolchain\cargo"
.\.tools\toolchain\cargo\bin\cargo.exe build --release -p snake-loader --target x86_64-unknown-uefi
.\.tools\toolchain\cargo\bin\cargo.exe build --release -p snake-kernel --target x86_64-unknown-none
.\.tools\toolchain\cargo\bin\cargo.exe test -p snake-logic
python scripts\run-qemu.py --keys
```

产物：

| 文件 | 说明 |
| --- | --- |
| `build/target/x86_64-unknown-uefi/release/snake-loader.efi` | PE/COFF 引导器，镜像里放在 `\EFI\BOOT\BOOTX64.EFI` |
| `build/target/x86_64-unknown-none/release/snake-kernel` | ELF64 `ET_EXEC` 高半区内核，ISO/磁盘镜像里放在 `\KERNEL.ELF` |
| `build/esp.img` | MBR + 一个 0x0E 分区 + FAT16 卷（UEFI 磁盘启动用，由 `run-qemu.py` 调用 `mkfat.py` 生成） |
| `build/SnakeOS.iso` | 双引导 hybrid ISO-9660：El Torito（BIOS no-emulation stage2 + EFI FAT12 ESP）+ MBR 引导扇区 + GPT ESP，可直接 `dd` 到 U 盘/硬盘由 BIOS 或 UEFI 启动 |
| `build/nvme.img` / `build/sata.img` | 存储回归数据盘：NVMe 用 GPT（`SNAKEOS` 基本数据分区），SATA 用 MBR（0x0C FAT32 分区），由 `run-qemu.py` 调用 `mkdisk.py` 生成 |
| `build/serial.log` | COM1 串口日志（loader、BIOS stage2 与内核的全部输出，含 `[report] key=value`） |
| `build/report.json` | `run-qemu.py` 解析出的 `[report]` 键值表，`check.ps1` 断言的数据契约 |
| `build/screen-1.png` / `screen-2.png` | QEMU `screendump` 抓到的两帧画面（按键/鼠标前后像素差断言） |
| `build/baseline/` | `check.ps1` 的每条链路日志、截图与 `report.json` 副本，`summary.txt` 记录 commit 与结果 |

`scripts/run-qemu.py --keys` 会等内核在 `report.json` 报告 `kernel.ready=1`（并核对 `boot.source`）后，通过 QEMU monitor 注入方向键，检查串口日志里是否出现内核解码出的事件，并对比前后截图。全部通过才返回 0。

## 回归基线（`scripts\check.ps1`）

`scripts\check.ps1` 是每次改内核前后都要跑的一键基线（`-SkipBuild` 只跳过 cargo 构建，宿主单测与 lint 仍执行；默认 `-Timeout 0` 自动：每条链路到达 `kernel.ready` 立即结束，panic/FATAL、QEMU 提前退出或串口日志 30s 无进展时提前失败，只有安全上限 300s，`-Timeout N` 才强制硬上限；默认 `-Parallel 0` 自动取 min(8, CPU 数)，`-Parallel 1` 串行）：

- 构建前先跑 **layering guard**（`scripts/check_layers.py`）：扫描内核全部源码的 `crate::`/`$crate::` 路径（含 `super::` 逐级解析、`as` 别名归一、`pub(crate) use`、本地 `mod` 遮蔽排除）、`crate::{...}` 花括号导入与 `macro_rules!` 体，按 `docs/DESIGN.md` C-LAYER-1 依赖表白名单逐边校验（`drivers` 与 `fs` 只共享中立 `block` 接口、无 `drivers → fs` 特例，宏只允许展开到 `$crate::log`），并对 `global_asm!` 中的 `call`/`jmp`/`[rip + SYM]` 目标做符号归属检查（`#[no_mangle]` 项/汇编标签/本地 `extern "C"`，跨模块仅白名单 `entry → main::kmain`，`arch` 不得引用未拥有符号）；当前模块图为无环 DAG（76 文件/16 模块/56 边），越界、跨层汇编符号或成环立即 FAIL；随后跑 **fixtures guard**（`scripts/check_fixtures.py`）核对 `tools/mkfat.py` 与内核/测试共用的 FAT32 夹具常量，并核对用户映像窗口/链接脚本常量与 ELF ABI note 常量（`layout.rs`/`mkuser.py`/`user.ld` 的 `LONG` 值）、`MAX_USER_IMAGE`/`MAX_USER_VM_PAGES` 配额常量及占位 ELF 校验（17 项用户夹具）；随后跑 **ABI 文档守卫**（`scripts/check_abi_docs.py`）逐项核对 `docs/abi/` 的 syscall 编号/名称/逐项稳定性/错误码与编号连续、errno 集合、常量值与结构体大小/对齐/字段偏移（要求 `align_of!` 与覆盖全部字段的 `offset_of!` 断言齐全）与 `src/user-abi` 一致，并交叉核对 120 个 `KEY_*` 与`snake_logic::input::Key` 判别值；三个守卫随后各跑一步 `--selftest`（`check_layers.py` 注入 xhci 内联 `super::super::ui`、`use crate::fs as f` + `f::runtime`、`use super::super::fs as f` + `f::fat32`、`use crate::fs::runtime`、`arch` 汇编引用 `snake_context_switch`、`arch` 汇编引用未知外部符号及内核重复定义 syscall/errno 共 8 项；`check_abi_docs.py` 注入缺 `offset_of!`/缺 `align_of!`/号表空洞/小写常量未登记/非整数常量类型/按键判别值漂移/指针截断/遗漏溢出错误/缺失 `repr(C)` 9 项；`check_fixtures.py` 注入 `user.ld` desc 改动 1 项；全部断言非零退出与预期报错）；
- **宿主单测**（`cargo test -p snake-logic`、`cargo test -p snake-user-abi`）：`elf`/`fat`/`hid`/`iso9660`/`partition`/`path` 纯逻辑与 ABI 字面值/结构布局冻结测试，失败立即退出；
- **静态检查**（`scripts/lib/check-lint.ps1`）：clippy 经 `scripts/lib/clippy-wrapper.cmd`（`RUSTC_WORKSPACE_WRAPPER`，构建脚本转发宿主 `rustc`、其余交 `clippy-driver.exe`）覆盖 `kernel`/`demo`/`logic`/`user-abi`/`bios`/`bios-mbr`（`--features snake-kernel/selftest,snake-kernel/disk-write`，出现任何 warning 即失败），`rustfmt --edition 2021 --check` 覆盖 `kernel`/`user-abi`/`logic`/`boot-abi`/`demo`/`loader`/`bios`/`src/user`（111 文件）；`tools/mkuser.py --build` 构建 `src/user` 骨架并对每个产物执行 `validate_user_elf()` 校验（要求恰好一条 SnakeOS `PT_NOTE` ABI note，其他 note 忽略；`src/user` 不在 clippy 范围，见 `docs/DESIGN.md` §7）；
- 编译 `snake-loader`（`x86_64-unknown-uefi`）与 `snake-kernel`（`x86_64-unknown-none --features selftest,disk-write`：自测与写盘是两个正交特性）；
- 依次跑 **15 条 QEMU 链路**并逐项断言（断言数据只取 `report.json` 的 key/value、退出码、解码事件与截图差，不断言自由日志文案）：
  1. `uefi-disk`：UEFI 磁盘（OVMF + virtio-blk），legacy PIC/PIT
  2. `uefi-iso`：UEFI 光盘（OVMF + CD-ROM），APIC-only + x2APIC
  3. `bios-iso`：BIOS 光盘（SeaBIOS El Torito no-emulation），legacy PIC/PIT
  4. `bios-apic`：BIOS 光盘，无 IRQ 提示（auto → APIC/xAPIC）
  5. `uefi-highmem` / 6. `bios-highmem`：5 GiB RAM（验证 >4 GiB 物理页分配与堆）
  7. `usb-apic` / 8. `usb-legacy`：仅 USB 键鼠（`--no-ps2`，xhci.0 根端口挂 kbd + mouse）
  9. `usb-hub`：USB 鼠标挂在 `xhci.0` 端口 1 的 `usb-hub` 下游（`port=1.1`），键盘在根端口 2，仅 USB、APIC-only
  10. `storage-apic`：NVMe 命名空间 + GPT 数据盘（分区扫描 + VFS + FAT32 + runtime API + 持久化）
  11. `storage-sata`：AHCI SATA 盘 + MBR 数据盘
  12. `bios-hdd` / 13. `uefi-hdd`：同一份 hybrid ISO 当 512 字节扇区硬盘（AHCI `ide.0`，MBR / GPT ESP）
  14. `bios-usb` / 15. `uefi-usb`：同一份 hybrid ISO 当 USB 存储（xhci usb-storage，MBR / GPT ESP）
- 另加 2 条 ACPI 动作：`acpi-poweroff` 与 `acpi-reboot`（APIC-only 后端，验证 `post_action` 关机/复位路径）；
- 日志、截图与 `report.json` 保存在 `build\baseline\`（`summary.txt` 记录 commit 与结果）；任何一项失败脚本以非 0 退出。

`selftest` 构建只用于回归（一次性 QEMU 测试盘，可写）；生产构建（`scripts\make-iso.ps1`，不带 `selftest`/`disk-write`）只初始化、不跑自测，运行时文件系统严格只读（见下文“已知边界”与 `docs/REVIEW.md` P0-2）。

## 双引导 hybrid ISO（`build/SnakeOS.iso`）

`scripts\make-iso.ps1` 先编译 loader 与 kernel，再调 `tools\mkiso.py`（纯 Python，无外部工具）生成；内核在 ISO-9660 树中只存一份，两条引导路径都读同一份 `/KERNEL.ELF`：

```
build/SnakeOS.iso  (ISO-9660 + El Torito + hybrid MBR/GPT)
├─ /EFI/BOOT/BOOTX64.EFI   ← ISO 树中直接可见的 UEFI loader 副本
├─ /KERNEL.ELF             ← 内核唯一副本（BIOS stage2 与 UEFI loader 都读它）
├─ /EFIBOOT.IMG            ← 1.44 MiB FAT12 ESP 镜像（只含 loader）
├─ /BIOSBOOT.IMG           ← BIOS stage2 no-emulation 镜像（链接在 0x8000）
├─ El Torito boot catalog：
│    Validation Entry (platform 0x00 80x86 BIOS) + Initial Entry (no-emulation) → BIOSBOOT.IMG
│    Section Header (platform 0xEF EFI) + Section Entry (no-emulation) → EFIBOOT.IMG
├─ LBA 0：hybrid MBR 引导扇区（src/bios/mbr/src/lib.rs），分区表含 0xEE 保护项与指向 EFIBOOT.IMG 的 0xEF 项
└─ LBA 1 起：GPT 主头 + 128 项分区表（单个 ESP，类型 C12A7328-…，覆盖 EFIBOOT.IMG extent），备份表与头在尾部
```

- **UEFI**：固件从 FAT ESP（磁盘 `esp.img`、ISO 的 `EFIBOOT.IMG` 或 hybrid GPT ESP）加载 `\EFI\BOOT\BOOTX64.EFI`；loader 通过 `EFI_BLOCK_IO_PROTOCOL` 读 ISO-9660 卷上的 `/KERNEL.ELF`（支持 512/2048 字节扇区换算）。
- **BIOS**：SeaBIOS 按 El Torito Initial Entry 把 `BIOSBOOT.IMG`（stage2）加载到 `0x8000` 执行；或从硬盘/U 盘启动时，LBA 0 的 `mbr.rs` 用 INT 13h AH=42h 把同一份 stage2 从固定 512 字节 LBA 读入 `0x8000` 再跳转。stage2 在实模式解析 ISO-9660 PVD（LBA 16），用 INT 13h 扩展读经 64 KiB 弹跳缓冲区把 `/KERNEL.ELF` 的 `PT_LOAD` 段流式读入高内存并清零 BSS。
- `scripts\run.ps1 -Iso` 用 `-drive media=cdrom` 挂 ISO 并配 OVMF；`scripts\run.ps1 -Bios` 挂同一 ISO 但不带 pflash，走 QEMU 自带 SeaBIOS；`run-qemu.py --hdd-iso` / `--usb-iso` 把同一 ISO 当 512 字节扇区磁盘/USB 盘启动。

## 启动链路

1. **UEFI loader（`src/loader/`）**
   - 枚举 GOP 全部模式，只接受 32 位 RGB/BGR 线性帧缓冲，优先不超过 1280×1024 的最大模式；
   - 用 `FileSystem` 读 `\kernel.elf`，交给 `src/loader/src/elf.rs` 严格校验（`ET_EXEC`/`EM_X86_64`、无 `PT_DYNAMIC`/`PT_INTERP`、`p_vaddr == p_paddr + PHYS_MAP_BASE`、段不重叠且落在内核窗口内等）；
   - 在固定物理地址 `KERNEL_BASE = 0x0400_0000` 分配并清零内核页，按 `PT_LOAD` 拷贝；
   - 填写 `BootConfig`（视频、ACPI RSDP、内存映射、`irq_mode`/`ps2_mode`/`post_action` 等，来自 QEMU fw_cfg 或默认值），调用 `exit_boot_services`，`cli` 后以 `rdi = &BootConfig` 跳入内核入口；
   - 退出 Boot Services 后不再调用任何固件服务。
2. **BIOS 引导（`src/bios/mbr/src/lib.rs` + `src/bios/src/lib.rs`）**
   - `mbr/src/lib.rs`（512 字节，`0x7C00`）：保存 `DL`，打印进度，INT 13h AH=42h 读入 stage2 到 `0x8000` 后跳转；
   - stage2 实模式：初始化 COM1；开 A20；INT 15h E820 采集内存图；扫描 EBDA/`0xE0000`–`0xFFFFF` 找 ACPI RSDP；INT 10h VBE 4F00/4F01/4F02 选不超过 1280×1024 的最大 32bpp direct-color 线性模式；探测启动介质扇区大小（CD 2048 / 磁盘 512）；解析 ISO-9660 读 `/KERNEL.ELF` 的 ELF 头与程序头，经弹跳缓冲把各段流式拷到物理地址并清零 BSS；
   - stage2 32 位保护模式：为前 4 GiB 建 2 MiB 恒等页表，开 PAE/LME/PG 后远跳转进入 64 位模式；
   - stage2 64 位长模式：把 E820 转成 UEFI 风格 `EFI_MEMORY_DESCRIPTOR`（内核镜像区间标为 `LoaderCode`，4 GiB 以上截断丢弃，低 1 MiB 不报为 Conventional），在 `0x6000` 填 `BootConfig`（`boot_source = 1`），`cli` 后以 `rdi = &BootConfig` 调内核入口；
   - 整个过程不依赖任何 UEFI 服务，内核只看到一份标准 `BootConfig`。
3. **Kernel（`src/kernel/`）**
   - `entry.rs::_start`：`cli; cld`，在 `.bss` 里建最小引导页表（低地址恒等映射前 4 GiB + `PHYS_MAP_BASE` 高半区直接映射），切到高半区别名 `_start_high`，换到 `.bss` 里自带的 64 KiB 内核栈（下方一页未映射 guard），调用 `kmain`；
   - `cpu::init()`：自建平坦 GDT、64 位 TSS（含 IST1 独立栈）、256 项 IDT（向量 0–31 异常 stub、32–63 IRQ/MSI stub，保存通用寄存器与 FPU 状态；异常打印向量/错误码/CR2 解码后停机，#PF 在 probe 激活时可改写 RIP 恢复）；
   - `arch::paging` + `arch::vmem`：`paging::init()` 自建 4 级页表（`.text` R-X、`.rodata` R-- NX、`.data/.bss`/内核栈 RW- NX、栈 guard 与 NULL 页不映射、MMIO 独立窗口、帧缓冲 WC 映射失败回退 UC），开启 `IA32_EFER.NXE`、`CR0.WP`，CPU 支持时启用 SMEP/SMAP；`paging::selftest()` 主动触发 5 类 #PF 验证保护；
   - `PhysAllocator`（`mm::mem`）：位图页框分配器，仅使用 `Conventional` 区域，页 0 永不分配，支持多区域与 >4 GiB 物理页；`mm::dma` 提供严格低于 4 GiB 的 DMA 缓冲；
   - `Gfx::new()`：按 `width × height × 4` 从物理分配器申请 back buffer，`present()` 按 stride 行拷贝；`ui::console` 提供启动日志/控制台文本网格，demo 中按 F1 回放；
   - `heap::init()`：把物理分配器交给内核堆（`alloc` 全局分配器），`Box`/`Vec`/`String` 可用；
   - `thread::init()` + `task::time`：抢占式轮转调度器，每线程 32 KiB 内核栈（`vmem` 专用窗口映射 + guard 页）与 512 字节 `fxsave` 区，支持 `spawn`/`join`/`detach`/`sleep_ms`；60 fps 定时器 tick 驱动抢占；`task::sync` 提供 `SpinLock`/`Mutex`/`Semaphore`/`Completion`；
   - `arch::acpi` + `arch::apic` + `arch::hpet` + `arch::interrupts`：解析 RSDP→RSDT/XSDT→FADT/MADT/MCFG/HPET 与 DSDT `_S5_`；按 `irq_mode`（`legacy`/`apic`/`auto`）选择 8259 PIC + PIT 或 LAPIC（xAPIC/x2APIC）+ IOAPIC + LAPIC timer；向量 48..=63 为设备/MSI 池，由 `interrupts` 统一分配与注册 handler；timer/PS/2/抢占点由 `main.rs` 注册的 hook 接入（`arch` 不引用 `input`/`task`），ISR 未处理向量只计数（`irq.unhandled`）；ACPI 关机/复位可用；
   - `drivers::pci` + `drivers::device`：PCI 配置空间走 ACPI MCFG ECAM，缺失时回退 legacy 0xCF8/0xCFC；枚举 256 bus × 32 dev × 8 fn，探测 BAR 大小并保存/恢复 command 寄存器，按 `MatchRule` 匹配驱动并统一映射 MMIO BAR（UC/RW/NX）；
   - 内置驱动：`nvme`（NVMe 命名空间读写/flush）、`ahci`（SATA 盘）、`xhci`（xHCI 控制器、端口复位、地址分配、EP0 控制传输、USB 2.0 Hub 枚举与 route string/TT、HID 中断 IN 端点与 boot/report 描述符解码、MSI/MSI-X，USB 大容量存储仅枚举不驱动）、`edu`（QEMU 测试设备，MSI/MSI-X 自测与 DMA 往返）；
   - `input/`：统一输入核心（顶层模块，只依赖 `arch`）：PS/2 8042（IRQ1/IRQ12）与 USB HID 端点把报告解码为统一 `InputEvent`（`KeyEvent`/`MouseEvent`/`AbsPointerEvent`，带 `Source::{Ps2, Usb}`），进入 64 槽有界事件环；PS/2 可在 `ps2_mode = none` 时完全不触碰 8042；
   - `block.rs`：中立块设备接口（`BlockDevice`/`DeviceId`/注册表），驱动与文件系统共享；`fs/`：`block_cache`（写回缓存）→ `partition`（MBR 主分区 / GPT + CRC32，按 `DeviceId` 缓存）→ `vfs`（路径规范化、`Vfs` trait、`MountTable`）→ `fat32`（只读/读写 FAT32 卷）→ `runtime`（挂载首个 FAT32 卷，提供路径 API；生产构建严格只读，`WRITE_ENABLED = cfg!(feature = "disk-write")`）；
   - `boot.rs` 的 `BootContext::boot` 收尾：开中断 → （仅 `selftest` 构建）跑各子系统自测 → `drivers::init()`（按 `Driver` 的 `start_phase`/`start_thread` 回调启动 NVMe/AHCI/xHCI）→ `partition::probe_all()` → `runtime::mount()` → `ui::console::run_boot_screen_until_enter()` 打印启动控制台并等待 Enter → 进入 `snake-demo` 主循环（`host.rs::KernelHost` 适配，F1 切回启动日志控制台）。

## Boot ABI（`src/boot-abi/`）

Loader、BIOS stage2 与内核共用同一个 crate，结构体只定义一次、带显式填充与编译期偏移断言：

```rust
#[repr(C)] pub struct BootConfig {
    pub magic: u64,              // "SNKABI01"
    pub version: u32,            // 4
    pub boot_source: u32,        // 0 = UEFI loader，1 = BIOS loader（仅用于显示/诊断）
    pub video: VideoConfig,      // 帧缓冲物理基址/字节大小/stride/宽/高/像素格式
    pub memory_map: MemoryMapInfo, // ptr/len/desc_size/desc_version（UEFI 原始映射或 BIOS 转换结果）
    pub acpi_rsdp: u64,          // 0 表示未找到
    pub kernel_base: u64,        // 0x0400_0000
    pub kernel_entry: u64,       // 入口物理地址
    pub irq_mode: u32,           // auto / legacy / apic
    pub post_action: u32,        // none / poweroff / reboot
    pub ps2_mode: u32,           // auto / none
    pub reserved: u32,
}
```

`boot-abi` 用 `offset_of!`/`size_of` 编译期断言锁死布局；BIOS stage2 通过 `offset_of!` 常量操作数写入同一布局，布局漂移直接编译失败。`MemoryMapInfo::descriptors()` 按固件给出的 `desc_size` 步进，允许描述符大于 16 字节的情况。

## 已验证

- `scripts\check.ps1`：layering guard（`check_layers.py`：76 文件、16 模块、56 边、无环，含 `global_asm!` 符号归属检查）、fixtures guard（4 项 FAT32 夹具常量 + 17 项用户夹具检查，含 `PT_NOTE` ABI note 的 `user.ld` `LONG` 值与双配额常量）与 ABI 文档守卫（`check_abi_docs.py`：27 个 syscall 全 `testing`、32 个 errno、240 个常量、5 个结构体布局与 `src/user-abi` 一致，校验 `SYS_*` 编号连续与结构体断言齐全，并交叉核对 `KEY_*` 与 `input::Key`）及三者 `--selftest`（6 + 6 + 1 个负向用例全部被拒绝）通过；`cargo test -p snake-logic` 49 个、`cargo test -p snake-user-abi` 31 个宿主单测通过；clippy（`kernel`/`demo`/`logic`/`user-abi`/`bios`/`bios-mbr`）0 警告、`rustfmt --check` 111 个文件通过；`tools/mkuser.py --build` 构建 `src/user` 骨架并校验产物 ELF（含 ABI note）；四种特性组合（`selftest,disk-write`、`selftest`、`disk-write`、生产）kernel 0 警告（crate 级 `allow(dead_code)` 已移除，仅自测代码全部 `cfg(feature = "selftest")`，局部 `allow(dead_code)` 按用途注明）；**15 条 QEMU 链路 + 2 条 ACPI 关机/重启动作全部 PASS**（含 PS/2 与 USB 键鼠、USB Hub 下游鼠标、NVMe/AHCI 数据盘 FAT32 挂载/读写/持久化、hybrid ISO 光盘/硬盘/U 盘三种介质、5 GiB 高内存、PIC/PIT 与 APIC/x2APIC 双后端）；
- `scripts\make-iso.ps1`：生成生产 ISO `build/SnakeOS.iso`（无 `selftest` 特性，严格只读挂载 FAT32，不写盘、不 flush；ISO 内不含自测报告）；
- 真机验证：UEFI 路径已在实机上启动并进入 demo（PS/2 与 USB 键盘；USB Hub 下游鼠标枚举已在 QEMU 回归覆盖，实机复测待确认，日志线索见 `docs/ROADMAP.md`）；`docs/REVIEW.md` 记录了当前代码评审的遗留债务与修复顺序。

## 已知边界 / 下一步

- 单核，内核 ring 0 + 用户 ring 3（阶段 7 起逐步落地；当前尚无用户态/系统调用实现），无 SMP、无 POSIX 兼容层（仅 `docs/DESIGN.md` §5.7 声明的子集）；用户态 ABI 已定稿于 `docs/abi/`（27 个 syscall，全部 `testing`，新增最小 `SYS_FCNTL = 27` 支持 `F_GETFD`/`F_SETFD`（`O_CLOEXEC`）与 `F_GETFL`/`F_SETFL`（仅 `O_NONBLOCK`）；阻塞模型为 `O_NONBLOCK` + `SYS_POLL`，无 `EINTR`；`SYS_PIPE` 带 `flags`（`O_NONBLOCK`/`O_CLOEXEC` 设在两端；校验顺序 `flags`→`EMFILE`→`ENOMEM`→`EFAULT`，失败不安装任何 fd）；`brk`/`mmap` 采用按需分页（只建 VMA，首次 `#PF` 分配清零页；`-ENOMEM` 限 VMA/页表元数据失败，`MAP_FIXED` 为区间 VMA 替换原子化；合法 VMA 缺页物化 OOM 终止进程为 `faulted(14)`）；参数位宽：`u32`（`flags`/`prot`/`request`/`whence`/`clock_id`/`cmd`/`arg`）取低 32 位、`fd` 取低 32 位 `i32`、`argc`/`nfds`/`len` 为完整 `u64`、`pid`/`timeout_ms`/`offset` 为完整 `i64`；`read`/`write` 的 `len == 0` 仍先校验 `fd`（`EBADF` 优先）；`/dev/console` 为内核翻译的最小 ASCII 字节流（允许短读、可拆开转义序列，写时 `0x08`/`0x7F` 均退格擦除），不支持 ANSI/CSI/UTF-8；`/dev/input` 仅 `O_RDONLY` 打开、输出 `KEY_*`（HID page 0x07，与`snake_logic::input::Key` 判别值一致），设备输入队列为全局共享多读者消费；用户 ELF 须带恰好一条 `PT_NOTE` SnakeOS ABI note（只按 `p_offset`/`p_filesz` 读取，`p_vaddr` 不映射），受 `MAX_USER_IMAGE`（16 MiB）与 `MAX_USER_VM_PAGES`（2048 页）配额约束，`e_entry` 经 `snake_user_libc::entry!` 汇编蹦床进入 Rust 入口；仅 `syscall` 入口、不提供 `int 0x80`；`SYS_UNLINK` 不删目录，`ENOTEMPTY` 保留）；`snake-demo` 暂与内核同地址空间链接，`host.rs` 是待用户态落地后替换的适配层；demo 核心只经 `StorageHost` 的裸字节块 I/O（`read_file`/`write_file`/`storage_writable`）访问存储，存档路径与文本格式归 `snake-demo`（`docs/REVIEW.md` P2-5 已修复）。
- 生产构建（`make-iso.ps1`，无特性）严格只读：不写盘、不 flush，`KernelHost` 在只读或未挂载时跳过写尝试并返回 `false`；写盘策略由独立 `disk-write` feature 控制（`WRITE_ENABLED = cfg!(feature = "disk-write")`），与 `selftest` 正交（`docs/REVIEW.md` P0-2 已修复：仅自测项全部 `cfg(feature = "selftest")` 门控，crate 级 `allow(dead_code)` 已移除、四种特性组合 0 警告，诊断收敛到 `diag.rs`）。
- 存储：FAT32 仅 512 字节扇区、8.3 短名、无 LFN 创建、单文件 ≤ 4 GiB−1；运行时只挂载首个 FAT32 卷且不卸载，与 `vfs` 共享 `MountTable`（P1-6 已修复）；MBR 支持主分区与扩展分区 EBR 链（最多 32 个逻辑分区，P2-7 已修复）；文件时间戳取 CMOS RTC，不可用时回退固定时间（P3-1 已修复）。
- BIOS 路径：stage2 仅处理前 4 GiB E820 区间；VBE 仅支持 32bpp direct-color 线性帧缓冲；内核镜像从 ISO-9660 流式读取，不再受低内存暂存上限限制。
- 输入：`Key` 覆盖完整 USB HID usage page 0x07（含 0xE0..=0xE7 修饰键）并提供 `LedState`/`input::leds()`，PS/2 通过 `0xED` 同步锁键 LED（P3-6 已修复）；USB HID 键盘 LED 输出报告（SET_REPORT）尚未发送、PS/2 `Pause`（`0xE1` 序列）未解码；USB Hub 最深 3 级，SuperSpeed Hub 下游端口跳过；无 HIDI2C 触控板与 USB 大容量存储驱动（后者仅枚举）。
- I/O 等待：NVMe/AHCI/xHCI 在 APIC 后端由 MSI/MSI-X 中断唤醒，legacy PIC 由 1 ms 轮询兜底，`Completion` 已接入等待闭环（P1-3 已修复）；同步原语（`Mutex`/`Semaphore`/`Completion`）使用侵入式 `WaitQueue`，`join` 以 `joiner` 指针阻塞等待（P1-4 已修复）。
- 内存：`PhysAllocator` 最多 64 个区域，相邻/重叠区间先合并，超限区间计入 `dropped_regions`/`dropped_bytes`（P1-8 已修复）；`heap::grow` 连续物理页分配失败时按 `pages/2` 降级；页清零责任按调用方写入契约（P2-3 已修复）；`heap::with_phys` 使用独立物理分配器状态（P1-1 已修复）。
- 构建与验证：`src/bios`（`snake-bios`，源码 `src/bios/src/lib.rs`）与 `src/bios/mbr`（`snake-bios-mbr`，源码 `src/bios/mbr/src/lib.rs`）已入 workspace 并采用标准包布局，纯逻辑在宿主可测 crate `snake-logic`（P1-9 已修复），ABI 契约在 `snake-user-abi`（字面值与结构布局由宿主单测冻结）；内核链接脚本与 `-z max-page-size=4096` 由 `src/kernel/build.rs` 输出 `cargo:rustc-link-arg`，根 `.cargo/config.toml` 只保留内核 codegen rustflags（`relocation-model=static`/`code-model=large`/`panic=abort`/`no-redzone=y`）；声明限制：BIOS stage2 的 ISO-9660/ELF 加载与 `BootConfig` 偏移断言仍与 `boot-abi`/loader 各一份实现、`tools/mkbios.py` 仍直接调 rustc 编译同一源码、`loader` 因 `uefi` crate 不在 clippy 范围、`src/user` 由 `tools/mkuser.py --build` 构建校验而不在 clippy 范围、ACPI 失败注入未做（见 `docs/DESIGN.md` §7）。
- 设备与错误信号：`Device` 以类型化 driver data 归属实例状态，`device::init` 按值接管设备表，NVMe/AHCI/xHCI 统一按实例持有控制器（AHCI 每槽独立 MSI 向量，xHCI 最多 4 个控制器），`edu` 单实例（P2-1 已修复）；`Error` 带 64 字节内联动态上下文并提供 `best_effort()`，`let _ =`/`unwrap_or` 已逐类审计（P2-4 已修复）。
- 文档与债务全貌见 `docs/DESIGN.md`（契约状态汇总 §6、范围声明 §7）、`docs/REVIEW.md`（P0–P3）与 `docs/ABI-REVIEW.md`（阶段 7 ABI 评审及处理状态）与 `docs/REVIEW-2026-12-24.md`（结构与用户态 ABI 复审及分批处理状态）；P0–P3 共 29 条已全部收口；阶段 7 正在推进（7.0–7.0.6、7.1.0（U-1..U-8 ABI 专题）、7.1.1（S-2/S-7.1/S-7.2/S-7.4 结构批次 B）与 7.1.2（S-3/S-4/S-1/S-6 结构批次 C）完成，7.1.3–7.1.7 内核重构和 7.1.8 用户 ABI 修订已落地，7.3–7.4 和 8.1 已完成，7.5 与 8.3 已有内核自测，下一步是缺页处理与用户复制）。
