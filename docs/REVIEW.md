# 代码评审索引

基线 `f4e41cf` 的 P0–P3 共 29 项已处理。后续验收以 [设计契约](DESIGN.md) 和回归结果为准。

| 复查重点 | 检查位置 |
| --- | --- |
| 中断上下文、锁顺序、线程切换与 FPU | `arch::sync`、`task`、C-IRQ 与 C-CONC |
| 物理页、堆、DMA、渲染目标与卸载回收 | C-MEM、C-OWN、启动自测的资源计数 |
| 驱动实例、PCI 状态、挂载与写盘策略 | C-DEV、C-FS、存储回归及只读构建 |
| `/tmp` 容量、打开后删除和跨挂载写保护 | `fs::vfs::ramfs`、`fs::runtime`、`DISK.ELF` 与 C-IO-1.3 |
| 设备队列、按键翻译、跨页事件提交 | `sys::devices`、`snake_logic::console`、`TTY.ELF` 与 C-IO-1.1 |
| 汇编符号、模块依赖、报告与测试隔离 | `scripts/check_layers.py`、C-LAYER、C-TEST |

后续评审见 [用户 ABI](ABI-REVIEW.md) 和 [2026-12-24 复审](REVIEW-2026-12-24.md)。用 `git show 915e560:docs/REVIEW.md` 查原始问题编号、复现步骤和修复记录。
