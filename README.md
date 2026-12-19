# SnakeOS-rs

一个从零写起的 x86-64 玩具操作系统：**Rust 编写的 uefi-rs 引导器 + 无依赖的裸机 Rust 内核**，在 QEMU + OVMF 上一键构建、打包、启动并做自动化验证。同一个 ISO 镜像同时支持 **UEFI 引导** 和 **传统 BIOS 引导**（双引导）：UEFI 走 `uefi-rs` Loader，BIOS 走 `bios/` 里手写的 16→32→64 位 stage1/stage2 引导器，两条路径加载同一份 `kernel.elf`、传入同一份 `BootConfig`，内核一行不用改。

这是对原 [SnakeOS](https://github.com/WangYanbo51/SnakeOS)（EDK2 C 引导器 + C 内核）按评审意见重写的版本：修掉了 `ExitBootServices` 内存映射交接、ELF 加载契约、借用的固件栈、没有自己的 GDT/IDT、没有自己的页表与保护、16 MiB 静态 back buffer 等问题，并把整个工程放进一个 Cargo workspace。

```
SnakeOS-rs
├─ boot-abi/     Loader 与内核共享的 Boot ABI（BootConfig / VideoConfig / 内存映射迭代器）
├─ loader/       UEFI 引导器，编译为 BOOTX64.EFI（uefi 0.42，uefi-rs）
├─ bios/         传统 BIOS 引导器：stage1.rs（512 字节 MBR 引导扇区）+ stage2.rs（VBE/E820/ELF/长模式跳板）+ 链接脚本
├─ kernel/       裸机内核，固定地址 0x0400_0000 的 ET_EXEC（x86_64-unknown-none）
├─ scripts/      run.ps1（构建 + 运行）、make-iso.ps1（构建 + 生成 ISO）、check.ps1（一键回归基线）、run-qemu.py（打包 + 启动 + 截图 + 断言）
├─ tools/        mkfat.py（纯 Python FAT12/FAT16 镜像生成）、mkbios.py（组装 BIOS 引导镜像）、mkiso.py（纯 Python ISO-9660 + El Torito 双平台启动）、ppm2png.py、gen_font.py（Spleen 8x16 → font_data.rs）、fetch_qemu.py
├─ .toolchain/   项目内 Rust 工具链（rustup/cargo，不写 C 盘用户目录）
└─ .tools/       项目内 QEMU 与 OVMF 固件
```

## 快速开始

```powershell
# 一键回归基线：编译 loader/kernel，依次验证 磁盘 UEFI / ISO UEFI / ISO BIOS 三条链路
scripts\check.ps1

# 一键：编译 loader/kernel → 生成 FAT16 磁盘镜像 → QEMU+OVMF 启动 → 截图 + 键盘验证
scripts\run.ps1 -Keys

# 想看窗口并自己用方向键玩：启动后会一直运行，关掉窗口才退出
scripts\run.ps1 -Gui

# 脚本自动发送方向键并核对串口日志/截图差异，验证完自动关闭
scripts\run.ps1 -Keys

# 只生成双引导 ISO（build\SnakeOS.iso），不启动 QEMU
scripts\make-iso.ps1

# 从光驱启动 ISO，用 UEFI（OVMF）做验证
scripts\run.ps1 -Iso -Keys

# 从光驱启动同一个 ISO，用传统 BIOS（SeaBIOS）做验证
scripts\run.ps1 -Bios -Keys

# 传统 BIOS 下打开窗口自己玩（关窗口才退出）
scripts\run.ps1 -Bios -Gui
```

等价的手动命令：

```powershell
$env:RUSTUP_HOME = "$PWD\.toolchain\rustup"
$env:CARGO_HOME  = "$PWD\.toolchain\cargo"
.\.toolchain\cargo\bin\cargo.exe build --release -p snake-loader --target x86_64-unknown-uefi
.\.toolchain\cargo\bin\cargo.exe build --release -p snake-kernel --target x86_64-unknown-none
python scripts\run-qemu.py --keys
```

产物：

| 文件 | 说明 |
| --- | --- |
| `target/x86_64-unknown-uefi/release/snake-loader.efi` | PE/COFF 引导器，镜像里放在 `\EFI\BOOT\BOOTX64.EFI` |
| `target/x86_64-unknown-none/release/snake-kernel` | ELF64 `ET_EXEC` 内核，镜像里放在 `\kernel.elf` |
| `build/esp.img` | MBR + 一个 0x0E 分区 + FAT16 卷（1 MiB 对齐，UEFI 磁盘镜像） |
| `build/BIOSBOOT.IMG` | 1.44 MiB 软盘格式的 BIOS 引导镜像：stage1 + stage2 + `kernel.elf` |
| `build/SnakeOS.iso` | 双引导 ISO-9660：El Torito 启动目录同时含 BIOS（1.44 MB 软盘仿真）与 EFI（platform 0xEF，no-emulation）两个平台，约 7.2 MiB |
| `build/serial.log` | COM1 串口日志（BIOS stage2、loader 与内核的全部诊断输出） |
| `build/screen-1.png` / `screen-2.png` | QEMU `screendump` 抓到的两帧画面 |

`scripts/run-qemu.py --keys` 会等内核打印 `entering demo loop`，然后通过 QEMU monitor 注入 `left/up/down/right` 四个按键，检查串口日志里是否出现内核解码出的事件（`[kernel] key event: ...`），并对比前后截图。全部通过才返回 0。

## 回归基线（`scripts\check.ps1`）

`scripts\check.ps1` 是每次改内核前后都要跑的一键基线（`-SkipBuild` 可跳过 cargo，`-Timeout 45` 可调超时）：

- 先编译 `snake-loader`（`x86_64-unknown-uefi`）与 `snake-kernel`（`x86_64-unknown-none`）；
- 依次跑三条链路并逐项断言：`uefi-disk`（`build/esp.img` + OVMF）、`uefi-iso`（`build/SnakeOS.iso` + OVMF CD-ROM）、`bios-iso`（`build/SnakeOS.iso` + SeaBIOS El Torito 软盘仿真）；
- 每条链路检查 runner 退出码、loader/BIOS stage2 横幅、`ExitBootServices` 或长模式跳转、内核 GDT/IDT、自有页表（`own page tables active ... NX=1 WP=1`）、5 项页保护自测（`.text` 不可写、`.rodata` 不可写、`.data` 不可执行、NULL 页 #PF、栈 guard 页 #PF）与 `protection self-test ok (5/5 faults caught)`、`boot source`、视频模式与 back buffer、demo loop、4 个方向键，以及前后截图像素差 > 500；
- 日志、串口日志和两张截图保存在 `build\baseline\`（`summary.txt` 记录 commit 与结果）；任何一项失败脚本以非 0 退出。

## 双引导 ISO（`build/SnakeOS.iso`）

`scripts\make-iso.ps1` 先编译 loader/kernel，再调 `tools/mkbios.py` 组装 `build/BIOSBOOT.IMG`，最后调 `tools/mkiso.py`（纯 Python，无外部工具）生成：

```
build/SnakeOS.iso  (ISO-9660, 3624 × 2048 字节)
├─ LBA 16  Primary Volume Descriptor
├─ LBA 17  Boot Record ("EL TORITO SPECIFICATION")
├─ LBA 18  Volume Descriptor Set Terminator
├─ LBA 19/20  L/M Path Tables
├─ /EFI/BOOT/BOOTX64.EFI   ← 直接可见的 ISO 树副本
├─ /KERNEL.ELF             ← 直接可见的 ISO 树副本
├─ /EFIBOOT.IMG            ← 1.44 MiB FAT12 ESP 镜像（内含上面两个文件）
├─ /BIOSBOOT.IMG           ← 1.44 MiB 软盘格式 BIOS 引导镜像（stage1 + stage2 + kernel.elf）
├─ boot catalog            ← 4 个 32 字节条目：
│    Validation Entry      platform 0x00（80x86 BIOS）
│    Initial Entry         0x88 / media 0x02（1.44 MB 软盘仿真）→ BIOSBOOT.IMG
│    Section Header        0x91 / platform 0xEF（EFI），1 个 section entry
│    Section Entry         0x88 / media 0x00（no-emulation）→ EFIBOOT.IMG
└─ 尾部零填充，使 EDK2 按 2 KiB 块换算出的 EFI 分区不越出介质
```

两条启动路径：

- **UEFI**：固件读 El Torito 目录的 EFI section → 把 `EFIBOOT.IMG` 当成块设备挂载 → 加载 `\EFI\BOOT\BOOTX64.EFI`（uefi-rs Loader）→ Loader 从同一 FAT 卷读 `\kernel.elf` → 退出 Boot Services 后跳入内核，与磁盘镜像走完全相同的链路。
- **BIOS**：SeaBIOS 读目录的 Initial Entry → 把 `BIOSBOOT.IMG` 映射成 1.44 MB 软盘（drive 0x00）→ 加载其 0 扇区到 `0x7C00` → stage1 用 INT 13h CHS 读入 stage2 → stage2 完成 VBE / E820 / ELF 加载 / 页表 / 长模式切换 → 以同一份 `BootConfig` 跳入同一个内核。

`scripts\run.ps1 -Iso` 在 QEMU 里用 `-drive media=cdrom` + `ide-cd` 挂载该 ISO 并配 OVMF；`scripts\run.ps1 -Bios` 挂同一个 ISO 但不带 pflash，走 QEMU 自带的 SeaBIOS。两种模式都会等内核打印 `entering demo loop` 并核对 `[kernel] boot source: UEFI/BIOS`，其余截图/键盘断言一致。

## 启动链路

1. **OVMF** 从磁盘镜像的 FAT16 分区，或 ISO 的 El Torito EFI 启动镜像（FAT12）加载 `\EFI\BOOT\BOOTX64.EFI`。
1b. **BIOS 引导（`bios/stage1.rs` + `bios/stage2.rs`）** —— 仅在 BIOS/SeaBIOS 路径执行：
   - **stage1**（512 字节，链接在 `0x7C00`）：保存 `DL` 引导盘号，逐扇区用 INT 13h AH=02h CHS 读取 1..31 扇区到 `0x8000`，然后 16 位远跳转过去；
   - **stage2 实模式**：初始化 COM1 打印进度；打开 A20；INT 15h E820 采集内存图（最多 64 项）到 `0x5400`；扫描 EBDA / `0xE0000`–`0xFFFFF` 找带校验和的 ACPI RSDP；INT 10h VBE 4F00/4F01/4F02 选出不超过 1280×1024 的最大 32bpp 线性模式（要求 direct color、标准 R/G/B 位置，换算成 RGBX/BGRX）；从 LBA 32 读 `kernel.elf` 到 `0x10000`（先读 1 扇区解析 ELF64 头/程序头，算出总扇区数再读剩余部分，上限 384 KiB）；
   - **stage2 32 位保护模式**：平坦 4 GiB 段；按 `PT_LOAD` 把段拷到 `p_paddr` 并清零 BSS；在 `0x90000` 建 4 级页表（PML4→PDPT×4→PD×4，2048 个 2 MiB 页恒等映射前 4 GiB）；开 PAE/LME/PG 后远跳转进入 64 位模式；
   - **stage2 64 位长模式**：把 E820 转换成 UEFI 风格 `EFI_MEMORY_DESCRIPTOR`（usable→Conventional(7)、reserved→0、ACPI reclaim→9、ACPI NVS→10、bad→8；4 GiB 以上截断/丢弃；低 1 MiB 不报为 Conventional；内核镜像区间单独切出并标成 `LoaderCode(1)`），写到 `0x70000`；填 `BootConfig`（`boot_source = 1`）；`cli`，`rdi = &BootConfig`，`call` 内核入口；
   - 整个过程不依赖任何 UEFI 服务，内核只看到一份标准的 `BootConfig`，因此内核代码与链接脚本一行未改。
2. **Loader（uefi-rs）**
   - 枚举 GOP 的全部模式，只接受 32 位 RGB/BGR 线性帧缓冲，优先不超过 1280×1024 的最大模式，否则选超过上限中最小的（不会盲取 `MaxMode - 1`）；
   - 用 `FileSystem` 读 `\kernel.elf`，交给 `loader/src/elf.rs` 严格校验；
   - `allocate_pages(AllocateAddress(KERNEL_BASE), LOADER_CODE, pages)` 占住 `[0x0400_0000, 末尾)`，整段清零后按 `PT_LOAD` 拷贝；
   - 填写 `BootConfig`（视频、ACPI RSDP、内核入口），调用 `boot::exit_boot_services(...)`（库内部按规范做 `GetMemoryMap → ExitBootServices` 重试）；`exit_boot_services` 失败时库会复位机器而不是带病继续；
   - 退出后不再调用任何固件服务，只把内存映射缓冲区指针写回 `BootConfig`，`cli; xor ebp,ebp; call entry`，`rdi = &BootConfig`。
3. **Kernel**
   - `_start`（`kernel/src/entry.rs`）：`cli; cld`，把 `rsp` 切到 `.bss` 里自带的 64 KiB 内核栈，然后 `call kmain`——从此不再使用固件栈；
   - `cpu::init()`：安装自己的平坦 GDT（0x08 内核代码 / 0x10 内核数据 / 0x18 为 64 位 TSS，含 IST1 独立栈 8 KiB，供 #DF 与 #PF 使用，避免栈溢出/guard 页故障升级为三重故障）、刷新段寄存器并 `ltr`，安装 256 项 IDT（向量 0–31 全部有 stub，保存 15 个通用寄存器 + vector/error/rip/cs/rflags 到 `ExceptionFrame`；异常打印向量、错误码、`CR2` 与 P/W/U/RSVD/I-D 解码、RIP/CS/RFLAGS 后停机；#PF 在 probe 激活时可改写保存的 RIP 恢复执行）；
   - `paging::init()`（`kernel/src/paging.rs`，**内核自建页表**）：4 级页表（PML4→PDPT→PD→PT），页表页从 `PhysAllocator` 申请；恒等映射全部 RAM 为 `WB/RW/NX`（大范围用 2 MiB 大页，内核段与特殊区域拆成 4 KiB 页）；`.text` 映射 `R-X`，`.rodata` 映射 `R-- NX`，`.data/.bss`/内核栈映射 `RW- NX`；栈底保留 1 页 guard 不映射、页 0 不映射（NULL guard）；`BootConfig`、内存映射缓冲区映射 `RW- NX`；帧缓冲映射 `UC`（`PWT|PCD`，`RW- NX`）；开启 `IA32_EFER.NXE` 与 `CR0.WP`，写 `CR3` 切到新 PML4（清 `CR4.PGE` 后写以刷新全部 TLB）；
   - `paging::selftest()`（保护自测）：用内联汇编 probe 主动触发 5 次 #PF（写 `.text`、写 `.rodata`、执行 `.data`、写 NULL、写栈 guard 页），在 #PF 处理器里核对错误码与 `CR2` 后跳到恢复标签继续执行，全部捕获打印 `protection self-test ok (5/5 faults caught)`，否则停机；从此内核不再是"所有内存都可读可写可执行"；
   - `PhysAllocator::init()`：只把 `Conventional` 内存当可用区，且起始页从 `PAGE_SIZE`（4 KiB）起算，永不分配物理页 0；loader 申请的 `LoaderCode`/`LoaderData`（loader 自身、内核镜像、`BootConfig`、内存映射缓冲区）天然保持保留；
   - `Gfx::new()`：按 `width × height × 4` 从 `PhysAllocator` 申请 back buffer（1280×1024 时 1280 页 = 5 MiB，不再有 16 MiB 静态数组），按 `stride` 行拷贝 `present()`；
   - `kmain` 之后进入演示循环：轮询 PS/2 键盘（有界等待 + 16 项环形队列 + 每帧最多排空 16 字节），方向键/WASD 移动方框，方框同时自动反弹。

## ELF 加载契约（`loader/src/elf.rs`）

内核必须满足、loader 逐条强制检查：

- `ET_EXEC`、`EM_X86_64`、小端 ELF64、`e_version == 1`、`e_ehsize == 64`、`e_phentsize == 56`、`1 ≤ phnum ≤ 64`；
- 不允许 `PT_DYNAMIC` / `PT_INTERP` → **无运行期重定位**；
- 每个 `PT_LOAD`：`p_filesz ≤ p_memsz`、`p_align` 为 2 的幂、`p_vaddr == p_paddr`（恒等映射）、`p_offset + p_filesz` 不越界、段不重叠、`KERNEL_BASE ≤ p_paddr`、整段位于 `[KERNEL_BASE, KERNEL_BASE + 32 MiB)`；
- 入口点落在某个 `PT_LOAD` 段内。

对应到内核侧就是 `kernel/linker.ld`：`KERNEL_BASE = 0x04000000`，`.text.entry` 放最前面（`_start` 正好在基址），`.text`/`.rodata`/`.data`/`.bss` 各自按 4 KiB 对齐并导出 `__text_start/__text_end`、`__rodata_start/__rodata_end`、`__data_start/__data_end`、`__bss_start/__bss_end`，内核栈是 `.bss` 里独立的 `.stack` 段（64 KiB，4 KiB 对齐），其下方保留一页 `__stack_guard_start..__stack_guard_end`；页表建立时正是按这些符号给各段赋精确权限并取消映射 guard 页。`kernel/build.rs` 把链接脚本和 `-z max-page-size=4096` 传给 `rust-lld`。Cargo 配置里 `relocation-model=static`、`code-model=small`、`panic=abort`。

## Boot ABI（`boot-abi`）

Loader 与内核依赖同一个 crate，结构体只定义一次、都带显式填充：

```rust
#[repr(C)] struct BootConfig {
    magic: u64,              // "SNKABI01"
    version: u32,            // 2
    boot_source: u32,        // 0 = UEFI loader，1 = BIOS loader（仅用于显示/诊断）
    video: VideoConfig,      // framebuffer 物理基址/字节大小/stride/宽/高/像素格式
    memory_map: MemoryMapInfo, // ptr/len/desc_size/desc_version；UEFI 下是固件原始映射，BIOS 下是 0x70000 处的转换结果
    acpi_rsdp: u64,          // 0 表示未找到
    kernel_base: u64,        // 0x0400_0000
    kernel_entry: u64,       // _start
}
```

BIOS 引导器在汇编里按固定偏移填写这个结构，`boot-abi` 里用 `const _: () = assert!(offset_of!(...) == ...)` 在编译期锁死布局，布局一漂移构建就会失败。`MemoryMapInfo::descriptors()` 按固件给出的 `desc_size` 步进、逐字节小端读取，允许描述符比 16 字节类型更大的情况，对截断缓冲区返回空迭代而不是越界。

## 已验证

`scripts\run.ps1 -Keys` 在本机（Windows 11 / QEMU 11.1.1 / OVMF edk2-stable202611 / rustc stable）实际运行结果：

- OVMF 从 `UEFI Misc Device`（virtio-blk-pci）启动 `BOOTX64.EFI`；
- Loader 选中 1280×1024 BGRX 模式（`fb 0x80000000`），加载 140816 字节、4 个段（`seg0 .text 0x7000` / `seg1 .rodata 0x2000` / `seg2 .data 0x1000` / `seg3 .bss+stack 0x15000`）的内核，`[0x4000000, 0x401f000)` 共 31 页，RSDP 为 `0x1fe6b014`；
- `ExitBootServices` 后内核安装自有 GDT/TSS/IDT，读到 100 个内存描述符、462 MiB 常规内存；
- `paging::init()` 建好自有页表：`cr3 0x1000, pml4 0x1000, 21 table pages, 242 x 2MiB + 8258 x 4KiB mappings, NX=1 WP=1`；保护自测 5 项全部命中预期 #PF：写 `.text` 得 `err=0x3 cr2=0x4000000`（P|W）、写 `.rodata` 得 `err=0x3 cr2=0x4007020`、执行 `.data` 得 `err=0x11 cr2=0x4009000`（P|I/D）、写 NULL 得 `err=0x2 cr2=0x0`、写栈 guard 页 `0x400e000` 得 `err=0x2`，随后 `protection self-test ok (5/5 faults caught)`；
- back buffer 1280 页（5120 KiB）分配在 `0x100000`；
- 演示循环满速运行（约 1900 帧/秒），monitor 注入的 Left/Up/Down/Right 全部被内核 PS/2 驱动解码并通过串口打印。
- 同一套 loader/kernel 打包成 `build/SnakeOS.iso` 后，用 `scripts\run.ps1 -Iso -Keys` 从 QEMU 的 CD-ROM（`UEFI QEMU DVD-ROM`）启动同样通过：页表与自测输出与磁盘路径一致（`cr3 0x1000, 21 table pages, 242 x 2MiB + 8258 x 4KiB`，5/5），四个方向键全部解码，前后截图像素差约 7404。
- 同一个 ISO 用 `scripts\run.ps1 -Bios -Keys`（SeaBIOS，无 OVMF）启动也通过：stage1/stage2 依次打印 `e820 map collected` / `vbe linear framebuffer set` / `kernel.elf staged` / `entering 32-bit protected mode` / `long mode, boot config ready`，0.5 秒进入 demo loop；内核报告 `boot source: BIOS`、`memory map: 8 descriptors, 510 MiB conventional, 124 KiB loader-owned`、`video: 1280x1024 stride 1280 fmt BGRX fb 0xfd000000`（VBE LFB），随后内核丢弃 stage2 的页表重建自己的：`cr3 0x100000, pml4 0x100000, 10 table pages, 253 x 2MiB + 2560 x 4KiB mappings, NX=1 WP=1`，5 项保护自测同样 5/5（`cr2` 与 UEFI 路径一致），back buffer 分配在 `0x10a000`，四个方向键全部解码，前后截图像素差约 7481。
- `scripts\check.ps1` 对上述三条链路逐项断言共 25 项（含页表与 5 项 probe），全部 PASS。

## 已知边界 / 下一步

- 内核仍然是单线程、关中断、轮询键盘；没有定时器中断、调度器、用户态和系统调用。
- 页表是**内核自己的**（在退出 Boot Services / 进入长模式后重建，不再借用 loader/BIOS stage2 留下的页表），但仍是**恒等映射**且仅覆盖低 4 GiB 规范地址半区：未迁高半区、未做 KASLR、不支持 4 GiB 以上物理内存；帧缓冲用 `UC`（PWT|PCD）而非 WC/PAT。
- 所有代码仍运行在 ring 0，没有用户态隔离；`.text` 是 `R-X`（页表只读但可读，x86-64 不借助 PKU 无法做真正的 execute-only），页表页本身位于普通 `RW` 内存中，只有内核能碰到它们。
- 页保护自测只覆盖 5 个代表性场景（写 `.text`/`.rodata`、执行 `.data`、NULL、栈 guard），不是形式化验证；自测在启动时执行一次。
- PS/2 驱动只翻译方向键/WASD 的 make code，不做扫描码集合探测，也不支持键盘中断。
- 字体为 Spleen 8x16（BSD-2-Clause，原生 8×16 像素字体，非缩放轮廓字），源码在 `tools/fonts/spleen-8x16.bdf`，由 `tools/gen_font.py` 生成 `kernel/src/font_data.rs`（ASCII 32–126）；范围之外显示 `?`。
- 没有文件系统驱动、没有多核（AP）支持；`no_std`，没有 `alloc`。
- BIOS 引导器是为 **El Torito 软盘仿真（1.44 MB）** 设计的：`BIOSBOOT.IMG` 固定 2880 扇区，内核暂存区上限 384 KiB（`kernel.elf` 目前约 138 KiB）；`stage2` 只处理前 4 GiB 的 E820 区间（更大的物理内存会被截断，因为页表只恒等映射 4 GiB）。它假设 VBE 提供 32bpp direct-color 线性帧缓冲（QEMU std VGA / Bochs VBE 均满足），非标准 RGB 掩码会报错停机。
- 双引导仅覆盖光盘启动路径（BIOS 走 El Torito 软盘仿真，UEFI 走 EFI section）；`build/esp.img` 仍是纯 FAT16 UEFI 磁盘镜像，没有 MBR 引导代码，不能直接被 BIOS 启动；把 ISO 直接 `dd` 到 U 盘时 BIOS 也无法从该布局启动（缺少 isohybrid MBR）。

继续往上走的顺序：把内核迁到高半区并为用户态/内核态拆分 PML4（继续用现有 `Mapper` 与 `PTE_USER`），再把 PIT/APIC 定时器和键盘中断接上（TSS 已就位，可加 IST 或特权级切换栈），然后是物理帧分配器之上的 `alloc`、调度器和用户态（SYSCALL/SYSRET）。
