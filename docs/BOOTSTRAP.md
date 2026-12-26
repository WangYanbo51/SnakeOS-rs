# Rust 原生开发与自举

目标是在 SnakeOS 内从源码重建可启动的 SnakeOS，再逐步实现 Rust 编译器自举。保留外部交叉构建与救援镜像，开发过程中不覆盖唯一的可启动副本。

## 里程碑与验收

| 里程碑 | 前置能力 | 可复现的验收 |
| --- | --- | --- |
| B1 交叉编译用户程序 | 7–8，独立页表、用户栈、ELF 加载、最小 syscall | 外部构建静态 Rust ELF，从 FAT32 启动，输出文字并退出。父进程取得状态，错误程序被隔离。 |
| B2 用户态 Rust 运行库 | 9–13，内存分配、文件对象和进程 | 先在 `no_std + alloc` 下运行 `Vec` 和 `String`。再为拟议的 `x86_64-unknown-snakeos` 目标移植 `std`，验证文件读写、线程同步、子进程和管道。 |
| B3 原生编译 | B2，长文件名文件系统、链接器、工具链运行库 | 交叉构建以 SnakeOS 为 host 的种子编译器。断开外部构建服务，在系统内运行 `rustc`，编译并运行 hello，再用本地依赖离线构建包含构建脚本和过程宏的 Cargo 工程。 |
| B4 操作系统自举 | B3，裸机和 UEFI 目标支持，原生镜像工具 | 在系统 A 编译内核、用户程序、BIOS 与 UEFI 加载器并生成独立镜像 B。从 B 启动后再重建 C，记录源码提交、工具链、依赖校验值和启动回归结果。 |
| B5 编译器自举 | B4，Rust 源码与固定种子，构建系统和代码生成后端依赖 | 在 SnakeOS 内用 stage0 重建 stage1，再用 stage1 重建 stage2。以 stage2 编译测试程序并跑编译器测试，单独记录可复现性差异。 |

## 前置条件

- **B1**　内核继续使用 `x86_64-unknown-none`。initramfs 根中的常驻 `/init`（PID 1）已默认拉起并监督 Ring 3 Shell；[生产内核的磁盘 ELF 启动](../README.md#从-fat32-运行-rust-elf)仍可验证交叉构建、执行与显式 FAT32 PID 1 退出。`SYS_EXEC` 进程映像替换也已接入并通过 FAT32 双后端链路验收。
- **B2**　测量[现有配额](abi/arch/x86_64.md)能否容纳工具链。扩大冻结常量须升级 ABI。保留 FAT32，引入长文件名开发卷、文件映射、TLS 和线程同步。
- **B3**　区分 build、host、target。验证本地链接和过程宏加载，锁定依赖并准备 vendor 目录。SMP 用于提升性能。
- **B4**　移植构建、打包脚本或提供原生解释器。允许外部 QEMU 验收，编译和生成镜像须在 SnakeOS 内完成。

参考 [Rust 新目标移植指南](https://rustc-dev-guide.rust-lang.org/building/new-target.html) 与 [编译器自举流程](https://rustc-dev-guide.rust-lang.org/building/bootstrapping/what-bootstrapping-does.html)。
