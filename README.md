# SnakeOS-rs

[SnakeOS](https://github.com/WangYanbo51/SnakeOS) 的 Rust 重写版。UEFI 和 BIOS 通过同一份 `BootConfig` 启动 x86-64 内核。默认进入内核图形演示，也可在 QEMU 中显式启动 FAT32 上的 Ring 3 程序。

## 在 Windows 上运行

从仓库根目录打开 PowerShell。需要 Python 3、QEMU、OVMF 和 Rust 工具链（含 `x86_64-unknown-uefi`、`x86_64-unknown-none`、Clippy、rustfmt）。本地工具目录为 `.tools/toolchain`、`.tools/qemu` 和 `.tools/ovmf`。

```powershell
.\scripts\env.ps1               # 当前 PowerShell 会话加载仓库 Rust 工具链
.\scripts\run.ps1 -Gui          # UEFI 磁盘，方向键操作，关窗口退出
.\scripts\run.ps1 -Iso -Keys    # UEFI 光盘，自动按键和截图
.\scripts\run.ps1 -Bios -Keys   # BIOS 光盘，也可改用 -Gui
.\scripts\make-iso.ps1          # 只生成生产镜像 build/SnakeOS.iso
.\scripts\check.ps1             # 完整回归
```

生产镜像的 FAT32 只读。用户程序可读写 `/tmp`，重启清空，单文件上限 512 KiB，总计 2 MiB，最多 64 个文件和目录。回归开启 `selftest,disk-write`，会修改测试数据盘，请使用脚本生成的镜像。双引导 ISO 可作为光盘、硬盘或 USB 介质启动。写入实体介质会覆盖原数据。

## 从 FAT32 运行 Rust ELF

在仓库根目录构建用户程序，选择一种启动方式。以下示例使用生产内核和临时数据盘。`--build` 与 `--user-elf` 通过 Cargo 离线运行[宿主校验器](src/logic/examples/check_user_elf.rs)，复用内核的 [ELF 装载规则](docs/abi/arch/x86_64.md#elf-装载规则)。仅生成占位镜像仍只需 Python。

```powershell
.\scripts\env.ps1
python tools/mkuser.py --build
.\scripts\run.ps1 -UserElf build/user/DISK.ELF
.\scripts\run.ps1 -Gui -UserElf build/user/TTY.ELF
.\scripts\run.ps1 -Gui -UserElf build/user/SH.ELF
.\scripts\run.ps1 -UserElf build/user/STRESS.ELF
.\scripts\run.ps1 -UserElf build/user/RUSTHEL.ELF
.\scripts\run.ps1 -UserElf build/user/INIT.ELF -AsInit
```

- [DISK.ELF](src/user/smoke/src/disk.rs) 覆盖 ABI v1 全部 27 项调用，包括文件共享偏移、设备、时钟、匿名管道、`poll` 和 `exec` 回滚。脚本配套提供 `/BIN/INIT.ELF`。
- [TTY.ELF](src/user/smoke/src/bin/tty.rs) 在 QEMU 窗口回显一行 ASCII 输入，按回车后显示键盘来源并退出。它从标准输入读取字符，用 `read_event` 从 `/dev/input` 读取原始事件。
- [SH.ELF](src/user/sh/src/main.rs) 提供前台 Shell。试试 `myapp | cat`、`echo hello > /tmp/msg`、`cat /tmp/msg` 和 `sleep 30000`。Ctrl+C 终止前台管道，`exit` 返回内核。脚本为此镜像配套 `/BIN/MYAPP.ELF`。命令支持绝对路径或 `/BIN` 下的短名，最多 8 段管道，重定向符两侧需留空格。
- [STRESS.ELF](src/user/smoke/src/stress.rs) 验证进程表满后可复用，再测 64 轮子进程回收。预热 1 次、正式测试 16 次非法指令异常均为预期行为。看到 `stress end` 和退出码 0 即通过用户态检查，完整回归还会逐轮核对资源占用。
- [RUSTHEL.ELF](src/user/smoke/src/hello.rs) 将标准输出复制到 FD 7，关闭 FD 1 后经 FD 7 输出 `Hello from Rust on SnakeOS!`。
- [INIT.ELF](src/user/init/src/main.rs) 以 PID 1 运行，验证 `kill` 和孤儿回收，输出 `SnakeOS init: orphan reaped` 和 `SnakeOS init: PID 1 ready`。退出后内核回收剩余子进程并关机。尚未启动 Shell。

磁盘启动时，`argv[0]` 是镜像内路径，子进程为 `/BIN/HELLO.ELF`，PID 1 为 `/BIN/INIT.ELF`。环境变量为空。

仅运行可信的 SnakeOS 静态 ELF。普通启动不会执行磁盘文件。内核不再按五秒时限终止程序，交互式 ELF 默认可一直等待输入，指定 `-Timeout` 可限时。复用已有内核可用 `python scripts/run-qemu.py --user-elf build/user/DISK.ELF --console`。加 `--bios --sata-disk` 切换到 BIOS 和 SATA。

## 验证与排错

- `scripts/check.ps1` 验证抢占和进程回收。[WAIT.ELF](src/user/smoke/src/wait.rs) 依赖测试框架创建两个子进程，串口出现 `user.wait=ok` 表示阻塞等待、错误地址重试和状态回收通过。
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
