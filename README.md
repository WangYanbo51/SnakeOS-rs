# SnakeOS-rs

[SnakeOS](https://github.com/WangYanbo51/SnakeOS) 的 Rust 重写版。UEFI 和 BIOS 通过同一份 `BootConfig` 启动 x86-64 内核。生产镜像默认从只读 initramfs 根启动常驻 PID 1（`/init`）并进入 Ring 3 Shell；当 initrd 缺失、损坏或 `/init` 无法运行时回退到内核诊断控制台。

## 在 Windows 上运行

从仓库根目录打开 PowerShell。需要 Python 3、QEMU、OVMF 和 Rust 工具链（含 `x86_64-unknown-uefi`、`x86_64-unknown-none`、Clippy、rustfmt）。本地工具目录为 `.tools/toolchain`、`.tools/qemu` 和 `.tools/ovmf`。

直接运行 `.\scripts\run.ps1` 打开菜单。按回车选择持久化，输入 `Q` 退出。也可以直接指定模式：

```powershell
.\scripts\run.ps1 persistent       # 持久根盘，等同下方手写命令的启动方式
.\scripts\run.ps1 live             # 只读 Live
.\scripts\run.ps1 login            # 登录版，制作方法见 docs/LOGIN.md
.\scripts\run.ps1 dev              # 增量构建当前源码并启动
.\scripts\run.ps1 live -Serial     # 在当前 PowerShell 中操作
.\scripts\run.ps1 live -Uefi -Smoke  # 无窗口验证 UEFI 启动
.\scripts\run.ps1 persistent -Preview # 仅查看计划，不构建、不启动
```

首次构建用户程序前，运行 `. .\scripts\env.ps1` 和 `cargo fetch --locked --manifest-path src/user/Cargo.toml --target x86_64-unknown-none` 缓存依赖。

生产模式复用已有 ISO，默认 SeaBIOS 光盘启动。首次使用请按[模式表](#命名启动模式)制盘。`dev` 默认从 UEFI 磁盘启动，旧参数 `-Gui`、`-SerialStdio`、`-Iso -Keys`、`-UserElf` 仍可用。窗口默认由 QEMU 自选，和手写命令一致。可加 `-Display sdl` 切回旧窗口，或 `-Display gtk` 指定 GTK。

| 脚本 | 用途 |
| --- | --- |
| `scripts/env.ps1` | 给当前 PowerShell 加载 Rust 工具链 |
| `scripts/make-iso.ps1` | 制作生产 ISO，默认只读 Live |
| `scripts/check.ps1` | 主回归测试 |
| `scripts/check-serial.ps1` | 独立串口交互和 COM1/COM2 隔离测试 |

Shell 提示符为 `snakeos:/$ `，随 `cd` 更新。输入 `help` 查看命令，`exit` 或空行按 Ctrl+D 会让 PID 1 重新启动 Shell。

在任一常驻 Shell 中输入 `poweroff` 或 `shutdown` 关机，输入 `reboot` 重启。操作立即结束两个终端的进程，`/tmp` 会清空，请先保存工作。三个命令都不带参数，不支持管道和重定向。交互式 QEMU 重启后会重新进入 Shell。

生产 ISO 和 `-Gui` 下按 Alt+F1、Alt+F2 切换两个 Shell。每个终端独立保留工作目录、语言、命令历史和正在编辑的内容，文件系统共享。按 Shift+PageUp、Shift+PageDown 翻看最多 128 行滚屏历史，输入文字回到实时画面。图形程序独占显示或输入时暂停切换。`-SerialStdio` 只镜像第一个终端。

输入 `locale zh_CN` 切换简体中文，再输入 `help` 查看中文帮助。`locale` 显示当前语言，`locale en_US` 切回英文。设置只影响本次 Shell 会话。新 Shell 默认使用英文。

`-SerialStdio` 下，Ctrl+C 中断前台程序，Ctrl+] 关闭 QEMU。按键按美式键盘布局发送。COM1 的 `serial.log` 保留内核报告，COM2 的 `tty.log` 记录终端输出。终端直接显示 ANSI 控制序列，请只用它运行可信程序。

```sh
ls
ls /BIN
mkdir -p /tmp/demo/src
cd /tmp/demo
pwd
touch notes
echo "hello | SnakeOS">notes && cat notes
cp notes backup
wc backup
which snake
ls -l
cat notes
rm notes
cd ..
```

`ls -l` 显示类型、字节数和名称，目录带 `/` 后缀。`touch` 创建空文件，已有文件保留内容，暂不更新时间戳。`cd` 仅改变当前 Shell 的目录，省略路径返回根目录。重定向支持 `<`、`>`、`>>`，两侧可省略空格。命令可用 `|`、`;`、`&&`、`||` 连接，支持引号和反斜杠转义。

- 左右键、Home/End、Delete 和退格编辑当前行。上下键翻阅最近 16 条命令，输入片段后按 Ctrl+R 向前搜索。
- Tab 补全当前名称，优先匹配原大小写，再忽略 ASCII 大小写。输入 `cat /utf8` 后按 Tab 可得到 `cat /UTF8.TXT`。连续两次 Tab 列出候选。直接回车遵循文件系统的大小写规则。
- Ctrl+A/E 跳到行首尾，Ctrl+U/K/W 删除光标前、光标后或前一个词，Ctrl+L 清屏，Ctrl+C 取消。
- 输入 `cat /doc`，按 Tab，再输入 `read` 并按 Tab，可补全 `/docs-文档/Readme-说明.txt`。暂未提供中文输入法。
- `stat /tmp` 显示挂载号、文件编号、UID、GID 和权限位。路径最多 1024 个 UTF-8 字节，每个分量最多 255 字节。
- 每行最多 256 个 UTF-8 字节，单条命令最多 15 个参数（含命令名），管道最多 8 段。支持 `$NAME` 展开，单引号和反斜杠可阻止展开。暂不支持通配符。
- 试试 `sleep 30000 | cat &`，用 `jobs` 查看，`fg %1` 切到前台。按 Ctrl+Z 暂停，`bg %1` 后台继续，`kill %1` 终止整组。编号以 `jobs` 为准，`kill 123` 只终止本会话作业中的 PID 123。
- 每个 Shell 最多管理 8 个作业。Ctrl+C 终止前台管道。后台读终端会暂停，`fg` 后可继续输入。退出 Shell 时剩余作业一起终止。

根 `/` 为只读 initramfs（含 `/init`、`/BIN/SH.ELF`、`/BIN/SNAKE.ELF`、`/BIN/GFXTEST.ELF`、`/BIN/MYAPP.ELF`、`/BIN/HELLO.ELF`、`/HELLO.TXT`）；最多四个 FAT32 数据卷按发现顺序挂在 `/mnt`、`/mnt2`、`/mnt3`、`/mnt4`；`/tmp` 为可写 ramfs（重启清空，单文件上限 512 KiB，总计 2 MiB，最多 64 个文件和目录），`/dev` 提供 console/input/null/fb0/kmsg。默认生产镜像的 FAT32 只读；回归开启 `selftest,disk-write` 会修改测试数据盘，请使用脚本生成的镜像。双引导 ISO 可作为光盘、硬盘或 USB 介质启动。写入实体介质会覆盖原数据。

在 Shell 输入 `snake` 启动贪吃蛇。方向键或 WASD 转向，空格、Enter 或鼠标左键开始、暂停和重开，Esc、Q 或 Ctrl+C 返回 Shell。游戏需要至少 640×448 的显示区域。

- **RAM** 模式把最高分保存在 `/tmp`，同一次开机内有效。
- **DISK** 模式需用 `.\scripts\make-iso.ps1 -EnableSaves` 生成 `build/SnakeOS-saves.iso`。它允许用户程序读写首个 FAT32 数据卷的 `/SAVES` 目录。只在准备好的数据盘上使用。无法建立存档目录时回退到 RAM，写入或校验失败时显示 `SAVE ERROR`。

在图形窗口的 Shell 中输入 `gfxtest`，可看到用户态 [libgfx](src/user/libgfx/src/lib.rs) 绘制的 640×400 日落风景、标题和按键提示。方向键或鼠标移动十字光标，按住鼠标左键变红。按 Enter、Esc 或 Ctrl+C 返回终端。示例源码见 [gfxtest.rs](src/user/smoke/src/bin/gfxtest.rs)。

[键鼠输入](src/user/libgfx/src/input.rs) 用 `Input::open()` 独占 `/dev/input`。`input.wait(-1)` 等待事件，`wait(0)` 立即返回，正数表示毫秒超时。`Pointer::update` 处理相对移动、绝对坐标和鼠标按钮。独占期间程序自行处理 Ctrl+C，释放 `Input` 后恢复终端快捷键。

输入 `clear;cat /UTF8.TXT` 可查看中英文混排，`gfxtest` 可查看用户态图形文字。键盘当前为 US 布局，中文输入法计划在 12.5 实现。

[文字绘制](src/user/libgfx/src/text.rs) 支持 `canvas.draw_text(8, 32, "你好，SnakeOS！", 2, 0xffcb7d)`。ASCII 使用内置 8×16 Spleen，中文使用 16×16 [GNU Unifont 16.0.04](https://unifoundry.com/pub/unifont/unifont-16.0.04/) 子集，缺字显示 `?`。点阵和 [OFL 许可](tools/fonts/SnakeCJK-LICENSE.txt) 随镜像分发，离线构建无需下载。[生成脚本](tools/gen_cjk.py) 记录了原始版本和校验值。

## 环境和用户态服务

```sh
export PATH=/tmp:/BIN
export TZ=UTC
echo "zone=$TZ"
env
unset TZ
logger "first event" "second event"
cat /tmp/logd.log
```

`cd` 修改进程工作目录。`PATH` 默认 `/BIN`，显式路径跳过搜索。`export NAME=value` 设置环境，`unset NAME` 删除，环境最多 15 项、共 4096 字节。`LC_ALL`、`LC_MESSAGES`、`LANG` 按顺序选择语言。`TZ` 目前仅传递给程序，不修改时钟显示。

`logger` 启动独立的 `logd` 进程，通过两条管道逐条发送日志和接收结果。每个参数对应一行，服务随客户端关闭管道退出。日志位于 `/tmp`，重启清空。见 [用户态服务设计](docs/DESIGN.md#新服务的边界)。

## 查看内核日志

```sh
dmesg
dmesg -l error
dmesg -w -l warn
dmesg > /tmp/boot.log
```

`dmesg` 读取本次启动保留的内核记录。`-l` 精确选择 `info`、`warn` 或 `error`，没有匹配项时不输出。`-w` 先显示历史，再等待新记录，按 Ctrl+C 退出。每行包含等级、启动后秒数（毫秒精度）、内核模块和正文，定时器启动前时间为 0。只读 `/dev/kmsg` 保留最近 32 KiB，重启清空。当前所有进程均可读取，分享日志前请检查设备信息和地址。`logger` 写入的用户态日志仍在 `/tmp/logd.log`。

## 编辑源码

在 Shell 输入 `edit /tmp/main.rs`，写入 `fn main() {}`，按 Ctrl+S 保存、Ctrl+Q 退出，然后用 `cat /tmp/main.rs` 查看。方向键、Home/End、Delete、退格和 Tab 可用。未保存时连按两次 Ctrl+Q 放弃更改。Ctrl+C 会强制中断前台程序。

支持不含 NUL 的 UTF-8 文本，最大 512 KiB。保存需要同目录临时空间。Live 模式的 `/tmp` 重启即清空，持久化启动可用 `/home/main.rs`，挂载可写源码卷后也能编辑 `/src` 下的文件。

## 查看系统信息

命令可直接在 Shell 使用，也能接管道或重定向。`mount` 只列出现有挂载。

| 命令 | 文件 | 内容 |
| --- | --- | --- |
| `ps` | `/proc/processes` | 用户进程 PID、父进程、状态和程序名 |
| `free` | `/proc/meminfo` | 物理页分配器管理的内存和内核堆，单位 KiB |
| `mount` | `/proc/mounts` | 挂载点、文件系统类型、写入策略 |
| `lsblk` | `/sys/block` | 块设备编号、名称、块数和每块字节数 |
| `lspci` | `/sys/pci` | PCI 地址、厂商及设备编号、类别、驱动 |
| `lscpu` | `/sys/cpu` | 架构和 CPU 厂商 |

用 `cat /proc/1/status` 查看 PID 1，用 `cat /proc/uptime` 查看启动秒数。两个目录均只读。打开文件时生成快照，重新打开即可刷新。

## 持久化启动

在项目根目录的 PowerShell 中运行。首次创建 `root.img` 后重复使用，制盘工具拒绝覆盖已有镜像。

```powershell
.\scripts\make-iso.ps1 -PersistentRoot
python tools/mkroot.py build/root.img
.\.tools\qemu\mingw64\bin\qemu-system-x86_64.exe -machine q35 -cpu qemu64,+smep,+smap -m 512M -smp 1 -vga std -cdrom build/SnakeOS-root.iso -boot order=d -drive "id=rootdisk,if=none,format=raw,file=build/root.img" -device "nvme,drive=rootdisk,serial=snakeos" -serial file:build/root-serial.log
```

在 Shell 中执行 `echo hello > /home/note`、`echo zh_CN > /etc/locale`、`reboot`。重启后用 `cat /home/note` 和 `locale` 检查。`/tmp` 每次启动清空。`/init`、`/BIN` 和其他镜像自带条目来自只读 `/live`。

缺失、损坏或重复的根卷会回退 Live。也可直接用默认 `SnakeOS.iso` 启动，忽略根卷。停机后用 `python tools/source_tar.py build/root.img build/root-backup.tar` 导出。根卷使用与源码卷相同的限额和追加日志。要用临时磁盘验收，请在构建持久化版本后运行 `python scripts/check_root.py`。

### 命名启动模式

`.\scripts\run.ps1 模式名` 自动选择 ISO、数据盘和日志目录，并检查内核特性。默认图形交互，加 `-Uefi` 切换固件、`-Serial` 改用终端、`-Smoke` 验证启动后退出。

| 模式 | 镜像 | 磁盘 | 期望状态 |
| --- | --- | --- | --- |
| `live` | `build/SnakeOS.iso`（`make-iso.ps1`） | 无（可用 `--nvme-disk` 附加） | `fs.root=initramfs`，`fs.runtime.mode=read-only` |
| `login` | `build/SnakeOS-login.iso`（[设置账户](docs/LOGIN.md)） | 无 | 停在 `login:`，不注入按键 |
| `persistent` | `build/SnakeOS-root.iso`（`make-iso.ps1 -PersistentRoot`） | `build/root.img`（缺失时自动创建） | `fs.root=persistent` |
| `source` | `build/SnakeOS-source.iso`（`make-iso.ps1 -EnableSource`） | `build/rust-source.img`（需先导入） | `fs.source=mounted` |
| `saves` | `build/SnakeOS-saves.iso`（`make-iso.ps1 -EnableSaves`） | `build/nvme.img`（仅缺失时创建 GPT+FAT32） | `fs.runtime.mode=read-write`，`fs.runtime=mounted` |

底层 `python scripts/run-qemu.py --boot 模式名` 仍默认用 UEFI（OVMF）从 CD-ROM 启动，加 `--bios` 改用 SeaBIOS；默认无窗口冒烟测试到 Shell 后退出，加 `--gui --interactive` 或 `--serial-stdio` 保持交互。每次运行的 `serial.log`、`report.json` 和截图放在 `build/boot-<mode>/`，可用 `--run-dir` 改路径；`--nvme-disk PATH` 可覆盖默认数据盘。

## 可选源码卷

`ln old new` 创建硬链接。`mv temp target` 原子替换普通文件。两条命令都要求同一可写挂载，支持 `/tmp` 和 `/src`。`/tmp` 重启清空。

在项目的 Rust 环境中，用新的镜像路径导入源码。`-EnableSource` 单独生成 `build/SnakeOS-source.iso`，默认生产镜像和 `-EnableSaves` 镜像均只读挂载源码卷。

```powershell
$src = Join-Path (rustc --print sysroot) 'lib/rustlib/src/rust'
python tools/mksource.py $src build/rust-source.img
.\scripts\make-iso.ps1 -EnableSource
python scripts/run-qemu.py --bios --serial-stdio --nvme-disk build/rust-source.img
```

进入 Shell 后试试 `cat /src/library/core/Cargo.toml`。用 `shutdown` 停机后执行 `python tools/source_tar.py build/rust-source.img build/export.tar` 导出。`python scripts/check_serial.py --source build/rust-source.img` 用副本验证写入、重启和导出。

也可直接导入未压缩的 tar。对于带单个顶层目录的 Rust 发布源码包，使用 `python tools/mksource.py rustc-src.tar build/rust-full.img --strip-root`，保留大小写、Unix 模式和链接目标。切回默认内核后可用 `python scripts/check_serial.py --resident --source build/rust-source.img` 验证只读挂载。

默认日志为 64 MiB，可用 `--journal-mib` 调整。日志写满需要导出后重建。内核暂不跟随符号链接，文件映射是私有快照。详见 [存储设计](docs/DESIGN.md)。

## 从 FAT32 运行 Rust ELF

在仓库根目录构建用户程序，选择一种启动方式。以下示例使用生产内核和临时数据盘。`--build` 与 `--user-elf` 通过 Cargo 离线运行[宿主校验器](src/logic/examples/check_user_elf.rs)，复用内核的 [ELF 装载规则](docs/abi/arch/x86_64.md#elf-装载规则)。仅生成占位镜像仍只需 Python。

```powershell
.\scripts\env.ps1
python tools/mkuser.py --build
.\scripts\run.ps1 -UserElf build/user/DISK.ELF
.\scripts\run.ps1 -Gui -UserElf build/user/TTY.ELF
.\scripts\run.ps1 -SerialStdio -UserElf build/user/TTY.ELF
.\scripts\run.ps1 -Gui -UserElf build/user/SH.ELF
.\scripts\run.ps1 -UserElf build/user/STRESS.ELF
.\scripts\run.ps1 -UserElf build/user/RUSTHEL.ELF
.\scripts\run.ps1 -UserElf build/user/INIT.ELF -AsInit
```

- 等待子进程时可以在控制台 fd 上请求 `POLLCHILD`，随后用 `try_wait` 查询状态。管道读写和关闭会唤醒阻塞的对端。
- 用户线程用 `snake_user_libc::thread::spawn(|n| n as u32 + 1, 41)` 创建，取出句柄后调用 `join()` 得到 `Ok(42)`。丢弃句柄会保留栈、TLS 和线程槽直到进程退出。共享数据可用 [Mutex 和 Condvar](src/user/libc/src/sync.rs) 保护，等待返回后需重新检查条件。示例见 [threads.rs](src/user/smoke/src/threads.rs)。
- 用户程序可以用 `sigaction` 捕获 `SIGINT`、`SIGTERM` 和 `SIGTSTP`，用 `sigmask` 屏蔽信号。被回调打断的等待可能返回 `EINTR`。示例见 [check_handlers](src/user/smoke/src/disk.rs)。
- 默认 Shell 以 root 运行。`whoami` 查看当前身份，`guest whoami` 只对这条命令降权。`guest dmesg` 和 `guest echo x > /tmp/x` 会被拒绝。管道中只对带 `guest` 前缀的那一段降权。可用 `mkdir /tmp/g`、`chown guest /tmp/g`、`guest echo ok > /tmp/g/f`、`guest chmod 600 /tmp/g/f` 验证目录授权。`/tmp` 权限随重启清空，尚无登录认证。
- [DISK.ELF](src/user/smoke/src/disk.rs) 覆盖 ABI v1 全部 65 项调用，包括多线程共享文件偏移、资源限制、随机源、设备、时钟、匿名管道、双向消息通道、线程抢占与 TLS、`poll` 和 `exec` 回滚。测试盘配套提供 `/BIN/INIT.ELF` 和 [IPCSVC.ELF](src/user/smoke/src/ipc_service.rs)，后者通过通道接收只读文件和共享内存，计算后返回结果。
- 程序默认逐字节读取终端。用 `set_tty_mode(0, TTY_ICANON | TTY_ECHO)` 开启整行输入和回显，`set_tty_mode(0, 0)` 恢复。Ctrl+U 清行，Ctrl+D 提交当前内容，空行时表示 EOF。
- [TTY.ELF](src/user/smoke/src/bin/tty.rs) 演示规范行输入和回显。输入 `Hex`，按退格再输入 `llo`，回车后应看到 `line: Hello` 和键盘来源。
- [SH.ELF](src/user/sh/src/main.rs) 提供交互式 Shell。试试 `myapp | cat`、`echo hello > /tmp/msg`、`cat /tmp/msg` 和 `sleep 30000`。Ctrl+C 终止前台管道，`exit` 返回内核。脚本为此镜像配套 `/BIN/MYAPP.ELF`。命令支持显式路径或 `PATH` 下的短名，最多 8 段管道。
- [STRESS.ELF](src/user/smoke/src/stress.rs) 验证进程表满后可复用，再测 64 轮子进程回收。预热 1 次、正式测试 16 次非法指令异常均为预期行为。看到 `stress end` 和退出码 0 即通过用户态检查，完整回归还会逐轮核对资源占用。
- [RUSTHEL.ELF](src/user/smoke/src/hello.rs) 将标准输出复制到 FD 7，关闭 FD 1 后经 FD 7 输出 `Hello from Rust on SnakeOS!`。
- [INIT.ELF](src/user/init/src/main.rs) 是 FAT32 磁盘 PID 1 冒烟测试（需 `-AsInit`），验证 `kill` 和孤儿回收，输出 `SnakeOS init: orphan reaped` 和 `SnakeOS init: PID 1 ready` 后退出关机。它只服务显式 FAT32 测试链路，不是默认根上的常驻 `/init`。

磁盘启动时，`argv[0]` 是镜像内路径，子进程为 `/BIN/HELLO.ELF`，PID 1 为 `/BIN/INIT.ELF`。环境变量为空。

仅运行可信的 SnakeOS 静态 ELF。普通启动不会执行磁盘文件。内核不再按五秒时限终止程序，交互式 ELF 默认可一直等待输入，指定 `-Timeout` 可限时。复用已有内核可用 `python scripts/run-qemu.py --user-elf build/user/DISK.ELF --console`。加 `--bios --sata-disk` 切换到 BIOS 和 SATA。

## initramfs 打包与常驻 PID 1 验收

`tools/mkinitramfs.py` 把 `mkuser.py --build` 生成的 `INITD.ELF`（作为 `/init`）与 `/BIN/*.ELF`、`HELLO.TXT` 打包成确定性的 cpio `newc` 归档；内核通过 `snake-logic::initramfs` 全量校验后挂载。常驻 PID 1 实现见 [initd.rs](src/user/init/src/initd.rs)。

```powershell
# 构建生产只读镜像并验证默认直接进入 Shell（含命令执行和 PID 1 重拉验证）
.\scripts\make-iso.ps1
python scripts/run-qemu.py --iso --resident-shell

# 显式验收动作（fw_cfg action=initrd，post_action=5）：verify 模式自动验证后 ACPI 关机
python scripts/run-qemu.py --iso --action initrd --irq apic
```

完整回归包含 BIOS 和 UEFI 启动、双介质隔离、initrd 损坏或读取失败、缺少 `/init` 或 Shell、Shell 崩溃等场景。正常 `exit` 会立即重启 Shell，连续 5 次启动失败或异常退出则进入内核演示恢复界面。

## 验证与排错

- `scripts/check.ps1` 验证抢占和进程回收。[WAIT.ELF](src/user/smoke/src/wait.rs) 依赖测试框架创建两个子进程，串口出现 `user.wait=ok` 表示阻塞等待、错误地址重试和状态回收通过。
- 串口交互测试（TTY 行编辑、PID 1 init、常驻 Shell 的作业控制/编辑器/文件操作、COM1 与 COM2 隔离）单独运行：先执行一次 `check.ps1` 或 `run.ps1 dev` 构建产物，再执行 `.\scripts\check-serial.ps1`（或 `python scripts/check_serial.py`）。它不计入 `build\baseline\summary.txt`，因为按键经 QEMU 监视器逐键注入、4 次 QEMU 启动串行，全程约 2 分钟。
- 快速检查可运行 `cargo test -p snake-logic -p snake-user-abi`。完整回归还检查模块依赖、夹具、ABI 文档、格式、Clippy 和用户 ELF。
- QEMU 覆盖 UEFI/BIOS、PIC/PIT 和 APIC、5 GiB 内存、PS/2 与 USB Hub、NVMe/GPT 与 AHCI/MBR、FAT32 持久化，以及 ACPI 关机和重启。具体组合见 [测试配置](scripts/lib/check-modes.ps1)。
- 单次启动查看 `build/serial.log`、`report.json` 和 `screen-*.png`。批量回归先看 `build/baseline/summary.txt`，再查对应链路的串口、报告和截图。`-SkipBuild` 复用构建产物，改过源码后请重新构建。

## 从哪里读起

| 关注点 | 入口 |
| --- | --- |
| 启动交接 | [UEFI](src/loader)、[BIOS](src/bios)、[Boot ABI](src/boot-abi/src/lib.rs)、[内核初始化](src/kernel/src/boot.rs) |
| 内核与演示 | [内核](src/kernel/src)、[纯逻辑](src/logic/src)、[Snake](src/user/snake)、[设计契约](docs/DESIGN.md) |
| 用户态 | [ABI 规范](docs/abi/README.md)、[编码定义](src/user-abi/src)、[用户程序](src/user) |
| 下一步 | [路线图](docs/ROADMAP.md)、[Rust 自举验收](docs/BOOTSTRAP.md) |
| 变更与评审 | [里程碑](docs/HISTORY.md)、[评审索引](docs/REVIEW.md) |
