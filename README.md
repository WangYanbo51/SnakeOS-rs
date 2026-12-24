# SnakeOS-rs

[SnakeOS](https://github.com/WangYanbo51/SnakeOS) 的 Rust 重写版。UEFI 和 BIOS 通过同一份 `BootConfig` 启动 x86-64 内核。当前可以用键鼠操作 Snake，演示程序仍运行在内核地址空间。启动自测用内嵌指令验证 Ring 3 缺页和异常隔离（`user.ring3=ok`）。磁盘上的用户程序仍是静态 ELF 骨架。

## 在 Windows 上运行

从仓库根目录打开 PowerShell。需要 Python 3、QEMU、OVMF 和 Rust 工具链（含 `x86_64-unknown-uefi`、`x86_64-unknown-none`、Clippy、rustfmt）。本地工具目录为 `.tools/toolchain`、`.tools/qemu` 和 `.tools/ovmf`。

```powershell
.\scripts\run.ps1 -Gui          # UEFI 磁盘，方向键操作，关窗口退出
.\scripts\run.ps1 -Iso -Keys    # UEFI 光盘，自动按键和截图
.\scripts\run.ps1 -Bios -Keys   # BIOS 光盘，也可改用 -Gui
.\scripts\make-iso.ps1          # 只生成生产镜像 build/SnakeOS.iso
.\scripts\check.ps1             # 完整回归
```

生产镜像默认只读。回归开启 `selftest,disk-write`，会修改测试数据盘，请使用脚本生成的镜像。双引导 ISO 可作为光盘、硬盘或 USB 介质启动。写入实体介质会覆盖原数据。

## 验证与排错

- 快速检查可运行 `cargo test -p snake-logic -p snake-user-abi`。完整回归还检查模块依赖、夹具、ABI 文档、格式、Clippy 和用户 ELF。
- QEMU 覆盖 UEFI/BIOS、PIC/PIT 和 APIC、5 GiB 内存、PS/2 与 USB Hub、NVMe/GPT 与 AHCI/MBR、FAT32 持久化，以及 ACPI 关机和重启。具体组合见 [测试配置](scripts/lib/check-modes.ps1)。
- 单次启动查看 `build/serial.log`、`report.json` 和 `screen-*.png`。批量回归先看 `build/baseline/summary.txt`，再查对应链路的串口、报告和截图。`-SkipBuild` 复用构建产物，改过源码后请重新构建。

## 从哪里读起

| 关注点 | 入口 |
| --- | --- |
| 启动交接 | [UEFI](src/loader)、[BIOS](src/bios)、[Boot ABI](src/boot-abi/src/lib.rs)、[内核初始化](src/kernel/src/boot.rs) |
| 内核与演示 | [内核](src/kernel/src)、[纯逻辑](src/logic/src)、[Snake](src/demo)、[设计契约](docs/DESIGN.md) |
| 用户态 | [ABI 规范](docs/abi/README.md)、[编码定义](src/user-abi/src)、[用户程序](src/user) |
| 下一步 | [路线图](docs/ROADMAP.md)、[Rust 自举验收](docs/BOOTSTRAP.md) |
| 变更与评审 | [里程碑](docs/HISTORY.md)、[评审索引](docs/REVIEW.md) |
