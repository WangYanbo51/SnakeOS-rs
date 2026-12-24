# Rust 原生开发与自举

目标是在 SnakeOS 内从源码重建可启动的 SnakeOS，再逐步实现 Rust 编译器自举。保留外部交叉构建与救援镜像，开发过程中不覆盖唯一的可启动副本。

## 里程碑与验收

| 里程碑 | 前置能力 | 可复现的验收 |
| --- | --- | --- |
| B1 交叉编译用户程序 | 7a–7d，独立页表、用户栈、ELF 加载、最小 syscall | 外部构建静态 Rust ELF，从 FAT32 启动，输出文字并退出。父进程取得状态，错误程序被隔离。 |
| B2 用户态 Rust 运行库 | 7e–7g，内存分配、文件对象和进程 | 先在 `no_std + alloc` 下运行 `Vec` 和 `String`。再为拟议的 `x86_64-unknown-snakeos` 目标移植 `std`，验证文件读写、线程同步、子进程和管道。 |
| B3 原生编译 | B2，长文件名文件系统、链接器、工具链运行库 | 交叉构建以 SnakeOS 为 host 的种子编译器。断开外部构建服务，在系统内运行 `rustc`，编译并运行 hello，再用本地依赖离线构建包含构建脚本和过程宏的 Cargo 工程。 |
| B4 操作系统自举 | B3，裸机和 UEFI 目标支持，原生镜像工具 | 在系统 A 编译内核、用户程序、BIOS 与 UEFI 加载器并生成独立镜像 B。从 B 启动后再重建 C，记录源码提交、工具链、依赖校验值和启动回归结果。 |
| B5 编译器自举 | B4，Rust 源码与固定种子，构建系统和代码生成后端依赖 | 在 SnakeOS 内用 stage0 重建 stage1，再用 stage1 重建 stage2。以 stage2 编译测试程序并跑编译器测试，单独记录可复现性差异。 |

## 现在应保留的边界

- 内核继续使用 `x86_64-unknown-none`。用户程序当前也以该目标配合专用链接脚本构建。新增 SnakeOS 用户目标时分别验证入口栈、链接、ABI note 和运行库。内核 ABI 与用户态 libc 分层。
- ABI v1 的 64 KiB 栈、16 MiB 文件段配额、2048 页映像配额、32 个 FD 和固定地址窗口用于早期验证。B2 前测量工具链需求，变更冻结常量时升级 ABI 并重建用户程序。
- FAT32 保留给引导和交换。B2 前通过 VFS 接入支持长文件名、目录遍历、工作目录、原子重命名、链接和文件锁的开发卷，优先评估 ext2。补齐文件映射、TLS、线程等待、环境变量与随机源。
- B3 前区分 build、host、target。先在外部构建编译器，验证本地链接、动态库或等价的过程宏加载方案。依赖以锁文件和本地 vendor 目录固定，SMP 属于性能改进。
- B4 前将 PowerShell、Python 中构建与打包必需的步骤移植为原生工具或提供可运行的解释器。QEMU 可留在外部独立验收，不能由宿主代编译产物。

参考 [Rust 新目标移植指南](https://rustc-dev-guide.rust-lang.org/building/new-target.html) 与 [编译器自举流程](https://rustc-dev-guide.rust-lang.org/building/bootstrapping/what-bootstrapping-does.html)。
