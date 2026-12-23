# SnakeOS-rs 开发记录（逐提交日志）

> 本文件保存原 `docs/ROADMAP.md` 中的逐提交排查与修复记录；路线图与阶段计划见 [`ROADMAP.md`](ROADMAP.md)。

### 真机输入排查与启动屏幕控制台（`2164e6d`，2026-12-22）
- 背景：用户反馈真机上鼠标键盘均无反应；并要求启动时在屏幕上打印类似 Linux tty 的内核日志。
- 屏幕控制台（`src/kernel/src/ui/console.rs`）：静态字符网格（最多 240×80，按分辨率选 8×16 或双倍字体），`kprint!/kprintln!/report!` 同时写串口与屏幕；`Gfx::new` 后 `console::attach()` 回放早期缓冲日志并实时追加/滚动（`Gfx::scroll_up` 移动 back buffer，每行 present 一次）；启动结束打印 `[console] press ENTER to start the demo (F1 in the demo shows this log)` 并停在日志界面，`wait_for_demo()` 轮询 PS/2 + xHCI（`drivers::poll()`）等待 Enter；demo 中 F1（或控制台可见时 Enter）切换日志/画面（`KernelHost` 用 `NullCanvas` 丢弃 demo 绘制）；`input::Key` 新增 `Enter`/`F1`（PS/2 set-1 0x1C/0x3B、HID usage 0x28/0x3A）；`run-qemu.py` 在 `kernel.ready=1` 后通过 monitor 发送 `sendkey ret`，并新增 `--console` 让启动日志停留在屏幕上。
- 真机输入修复（`drivers/xhci.rs`）：① 启动前扫描 xHCI 扩展能力链（HCCPARAMS1.xECP）找 Legacy Support（ID 1），按 USBLEGSUP 置 OS_OWNED、等 BIOS_OWNED 清 0（1 s 超时强清），并关闭 SMI/清事件位，报告 `xhci.legacy=handover|forced|owned|absent`；② 读取 HCSPARAMS2 的 Max Scratchpad Buffers（bits 31:27 低 5 位 + 25:21 高 5 位），分配 scratchpad 页与数组、写入 DCBAA[0]，报告 `xhci.scratchpads`（QEMU 为 0，真机通常 >0）；③ MSI-X/MSI 编程失败时不再致命，降级为轮询模式（`xhci.irq=poll`）继续枚举/输入；④ PS/2 `input::init` 检测 8042 缺失（状态口 0xFF）并显式发 0xAE 启用键盘接口。
- 验证：selftest/生产 kernel 0 警告；`check.ps1` 14 链路 + 2 ACPI 全 PASS（`xhci.irq=poll` 断言更新，新增 `xhci.legacy`/`xhci.scratchpads` 断言；selftest 启动因逐行 present 约 7 s）；`--console` 截图确认 1280×1024 屏幕显示完整启动日志；生产 ISO 重新生成到 `build/SnakeOS.iso`。
- 已知限制（真机待确认）：不支持 USB Hub 下游设备（键鼠需直插根端口）；USB3 协议端口 warm reset 未实现；通用 HID 键盘（非 boot 协议）未支持；xHCI 初始化失败仍会 fatal（现在错误会显示在屏幕上）。

### 真机双 xHCI 控制器 + PS/2 扫描使能（`e85a769`，2026-12-22）
- 背景：用户用 Rufus 把 `build/SnakeOS.iso` 写入 U 盘后在真机（AMD 平台）启动，照片显示 `[xhci] 05:00.3 1022:15b6 xHCI 1.32 ... ports 4 (0 connected)`、`xhci.connected=0`、`usb.devices=0`，键鼠均无反应。
- 根因：AMD 笔记本/台式机通常有两个 xHCI 控制器（USB3 控制器 + USB2 控制器，后者挂键盘/鼠标）；旧驱动 `find_controller()` 只取第一个绑定的控制器，只初始化了 4 端口的 USB3 控制器，故 `connected=0`。另外 PS/2 初始化只发了 `0xAE` 启用接口，没有发 `0xF4` 启用键盘扫描，固件把扫描使能位清零时收不到任何扫描码。
- 改动（`src/kernel/src/drivers/xhci.rs`）：`CONTROLLER: SpinLock<Option<Controller>>` → `CONTROLLERS: SpinLock<Vec<Controller>>`（最多 `MAX_CONTROLLERS=4` 个）；`OP_BASE`/`IR0_BASE` 改为定长数组，`isr()` 遍历所有控制器并确认 `USBSTS.EINT`/`IMAN`；`find_controller()` → `find_controllers()` 收集全部绑定 xhci 的 PCI 功能；`init()` 拆成 `init()`（逐个 `bring_up()`、聚合报告键）+ `bring_up_inner(t, ci)`；`send_command/send_command_ep/wait_transfer/control_in/control_no_data/enable_slot/configure_endpoint/setup_hid_endpoint/recover_hid_endpoint/address_device/update_ep0_mps/enumerate_device/enumerate_ports` 全部带 `ci: usize`，`HidEndpoint` 增加 `ctrl` 字段；单个控制器初始化失败只打印 `[xhci] ... init failed` 不 fatal，其余继续；`power_ports` 后新增最多 200 ms 的 `CCS` 连接等待（真机 USB2 端口上电后需要时间断言 CCS）；新增报告键 `xhci.controllers`（QEMU 为 1，双控制器为 2），`xhci.connected`/`usb.*` 计数跨控制器求和，能力键取第一个控制器。
- 改动（`src/kernel/src/ui/input.rs`）：新增 `kbd_command(cmd)`，`input::init` 在 `0xAE` 后发送 `0xF4` 并检查 ACK，日志带 `scan-enable ack 0/1`，新增报告键 `input.ps2_kbd`（禁用/无 8042 路径为 0）。
- 脚本：`check.ps1` 新增 `xhci.controllers=1` 与 `input.ps2_kbd=1`（`--no-ps2` 链路为 0）断言。
- 验证：selftest/生产 kernel + loader 均 0 警告；QEMU `--usb-kbd --usb-mouse --keys` 键鼠正常、`xhci.controllers=1`、`input.ps2_kbd=1`；`check.ps1` 14 链路 + 2 ACPI 全 PASS（像素差 7799/7935/7926/7922/7916/7925/7933/7892/7958/7853/7966/7860/7953/7937，USB 鼠标差 8396/8432）；`make-iso.ps1` 重新生成生产 ISO `build/SnakeOS.iso`（5,971,968 B，SHA-256 `cf4fb0d39dfe6fc27ec4a229f4b5e8801d729362663e1bafab5dd769ca246c5e`）。
- 已知限制：仍不支持 USB Hub 下游设备与通用 HID 键盘（非 boot 协议）；真机双控制器路径待在用户机器上复测确认。

### 通用/复合 HID report-ID 映射、端点恢复修复与 PS/2 诊断（`c599adb`，2026-12-22）
- 背景：用户第二轮真机日志照片（AMD 平台，外接键盘 `VID_3837&PID_2020`/`418C` 可输入，但内置 PS/2 键盘、触控板、真正外接鼠标均不可用）。日志：`[xhci] port 1 connect (high speed)`、`[usb] dev 1 3277:0096 bcdUSB 0x0201 class ef:02:01`、`[usb] enumerated 1 device(s), 0 HID boot interface(s)`；`xhci.controllers=3 connected=3 slots=64`；`usb.devices=4 usb.hid=2 usb.kbd=2 usb.mouse=0 usb.mouse_ready=0`；`[usb] HID ep slot 1 dci 7 reset completion code 19`、`reset failed: xhci: Set TR Dequeue Pointer command failed`。
- 根因与修复：
  1. **xHCI 命令 TRB 类型写反**：原 `TRB_RESET_ENDPOINT = 15` 缺 Stop Endpoint，规范 Table 6-91 实为 Reset Endpoint = 14、Stop Endpoint = 15、Set TR Dequeue Pointer = 16。发 15 实际执行 Stop Endpoint 导致 `completion code 19 (Context State Error)`。现 `recover_hid_endpoint`：Reset Endpoint(14) 失败打印 code 后发 Stop Endpoint(15)（容忍 code 19），再 Set TR Dequeue Pointer(16)。
  2. **通用/复合 HID 报告映射**（`src/kernel/src/ui/input.rs`）：`HidReportMap::parse` 完整重写，支持 Report ID 分区（最多 `HID_MAX_REPORTS = 8` 个报告，每 ID 独立 `ReportBuild`），同时解析键盘数组（Usage Page 0x07、Input Array、8-bit）与指针（X/Y/buttons），生成 `HidReportLayout::{Keyboard(HidKeyboardLayout), Pointer(HidPointerLayout)}`；新增 `HidMapDecoder`（按 report ID 分发，`feed(report, out) -> (usize, Option<InputEvent>)`），`max_report_len()` 含 ID 字节、`uses_report_ids()`。`HidPointerLayout` 加 `report_id`。
  3. **boot 键盘接口上的指针集合**（`src/kernel/src/drivers/xhci.rs`）：外接键盘是复合设备（boot 键盘接口 + 宏键鼠标集合，鼠标集合仅在 report protocol 下上报）。`HidSetup::{BootKeyboard, BootMouse, Map { map, boot_iface }}`：boot 键盘接口若 report map 含 pointer 集合则发 `SET_PROTOCOL` wValue=1（新增 `hid_class_setup_value(request, value, interface)`），用 `HidSetup::Map { boot_iface: true }` + `HidMapDecoder` 解码，日志 `[usb] HID boot keyboard iface ... also has pointer collection: report protocol`；通用 HID 接口读 report descriptor 解析 map，按键盘/指针配置；`HidInterface`/`HidEndpoint` 增 `kbd`/`mouse` 标志与 `has_keyboard()/has_mouse()`，`ready_summary()` 供启动屏 `[input] ready` 行。
  4. **报告槽扩到 64 字节**：`HID_REPORT_SLOT = 64`；`HidEndpoint.trb_len = hid_trb_len(mps, max_report_len)` = ceil(need/mps)*mps 且 ≤64（单 TRB 多包，短包结束）；16 TRB × 64 B = 1 KiB 一页。
  5. **PS/2 加固与诊断**：`init` 重置诊断静态量；命令字节写入后读回校验（最多 3 次重试）；`0xAE` + `kbd_command(0xF4)` 失败时回退 `0xF6`；不再依赖 0x20 应答才发 0xAE/0xF4；`kbd_command`/`mouse_command` 遇 `0xFE`(resend) 重试 3 次；记录 `PS2_IRQ_OK/PS2_KBD_ACK/PS2_MOUSE_OK/PS2_IRQ_HITS/PS2_FIRST_BYTE`，新增 `ps2_status()`/`ps2_irq_hits()`/`ps2_first_byte()`；启动屏 `[input] ready: PS/2 irq {} scan-ack {} mouse {}; USB endpoints {} (keyboard {}, mouse {})`，`wait_for_demo()` 中 IRQ1 首次收到字节打印 `[input] PS/2 IRQ1 active: {} byte(s), first scancode {:#04x}`。
- 验证：selftest/生产 kernel 0 警告；`input::selftest` 新增复合 report-ID 键盘+鼠标描述符（111 B）与通用键盘描述符（45 B）解码断言；`xhci::selftest` 断言 `SET_PROTOCOL` 控制请求字节；`check.ps1` 14 链路 + 2 ACPI 全 PASS（usb-apic 鼠标像素差 8383、usb-legacy 8310，其余 7847–8012）；QEMU `--usb-kbd --usb-mouse --keys --no-ps2` 键鼠正常、`input.selftest=ok`；`make-iso.ps1` 重新生成生产 ISO `build/SnakeOS.iso`（5,971,968 B，SHA-256 `34cd1e2078f4e3b758445f69820515c3293e8f48d69e8505f58cc85a4a9a4643`）。
- 已知限制：触控板 `HID\ASCP1200`（ASUS Precision Touchpad）为 HID over I2C（HIDI2C），内核无 I2C 控制器驱动，暂不支持；`3277:0096`（class ef:02:01）为无 HID 接口的复合设备，不产生键鼠事件属正常；内置 PS/2 键盘若仍不可用，需看新启动屏 `[kernel] input: PS/2 ...`、`[input] ready`、`input.ps2_*` 行与按键后是否出现 `[input] PS/2 IRQ1 active`。

### 真机输入诊断强化：PS/2 轮询回退、HID 原始报告采样、控制台鼠标指针（`8176801`，2026-12-22）
- 背景：用户用 `c599adb` 的 ISO 复测（照片 `build/machine_test/1.jpg`、`2.jpg`）：外接键盘可用，`usb.kbd=1 usb.mouse=1 usb.kbd_ep=0x81 usb.mouse_ep=0x83 usb.mouse_mps=64 usb.mouse_ready=1`（鼠标集合已识别并配置），`[input] ready: PS/2 irq 1 scan-ack 1 mouse 0; USB endpoints 2 (keyboard 1, mouse 1)`；但内置 PS/2 键盘、触控板、鼠标（宏/外接）仍不可用，且照片中未见 `[input] PS/2 IRQ1 active` 与端点恢复错误。
- 改动：
  1. **PS/2 轮询回退与诊断**（`ui/input.rs`）：`on_irq` 的字节解码抽成 `feed_keyboard_byte`；新增 `poll_ps2()`（在 `irq_save` 临界区内检查 8042 状态口 OBF，非 AUX 字节按键盘解码并计入 `PS2_POLL_HITS/PS2_POLL_FIRST`，AUX 字节交鼠标解码），`wait_for_demo()` 与 `demo_host::pop_event()` 每轮调用——即使 IRQ1 未送达也能读出扫描码并区分“无 IRQ”与“键盘完全无数据”；记录 8042 命令字节读/写/读回（`PS2_CMD_BEFORE/WANT/AFTER`、`ps2_cmd_debug()`、`ps2_port_status()`）。
  2. **启动屏常驻诊断**（`main.rs`）：`[input] ps2: 8042 status .., cmd .. -> .. -> readback .. (ok|mismatch), ISA IRQ1 -> GSI.. flags .., x2apic .. lapic id ..`；`xhci::dump_input()` 每个端点一行 `[input] usb #.. slot .. iface .. ep .. dci .. mps .. trb .. boot-kbd|boot-mouse|map kbd .. mouse .. map N report(s) ids .. max .. B kbd .. ptr .. reports .. ptr_reports .. errors ..`；等待循环中首次轮询到 PS/2 字节打印 `[input] PS/2 data via polling (IRQ1 not delivered): N byte(s), first scancode 0x..`，首次鼠标/绝对指针事件打印 `[input] mouse: dx .. dy .. buttons .. (src)` / `[input] pointer: x .. y .. ...`。
  3. **HID 原始报告采样**（`drivers/xhci.rs`）：`HidEndpoint` 记录每端点最多 3 个样本（Map 端点优先指针集合报告，另保留首报），`ptr_reports` 计数；`dump_new_samples()` 在等待循环中打印 `[usb] ep slot .. dci .. report sample #N (L B): xx xx ..`，用于判断鼠标端点是否收到报告以及报告内容；`HidMapDecoder::summary()`/`is_pointer_report()` 与 selftest 断言。
  4. **控制台软件鼠标指针**（`ui/console.rs`）：11×18 白色箭头叠加在字符网格上（`pointer_move(dx,dy)`、`pointer_abs(x,y,x_max,y_max)`，首次居中，按 scale 缩放），写日志前擦除旧位置并按网格重绘被覆盖字符，`render_full()`/`write_str()` 重绘后一起 present；这样不进入 demo 也能在启动屏验证鼠标移动。
  5. **复合设备端点上下文**（`drivers/xhci.rs`）：`configure_endpoint()` 的 Slot Context `Context Entries` 取该设备已配置端点与新端点的最大 DCI（`write_ep_input_context(..., context_entries)`），避免复合 HID 设备后配置的低 DCI 接口截断高 DCI 端点。
  6. **x2APIC LAPIC ID 修复**（`arch/apic.rs`）：x2APIC 模式下 `REG_ID`（MSR 0x802）返回低 32 位完整 ID，旧代码一律 `>> 24` 会使 x2APIC ID 变成 0，导致 IOAPIC/MSI 目标错误；现按模式分别取 `raw as u8` / `raw >> 24`，新增 `x2apic_enabled()`。
- 验证：selftest/生产 kernel 0 警告；`check.ps1` 14 链路 + 2 ACPI 全 PASS（像素差 7795–7992，USB 鼠标 8471/8517）；QEMU `--console --usb-mouse --no-ps2 --mouse` 解码 `[input] mouse: dx 40 dy 25 buttons 0 (usb)`、采样 `00 28 19 00`、截图可见控制台白色箭头移动；`make-iso.ps1` 重新生成生产 ISO `build/SnakeOS.iso`（5,971,968 B，KERNEL.ELF 543,032 B，SHA-256 `8279f92ee1a9e1912bd02545b7e644785d449336570a2823088e5e354c273dff`）。
- 注意：`run-qemu.py --iso`（含 `check.ps1` 的 ISO 链路）会用当前 `build/target/.../snake-kernel` 重新打包 `build/SnakeOS.iso`；跑完 selftest 回归后必须重新执行 `make-iso.ps1`，否则交付的 ISO 是 selftest 内核。
- 待真机确认：用新 ISO 复测并拍启动屏底部 `[input] ps2:`、`[input] usb ...` 行，按内置键盘看是否出现 `[input] PS/2 IRQ1 active` 或 `[input] PS/2 data via polling`，移动鼠标看 `[input] mouse:` 与 `[usb] ep slot .. report sample`，并确认控制台箭头是否移动。

### 真机 USB HID 诊断增强：设备/配置/报告映射/描述符全量打印（`c0448e1`，2026-12-22）
- 背景：用户第四轮真机照片（`build/machine_test/04b13837*.jpg` 等 4 张）：内置 PS/2 键盘经轮询回退可用（`[input] PS/2 data via polling (IRQ1 not delivered): 1 byte(s), first scancode 0x1c`），外接键盘可用；鼠标仍不可用。`[input] usb #1 slot 1 iface 2 ep 0x83 dci 7 mps 64 trb 64 map kbd 0 mouse 1 map 1 report(s) ids 1 max 8 B kbd 0 ptr 1 reports 1 ptr_reports 0 errors 0`；采样 `[usb] ep slot 1 dci 7 report sample #1 (12 B): 01 00 00 00 00 00 00 00 00 00 00 00`（旧版采样缓冲只有 12 字节，实际传输长度未知；且 `ptr_reports=0` 与“ID 1 是指针报告”矛盾，说明收到的报告未按指针匹配）。用户说明鼠标在 UEFI 菜单中可用（固件驱动正常），需要看完整配置描述符、报告映射布局与原始报告描述符才能定位是描述符截断/解析不全、指针在别的 report ID 还是需要额外初始化。
- 改动（`src/kernel/src/drivers/xhci.rs`）：
  1. `UsbDevice` 记录 `vendor/product/class/subclass/protocol/cfg_desc`；`HidEndpoint` 保存 `desc_buf[512]`（报告描述符，`REPORT_DESC_MAX` 256→512）、`desc_declared`（HID 描述符声明的长度）、`samples[[u8;16];6]`、`sample_actual[6]`（实际传输长度，采样缓冲截断到 16 B）。
  2. `dump_input()` 输出：`[input] usb dev #ctrl slot vid:pid cc:ss:pp | if N(cc:ss:pp) ep0x..(i3,mps ..) ...`（配置描述符摘要）；`[input] usb #..` 行新增 `desc 读取/声明 B`；`[input] usb map iface .. ep .. report N: ptr id .. body ..b (.. B total) btn@.. X .. Y ..`；`[input] usb desc iface .. ep .. @off: <24 字节 hex>` 全量报告描述符。
  3. `dump_new_samples()`：`[usb] ep slot .. dci .. sample #n/total (actual N B, shown M B, reports R, ptr P) : hex`；Map 端点采样策略改为“指针报告 / 首报 / 与已采样内容不同”，避免指针计数异常时漏掉后续移动报告；`HidEndpoint::already_sampled()`。
  4. `HidMapDecoder::map_len()/map_get()`（`ui/input.rs`）供布局打印；`demo_host::pop_event()` 在 demo 中也调用 `dump_new_samples()`。
- 验证：生产/selftest kernel 0 警告；`check.ps1` 14 链路 + 2 ACPI 全 PASS（像素差 7585–8007，USB 鼠标 8361/8369）；QEMU `--console --usb-kbd --usb-mouse --no-ps2 --keys --mouse` 输出 `[input] usb dev #0 slot 1 0627:0001 00:00:00 | if 0(03:01:01) ep0x81(i3,mps 8)`、`desc 63/63 B`、`sample #1/1 (actual 4 B, shown 4 B, reports 1, ptr 1) : 00 28 19 00`；`make-iso.ps1` 重新生成生产 ISO `build/SnakeOS.iso`（5,971,968 B，KERNEL.ELF 553,232 B，SHA-256 `22cab4b6b9e739a86ef98f28c532946828863a55f1abc29ce5306814fa5fdb97`，ISO 内无 `input.selftest`）。
- 待真机确认：用新 ISO 复测，拍启动屏 `[input] usb dev ...`、`[input] usb #.. desc ../.. B`、`[input] usb map iface 2 ...`、`[input] usb desc iface 2 ...`（多行 hex），移动鼠标（以及在 UEFI 里可用的那只鼠标）后看 `[usb] ep slot .. dci 7 sample #.. (actual .. B, reports .., ptr ..)` 行；若报告 ID 不是 1 或描述符长度超过声明值，将按新数据修正解析/配置。

### 真机 USB HID 诊断增强（二）：设备名、报告 ID 计数、跳过接口描述符转储（`442a9d2`，2026-12-22）
- 背景：用户第五轮真机照片（`build/machine_test/r5/photo.jpg`）：外接键盘（MCHOSE 2.4G 无线三模键盘 K99 V3 的 2.4G 接收器，`3837:2020`）与内置 PS/2 键盘可用，鼠标仍无反应。日志显示 `3837:2020` 是复合设备：iface 0（03:01:01，boot 键盘，ep0x81，62 B 描述符）已配置；iface 1（03:00:00，通用 HID，ep0x82 IN mps 64 + ep0x04 OUT mps 64）**被跳过**；iface 2（03:01:01，ep0x83，175 B 描述符）解析出 `report 0: ptr id 2`（btn@0x5、X/Y 16b rel），但 `[input] usb ids` 只有 `1:1`（设备只发过 ID 1 键盘报告，从未发过 ID 2 指针报告）。用户说明没有外接真实鼠标，用的是键盘的宏/鼠标功能；Windows 截图显示系统里挂过 `MCHOSE 2.4G Wireless`、`MCHOSE K99 V3`、`MCHOSE G3 V2` 等 HID 设备。
- 改动（`src/kernel/src/drivers/xhci.rs`、`src/kernel/src/ui/input.rs`）：
  1. **设备名**：新增 `read_usb_string(ci, slot_id, index)`（GET_DESCRIPTOR type 0x03，langid 0x0409，最多 128 B，非 ASCII 记 `?`）；`UsbDevice` 增 `manufacturer`/`product_name`，`[usb] dev ...` 与 `[input] usb dev ...` 行追加引号产品名（如 `"MCHOSE 2.4G Wireless"`）。
  2. **报告 ID 计数**：`HidEndpoint` 增 `id_counts: [u32; 16]`，`on_hid_transfer` 的 `HidDecoder::Map` 分支按 `map.uses_report_ids()` 取 `buf[0]` 或 0 计数；`dump_input()` 每端点输出 `[input] usb ids iface .. ep .. (id:reports): 1:12 2:0`（无报告为 `none`）；`HidMapDecoder::uses_report_ids()` 暴露给 xhci。
  3. **跳过接口诊断**：新增 `SkippedHid`/`Controller.skipped_hid` 与 `record_skipped(ci, info, desc, reason)`；通用 HID 接口无键盘/指针集合、report map 超出 64 B 槽、描述符读取失败、端点 setup 失败时记录原因与已读到的报告描述符；`dump_input()` 末尾输出 `[input] usb skip #.. slot .. iface .. ep .. mps .. int .. desc ../.. B: <reason>` 与 `[input] usb skip desc iface .. ep .. @off: <24 B hex>`。
  4. 端点行新增 `int <interval>`（中断端点 bInterval）。
- 验证：生产 kernel 0 警告；`check.ps1` 14 链路 + 2 ACPI 全 PASS（`result: PASS`，像素差 7781–8044，USB 鼠标 8489/8333）；QEMU `--console --usb-kbd --usb-mouse --no-ps2 --keys --mouse` 输出 `[input] usb dev #0 slot 1 0627:0001 00:00:00 "QEMU USB Keyboard"`、`[input] usb ids iface 0 ep 0x81 (id:reports): none`；`make-iso.ps1` 重新生成生产 ISO `build/SnakeOS.iso`（5,971,968 B，KERNEL.ELF 554,704 B，SHA-256 `3cfbd9a42138fd0f4add3a2bf3a68846bdfd03b5aaec243051b4ee49eee7877b`，ISO 内无 `input.selftest`）。
- 待真机确认：用新 ISO 复测，拍 `[input] usb dev ... "MCHOSE 2.4G Wireless"`、`[input] usb skip ...` 与 `[input] usb skip desc iface 1 ...`（iface 1 的报告描述符）、`[input] usb ids iface 2 ep 0x83 ...`；并尝试按键盘的鼠标模式/宏键后再移动，看 `ids` 是否出现 `2:N` 与 `ptr_reports` 增长。若 iface 1 是鼠标集合则扩展解析/配置该接口；若鼠标只在 iface 2 的 report ID 2 上，则确认设备切换键并在解析上支持。

### xHCI USB 2.0 Hub 枚举（Route String / TT / Hub 类请求）（`ff104fc`，2026-12-22）
- 背景：用户第六轮真机照片（`034d87f1efbf432b76c3513550ee7a2a.jpg`）+ Windows 设备树截图：换了一只鼠标仍无效，UEFI 菜单里鼠标可用且灯亮，进内核后灯灭。内核日志（`442a9d2`）显示控制器 #1：slot 1 `3837:2020 "MCHOSE K99 V3"`（复合设备；iface 2 指针 report ID 2 从未上报）、slot 2 `05e3:0610 09:00:02 "USB2.1 Hub"`（HS multi-TT Hub）、slot 3 `05e3:0625 09:00:03 "USB3.2 Hub"`（SS Hub）；控制器 #2：slot 1 `3277:0096 "ASUS FHD webcam"`；`usb.configured=2`、`usb.mouse=1` 其实只是键盘的指针集合。Windows 设备树截图显示：根端口 1 = K99 V3；根端口 2 = GenesysLogic USB 2.1 Hub（端口 1 = `MCHOSE G3 V2` HID-compliant mouse，端口 2 = `MCHOSE G3 V2` 复合设备含 HID 键盘+鼠标，端口 3 = Realtek 蓝牙）；根端口 4 = GenesysLogic USB 3.2 Hub（端口 1 = Kingston DataTraveler 启动 U 盘）。真正鼠标都在 USB 2.1 Hub 下游；旧内核只枚举根端口设备，Hub 仅作为“设备”记录，不读 Hub 描述符、不给端口上电/复位、不枚举下游——UEFI 固件自带 Hub 驱动所以菜单里能用，进内核后下游端口不再被驱动，鼠标不工作且灯灭。
- 改动（`src/kernel/src/drivers/xhci.rs`、`scripts/check.ps1`）：
  1. **`DevPath`**：`{ root_port, route, hub_slot, hub_port, parent_hs, multi_tt, level }` 取代 `port_num`；`DevPath::root(port)`（level 1）与 `child(hub_slot, port, parent_hs, multi_tt)`（`route = route | port << 4*(level-1)`，level+1，root_port 继承）。`slot_dwords()` 统一打包 Slot Context：dword0 = route[19:0] | speed[23:20] | MTT bit25 | Hub bit26 | Context Entries[31:27]；dword1 = 根端口号[23:16] | Hub 端口数[31:24]；dword2 = TT Hub Slot ID[7:0] | TT Port[15:8]（仅挂在 HS Hub 下的 FS/LS 设备：`hub_slot != 0 && parent_hs && speed <= 2`）。
  2. **Hub 枚举 `enumerate_hub()`**：`enumerate_device()` 读完配置描述符后，若设备类为 0x09 或配置里有 Hub 接口（`cfg_has_hub_interface`）转入；GET_DESCRIPTOR(type 0x29) 读 Hub 描述符（`bNbrPorts`/`wHubCharacteristics`/`bPwrOn2PwrGood`）；SET_CONFIGURATION；`configure_hub_slot()` 发 Configure Endpoint 把 Slot Context 标为 Hub 并写入端口数；有电源开关（`chars & 0x3 != 2`）时逐端口 SetPortFeature(PORT_POWER) 并按 `bPwrOn2PwrGood × 2 + 20 ms` 等待；逐端口 ClearPortFeature(C_PORT_CONNECTION) → GetPortStatus → 无连接跳过 → ClearPortFeature(C_PORT_RESET) → SetPortFeature(PORT_RESET) → 轮询等 C_PORT_RESET（`device::wait_until` 500 ms）→ ClearPortFeature(C_PORT_RESET) → 读状态，检查 PORT_ENABLE 与 LOW_SPEED/HIGH_SPEED 位得到子设备速度 → 递归 `enumerate_device(child)`（`MAX_HUB_DEPTH = 3`）。SuperSpeed Hub（`speed != 3 && speed != 1`）端口状态布局不同，下游端口跳过并打印 `[usb] hub slot ..: downstream ports skipped ...`。
  3. **Hub 类请求**：`hub_port_status_setup(port)` = `[0xA3,0,0,0,port,0,4,0]`；`hub_port_feature_setup(set, port, feature)` = `[0x23, 0x03|0x01, feat_lo, feat_hi, port, 0, 0, 0]`；常量 `HUB_CLASS/DESC_HUB/HUB_FEAT_RESET=4/HUB_FEAT_POWER=8/HUB_FEAT_C_CONNECTION=16/HUB_FEAT_C_RESET=20`、`HUB_PORT_CONNECTION/ENABLE/LOW_SPEED/HIGH_SPEED`、`HUB_C_RESET`。
  4. **诊断**：`UsbDevice` 增 `is_hub`/`hub_ports`、`HubDiag`；`dump_input()` 输出 `[input] xhci #n ports N: p1=CP/s4/p0 p2=--- ...`（PORTSC 连接/上电/速度/PLS）、`[input] usb dev #ctrl slot vid:pid cc:ss:pp "name" via hub slot:port | ...`、`[input] usb hub #ctrl slot N port(s): p1 en/full->slot 2 ...`；枚举过程打印 `[usb] hub slot ..: N port(s), char 0x...., power-on .. ms, high-speed multi-TT`、`[usb] hub slot .. port .. connect (full speed, route 0x1)`、失败时 `reset request failed`/`reset failed (status .. change ..)`/`enumerate failed: ..`。
  5. **回归**：`check.ps1` 新增 `usb-hub` 模式（`usb-kbd` 根端口 2、`usb-hub` 端口 1、`usb-mouse` 挂 `port=1.1`，PS/2 禁用，APIC-only），断言 `xhci.connected==2 && usb.devices==3 && usb.hid==2 && usb.kbd==1 && usb.mouse==1`、`usb.kbd_ep/mps` 与 `usb.mouse_ep/mps`、`usb.configured==2`、`usb.kbd_ready/mouse_ready==1`、`usb.ep_trbs==32`，并校验鼠标事件与屏幕像素差。
- 验证：selftest/生产 kernel 0 警告；`xhci::selftest` 新增根端口/HS Hub 子设备（multi-TT）/FS Hub 子设备/Hub Slot Context 打包与 Hub 类请求包字节断言；`check.ps1 -Timeout 45` **15 链路 + 2 ACPI（共 17 条）全 PASS**（`usb-hub PASS (pixels changed: 7897, mouse: 8339)`；其余像素差 7495–8030，usb-apic 8457、usb-legacy 8461）；`make-iso.ps1` 重新生成生产 ISO `build/SnakeOS.iso`（5,971,968 B，KERNEL.ELF 564,408 B，SHA-256 `cb9fea97368697e202ced1f8788fc1b2c4314d3c739bcdf575041e01f6f4d627`，ISO 内无 `input.selftest`）。
- 已知限制：SuperSpeed Hub 下游端口（本机 USB 3.2 Hub 端口 1 的 Kingston 启动 U 盘）不枚举——内核尚无 USB 大容量存储驱动，启动镜像由 loader 读入；触控板 HIDI2C 仍无驱动；Hub 链路最深 3 级。
- 待真机确认：用新 ISO 复测，拍 `[input] xhci #1 ports ...`、`[usb] hub slot 2: ... port(s), char 0x...., power-on .. ms, high-speed multi-TT`、`[usb] hub slot 2 port 1 connect (full speed, route 0x1)`、`[input] usb hub #1 slot 2 ...: p1 en/full->slot .. p2 en/full->slot ..`、`[input] usb dev #1 slot .. 3837:xxxx 03:01:02 "MCHOSE G3 V2" via hub 2:1 | if ...`、`[input] usb ids iface .. ep .. (id:reports): ...`，以及 `[input] ready ... USB endpoints .. (keyboard .., mouse ..)` 与 `[report] usb.mouse_ready=..`；移动鼠标看 `[usb] ep slot .. dci .. sample #..` 与 `[input] mouse: dx .. dy .. (usb)` 是否出现。

### 依赖方向修正：输入核心迁出 `ui/` + 分层守卫（`f4e41cf`，2026-12-22）
- 背景：代码审查发现 `drivers/xhci.rs` 与 `arch/interrupts.rs` 都 `use crate::ui::input`，下层（arch/drivers）反向依赖 UI 层；输入子系统（事件类型、事件环、PS/2、HID 报告解码）不是 UI，而是驱动投递、UI 消费的输入核心。
- 改动：`git mv ui/input.rs input/mod.rs`（顶层 `input` 模块，只依赖 `arch::cpu` 的端口 I/O）；`main.rs` 声明 `mod input` 并去掉 `use ui::input`；`ui/mod.rs` 不再导出 `input`；`arch/interrupts.rs`、`drivers/xhci.rs`、`ui/demo_host.rs`、`main.rs` 改用 `crate::input`。`check.ps1` 新增 layering guard：构建前扫描 `arch|drivers|fs|mm|task|input` 不得出现 `crate::ui`，`input/` 不得出现 `crate::drivers`，违反直接 FAIL；`docs/DESIGN.md` 新增“模块依赖方向（单向 DAG）”一节，并把 `xhci.rs` 分层拆分记为已知债务。
- 验证：依赖图现为 `input -> arch`、`arch -> {input, mm, task}`、`drivers -> {arch, fs, input, mm, task}`、`ui -> 全部`；selftest/生产 kernel 0 警告；`check.ps1 -Timeout 45` 输出 `layering ok`，15 链路 + 2 ACPI 全 PASS（`usb-hub PASS, mouse: 8395`）；`make-iso.ps1` 重新生成生产 ISO `build/SnakeOS.iso`（5,971,968 B，KERNEL.ELF 564,280 B，SHA-256 `e93a7d66ead9e3127f263749e510ce627bd4b0545044f990d000e6cb85130a90`，ISO 内无 `input.selftest`）。

### 文档同步：DESIGN v0.2.1 / REVIEW / README / ROADMAP（2026-12-22）
- 背景：`docs/DESIGN.md` 重写为 v0.2 规范、`docs/REVIEW.md` 更新为基线 `f4e41cf` 的评审后，两份文档之间及与代码现状存在引用与统计漂移；`README.md` 仍是旧实现描述；`docs/` 尚未入库。
- 改动：
  1. `docs/DESIGN.md` v0.2.1：修正 C-TEST-3 可强制选择范围（仅 `irq_mode`/`ps2_mode` 可经 `BootConfig` 强制，其余后端由固件/设备存在决定）、C-TEST-2 状态改为部分强制（诊断接口与 `edu` 仍在产品路径，P0-2）、C-DEV-1 债务链接改为 P2-1、C-IN-1 类型名 `AbsPointerEvent`、C-LAYER-1 `serial.rs` 与守卫扫描范围（六目录、不扫 `serial.rs`/`main.rs`、宏与花括号导入盲区）、C-MEM-4 “CPU 支持时启用 SMEP/SMAP”；§4 补充自测门控说明；§6 补充未映射结构债（P0-3/P0-4/P2-5/P2-6/P3-*）。
  2. `docs/REVIEW.md`：规模口径改为“内核 40 个 `.rs`、整个 `src/` 49 个”；修正 P0-1/P0-4/P1-6/P1-9 对 DESIGN 的过期行号引用；P0-1 补充 `mm→drivers` 在生产构建也存在（`dma::selftest` 无 `cfg` 门控）；统计口径改为 15 条 QEMU 链路 + 2 条 ACPI 动作、`kprintln!/kprint!` 242 处、`let _`/`unwrap_or` 94 处、局部 `allow(dead_code)` 26 处；P1-10 标记为已随文档同步修复（保留基线记录）。
  3. `README.md`：按当前实现重写——高半区内核与 `entry.rs` 引导页表、抢占式线程/同步/定时器双后端、PCI/设备模型与 NVMe/AHCI/xHCI（含 USB Hub、HID 报告描述符）、统一输入核心、块/分区/VFS/FAT32/runtime 与生产只读策略、15 条 QEMU 链路 + 2 条 ACPI 动作、hybrid ISO（MBR+GPT+El Torito）布局、Boot ABI v4（`irq_mode`/`post_action`/`ps2_mode`）、已知边界与 REVIEW P0–P3 链接。
  4. `docs/ROADMAP.md`：头部“最近更新”与基线现状改为十五条 QEMU 链路（含 `usb-hub`）并去掉易变断言计数；目录约定补 `input/` 与 `ui/` 实际文件；待办里的 DESIGN v0.1 说明更新为 v0.2.1/REVIEW 已入库。
- 验证：四份 Markdown 均为 UTF-8；无代码改动（代码内容仍为 `f4e41cf`，仅文档入库）；`docs/` 与 `README.md` 随本次提交入库。

### P0-2 首批修复：写盘策略解耦 + 测试设施门控 + 诊断收敛（2026-12-22）
- 背景：REVIEW P0-2——`runtime::WRITE_ENABLED = cfg!(feature = "selftest")` 把真机只读安全策略绑在测试开关上；`edu` 无条件注册进生产内核；`ahci`/`nvme` 生产分支依赖 `cfg(not(selftest))` 输出 skipped；`main`/`demo_host` 直接调用 `xhci::dump_*` 与 `input::ps2_*`，demo 每帧锁 `CONTROLLERS` 找新样本；`xhci::init()` 无条件报 `xhci.selftest=ok`。
- 改动：
  1. `src/kernel/Cargo.toml` 新增独立特性 `disk-write`；`fs/runtime.rs` 的 `WRITE_ENABLED = cfg!(feature = "disk-write")`，`selftest` 单独打开时仍只读；`check.ps1` 内核构建改为 `--features selftest,disk-write`，`make-iso.ps1` 仍不带特性。
  2. `drivers/mod.rs`：`pub mod edu`、`edu::DRIVER` 注册与 `drivers::selftest()` 加 `#[cfg(feature = "selftest")]`；`xhci::selftest()`、`mm::dma::selftest()`、`runtime::selftest_api()` 同样加 `cfg(feature = "selftest")`（`mm→drivers` 的生产编译边随之消失）；`ahci`/`nvme` 删除 `cfg(not(selftest))` 的 skipped 报告分支。
  3. `drivers/xhci.rs`：`xhci.selftest=ok` 从 `init()` 移入 `selftest()`；`ready_summary`/`dump_input`/`dump_new_samples` 收为 `pub(crate)`；新增 `SAMPLE_PENDING` 原子门，`dump_new_samples()` 无新样本时一次原子交换即返回，不再每帧锁 `CONTROLLERS`。
  4. 新增顶层 `src/kernel/src/diag.rs`（只依赖 `arch`/`drivers`/`input`）：`boot_summary(acpi)` 打印 `[input] ready`、`[input] ps2: ...` 与 `xhci::dump_input()`；`poll()` 拉取新 HID 样本；`watch_ps2()` 输出 PS/2 IRQ/轮询首字节诊断。`main.rs` 与 `ui/demo_host.rs` 改调 `diag::*`；`input/mod.rs` 的 7 个 `ps2_*` accessor 收为 `pub(crate)`。
  5. 文档：`docs/DESIGN.md` 升 v0.2.2（C-FS-1 强制方式改为独立 `disk-write` feature；C-LAYER-1 依赖表加 `diag.rs` 行并更新消费层/守卫说明与环描述；§4、§6 同步）；`docs/REVIEW.md` P0-2 标“部分修复”并记录剩余项（crate 级 `allow(dead_code)` 移除后约 216 条 selftest-only 死代码告警、`diag` 与诊断计数器仍在生产构建）；`README.md` 同步目录树、构建特性与边界说明。
- 验证：
  - 三种特性组合编译 0 警告：`selftest,disk-write`、`selftest`（只读）、生产（无特性）。
  - `check.ps1 -Timeout 45`：15 条 QEMU 链路 + 2 条 ACPI 动作全部 PASS（像素差 7585/7674/7954/7911/7915/7900/7938/7821/7952/7797/7785/7859/7660/7802/7621；usb-apic/usb-legacy/usb-hub 鼠标差 8313/8256/8296）。
  - 生产构建复测（`make-iso.ps1` → `run-qemu.py --keys --irq legacy`）：`fs.runtime.mode=read-only`、`fs.runtime=none`，串口无 `input.selftest`/`xhci.selftest` 输出，ISO 内无 `input.selftest`；`build/SnakeOS.iso` 5,971,968 B，KERNEL.ELF 571,632 B，SHA-256 `01615c84539b4d920be9f39f92f59992dacf5e57d8b80ee39b16e9771477d4dc`。
- 剩余：P0-2 的 crate 级 `allow(dead_code)` 未移除；下一步 P0-1（独立 `log` 底座 + 加固 layering guard）。

### P0-1 修复：独立日志底座 + 中断注册 hook + 真实依赖图守卫（2026-12-22）
- 背景：REVIEW P0-1——模块图存在 `arch↔mm`、`arch↔task`、`arch↔input` 环（`mm→drivers` 仅 selftest）；`kprintln!`/`report!` 宏展开引用 `$crate::ui::console::ConsoleWriter`，所有层在编译期依赖 `ui` 而 layering guard 只 grep 字面量；`arch/interrupts.rs` 硬编码 timer/keyboard/mouse 路由并直接调用 `input`/`thread`。
- 改动：
  1. 新增顶层 `src/kernel/src/log.rs`（只依赖 core）：固定 sink 表（`register_sink`）、注入式临界区（`set_irq_guard`）、`write_fmt`/`write_line`/`report`；格式化片段在 IF=0 临界区内直接扇出到 sink，不分配不截断；无 sink 丢弃并计数（`dropped()`）。`main.rs` 在 `serial::init()` 后注册 `serial::sink` 与 `ui::console::sink`；`kprint!/kprintln!/report!` 只调 `$crate::log::*`；`serial.rs` 删除 `Serial`/`SerialGuard`，`ui/console.rs` 删除 `ConsoleWriter`。
  2. `arch/interrupts.rs` 只负责控制器/向量池/EOI：新增 `set_timer_hook`/`set_keyboard_handler`/`set_mouse_handler`/`set_preempt_hook`（冲突返回 `Error::conflict`）；`main.rs` 注册 timer hook（`task::time::advance_tick` + `thread::on_tick`）、PS/2 handler（`input::on_irq`/`on_mouse_irq`）与抢占点（`thread::preempt_point`），并在 `interrupts::init` 前调用 `input::init(ps2)`。PIT 与 LAPIC timer 编程、`TICK_HZ` 移入 `arch::interrupts`；`task::time` 重导出 `TICK_HZ`；`arch` 自持 `IrqLock`。ISR 未处理/意外向量不再打印，改计 `unhandled_irqs()`/`last_unhandled_vector()`，`interrupts::selftest` 报 `irq.unhandled`。
  3. `arch::paging::PageAlloc` trait（`allocate`/`allocate_aligned`/`deallocate`/`free_pages`）定义在 arch，`PhysAllocator` 在 `mm/mem.rs` 实现；`paging`/`vmem`/`acpi` 参数改为 `&mut dyn PageAlloc`，`arch` 不再引用 `mm`。`mm::dma::selftest()` 移除对 `drivers::edu::dma_selftest()` 的调用，改由 `drivers::selftest()` 调用并用新增的 `dma::pool_snapshot()` 校验页与缓冲平衡。
  4. 新增 `scripts/check_layers.py`：扫描内核全部 `.rs` 的 `crate::`/`$crate::`、`crate::{...}` 花括号导入、crate 根 `use mod::` 与 `macro_rules!` 体，按 DESIGN 依赖表白名单逐边校验（`drivers→fs` 仅 `fs::block`，宏仅 `$crate::log`）并做环检测；`check.ps1` 的 layering guard 改为调用该脚本（输出 `[layers] ok: 42 files, 13 modules, 38 edges, dependency table respected, graph is acyclic`）。
  5. 文档：`docs/DESIGN.md` 升 v0.2.3（C-LAYER-1 依赖表新增 `log.rs`/`error.rs`/`entry.rs`，C-LAYER-2/3/4 与 C-IRQ-1/C-IRQ-2 状态更新，§4、§6 同步）；`docs/REVIEW.md` P0-1 标“已修复”、P1-7 标“部分修复”、修复顺序更新；`README.md` 同步目录树、守卫说明与边界。
- 验证：
  - 四种特性组合编译 0 警告：`selftest,disk-write`、`selftest`（只读）、`disk-write`、生产（无特性）。
  - `check.ps1 -Timeout 45`：`[layers] ok`；15 条 QEMU 链路 + 2 条 ACPI 动作全部 PASS（像素差 7929/7923/7962/7871/7793/7935/7911/7881/7892/7902/7883/7841/7830/7976/7922；usb-apic/usb-legacy/usb-hub 鼠标差 8357/8357/8240）。
  - 生产构建复测（`make-iso.ps1` → `run-qemu.py --bios --keys --irq legacy`）：`fs.runtime.mode=read-only`、`fs.runtime=none`，无 selftest 报告键，方向键事件正常解码；`build/SnakeOS.iso` 5,971,968 B（SHA-256 `3c1a2c2699ce57aa23a554e26c0a375f5fc825b88cf56b719788457ceb2bdff4`），KERNEL.ELF 543,184 B（SHA-256 `6e6ecda8f48e42d3dd5fc654b31bfba92a497a04c8253172f99c367c23ccf701`）。
- 剩余：`arch/cpu.rs` 异常处理仍有 `kprintln!`（P1-7）；P0-2 的 crate 级 `allow(dead_code)` 未移除；下一步按修复顺序进入 P0-2 剩余项或 P1-1/P1-2。

### P0-2 收尾：移除 crate 级 `allow(dead_code)`，仅自测代码逐项门控（2026-12-22）

- 改动：
  1. `main.rs` 删除 `#![cfg_attr(not(feature = "selftest"), allow(dead_code))]`；`arch/{acpi,cpu,interrupts,paging,vmem}`、`drivers/{device,pci}`、`task/{thread,sync}`、`fs/{block,block_cache,fat32,partition,vfs}`、`input/mod.rs`、`mm/{dma,heap,mem}` 的仅自测模块/函数/字段/常量逐项加 `#[cfg(feature = "selftest")]`（`PageAlloc` 的 `allocate_aligned`/`deallocate`/`free_pages` 与 `PhysAllocator` 实现、`vmem::query`/`Mapping`/`MemType::{Wt,UcMinus}`、`Device.vector`、`fat32` 测试夹具常量与 `total_sectors`/`into_inner`、`PartitionSlice`、`MountTable`、`HidPointerDecoder`、`ScatterList` 等）；`task/{thread,sync}`、`drivers/device` 的自测代码包进 `#[cfg(feature = "selftest")] mod selftests` 并导出 `selftest`。
  2. 删除 `fs/block_cache.rs`、`fs/fat32.rs`、`fs/partition.rs`、`fs/vfs.rs` 中 `#[cfg(not(feature = "selftest"))] { Ok(()) }` 空实现，`selftest()` 直接 `#[cfg(feature = "selftest")]`；`ahci`/`nvme` 的 `ahci.selftest`/`nvme.selftest` 报告键（`skipped`/`failed`）加 `cfg(feature = "selftest")`，生产报告不再出现 selftest 键。
  3. 保留 40 处局部 `#[allow(dead_code)]`，仅用于数据模型字段（`MmioRegion.phys`、`IoRegion.{bar,base,len}`、`PciDevice.revision`、`Partition.{mbr_type,bootable}`、`PartitionTable.disk_guid`）、公开 API 常量/方法（`MatchRule::{VendorDevice,Class}`、`OpenFlags::{WRITE_ONLY,READ_WRITE,CREATE,WRITE_TRUNCATE}`、`fs::runtime` 的 5 个 API 等）与已有 `CAP_*`/`DeviceStats`/`gfx` 辅助项。
  4. 文档：`docs/DESIGN.md` 升 v0.2.4（C-TEST-2、§4 两行、§9）；`docs/REVIEW.md` P0-2/P2-4 状态与修复顺序更新；`README.md` 版本与边界同步。
- 验证：
  - 四种特性组合编译 0 警告：生产（无特性）、`disk-write`、`selftest`（只读）、`selftest,disk-write`。
  - `check.ps1 -Timeout 45`：`[layers] ok: 42 files, 13 modules, 38 edges`；15 条 QEMU 链路 + 2 条 ACPI 动作全部 PASS（像素差 7920/7841/7882/7934/7808/7910/7807/7818/7878/7913/7922/7885/7904/7861/7876；usb-apic/usb-legacy/usb-hub 鼠标差 8296/8279/8374）。
  - 生产构建复测（`make-iso.ps1` → `run-qemu.py --bios --keys --irq legacy`）：`fs.runtime.mode=read-only`、`fs.runtime=none`，报告 144 键且无任何 `*selftest*` 键，方向键事件正常；`build/SnakeOS.iso` 5,971,968 B（SHA-256 `a03a792f5ddd31860d4e6b331164da568bae2183a7b0183c930b9c637fe21e5d`），KERNEL.ELF 519,592 B（SHA-256 `c8c73ac33d33f4816d59c275d0755273d2da2dcf7fd90d03b82c75eebb68d839`）。
- 剩余：生产 `diag` 汇总与诊断计数器（`on_irq`/`poll_ps2` 热路径计数）仍在产品路径；`arch/cpu.rs` 异常处理仍有 `kprintln!`（P1-7）。下一步按修复顺序进入 P1-1/P1-2。

### 评审批量修复（P0-3/P0-4/P1/P2/P3）与 P0-2 收尾：诊断只在 selftest 构建（`35d9b27`，2026-12-23）

- 背景：按 `docs/REVIEW.md` 重要度继续处理 P0-2 剩余项（诊断汇总与计数器仍在产品路径），同时收口工作区中已完成的评审批量修复。
- P0-2 收尾（本次）：
  1. `diag` 模块只在 `--features selftest` 编译：`main.rs` 的 `mod diag`、`boot_summary`/`poll` 调用与 `ui/demo_host.rs` 的 `diag::poll()` 均加 `#[cfg(feature = "selftest")]`；`diag.rs` 内部冗余 cfg 移除。
  2. `drivers/xhci`：`mod diag` 与 `ready_summary`/`dump_input`/`dump_new_samples` 只在 selftest 编译；诊断记录（`UsbDevice` 标识/字符串/`cfg_desc`、`SkippedHid`、`HubDiag`、`HidEndpoint` 的报告描述符/样本缓冲/报告与错误计数/`SAMPLE_PENDING`）与 `record_skipped`、`already_sampled`、`EnumOutcome.slot` 及对应写入均门控，生产路径不再保留样本与计数。
  3. `input/mod.rs`：PS/2 诊断状态（`PS2_IRQ_OK`/`PS2_KBD_ACK`/`PS2_MOUSE_OK`/`PS2_CMD_*`）与 `ps2_status`/`ps2_cmd_debug`/`ps2_port_status`/`opt_u8` 只在 selftest 编译，`init` 中的复位/写入同步门控；`log::dropped`（含计数）、`arch::apic::x2apic_enabled`、`HidMapDecoder` 的 `summary`/`is_pointer_report`/`map_len`/`uses_report_ids`/`map_get` 同样只在 selftest 编译。
- 评审批量（同提交）：
  - 全局状态/所有权：移除 `acpi::INFO`（`AcpiInfo` 显式传入 `apic`/`poweroff`/`reboot`）；`Gfx` 单所有者 `ui::gfx::install(gfx)` + `with_gfx`（IF=0 临界区），`console::attach()` 无参，`KernelHost` 用 `GfxProxy`，内核无 `*mut Gfx` 与 `Box::leak`；`heap::with_phys` 独立 `PhysCell` + `busy` 重入保护；`block` 注册表每设备独立锁 + `DeviceId { slot, generation }` + `&mut D` 转发，`BlockCache<D>` 按值持有设备；`runtime` 复用 `partition::cached_table(index)` 并挂入共享 `MountTable`。
  - 模块拆分：`drivers/xhci/{mod,diag,selftest}.rs`、`fs/fat32/{mod,selftest}.rs`、`fs/vfs/{mod,selftest}.rs`、`task/sync/{mod,completion,semaphore,selftest}.rs`、`task/thread/{mod,selftest}.rs`、`input/selftest.rs`；新增 `arch/rtc.rs`（CMOS RTC）与 `task::time::fat_now()`（FAT 目录项时间戳，失败回退 2024-01-01 09:17:02）。
  - 中断/驱动：`device::notify_io()` + `IO_GENERATION`/`IO_WAITERS` 唤醒 `device::wait_until`，`xhci` ISR 已接入；`arch/cpu.rs` 异常路径改用 COM1 `0x3F8` 直写 `crash_*` 辅助，文件内无 `kprintln!`。
  - 内存/图形/存储：`PhysAllocator` 报告 `mem.dropped_regions`/`mem.dropped_bytes`/`mem.largest_contiguous_bytes` 并新增 `allocate_zeroed`；`Gfx` back buffer 多段 `BackSegment`（`gfx.back_buffer_segments`）；`partition` 支持 MBR 扩展分区/EBR 链（类型 0x05/0x0F/0x85，最多 32 个逻辑分区）并缓存；`_S5_` 扫描加 AML 上下文校验。
  - 演示/工程：`Host` 拆出 `StorageHost`，`Snapshot` 拆子结构，`FsLabel`；demo 接受 WASD 别名；`rust-toolchain.toml` 固定 `1.100.1-x86_64-pc-windows-gnu` + `rust-version = "1.100"`；新增 `scripts/common.ps1`（`Find-Python`/`Show-Toolchain`）与 `scripts/check_fixtures.py`；`check.ps1` 支持 `-Parallel`（默认 min(8,CPU)）与 `-Timeout 0` 自动超时；`run-qemu.py` 新增 `--prepare-images`/`--run-dir`/`--stall-timeout`；`fetch_qemu.py` 增加 SHA-256 校验；开发记录拆到 `docs/HISTORY.md`。
  - 文档：`docs/DESIGN.md` 升 v0.2.5（C-LAYER-1/2/3、C-MEM-1/2/3、C-OWN-1/2、C-IRQ-1/3、C-FS-3/4/5、C-TEST-2、§4、§6、§7、§9）；`docs/REVIEW.md` 更新 P0-2 为已修复并同步批量修复后的各条状态；`docs/ROADMAP.md` 最近更新同步。
- 验证：
  - 四种特性组合编译 0 警告：生产（无特性）、`disk-write`、`selftest`（只读）、`selftest,disk-write`；`check_layers.py`：`[layers] ok: 52 files, 13 modules, 38 edges, dependency table respected, graph is acyclic`；`check_fixtures.py` ok（4 个 FAT32 夹具常量）。
  - `check.ps1`（完整构建）：15 条 QEMU 链路 + 2 条 ACPI 动作全部 PASS（像素差 7744/7836/7779/7745/7825/7739/7861/7704/7756/7807/7701/7618/7816/7615/7840；usb-apic/usb-legacy/usb-hub 鼠标差 8374/8282/8322）。
  - 生产构建冒烟（`make-iso.ps1` → `run-qemu.py --iso --run-dir build/prod-smoke`）：生产内核（release，0 警告）启动到 `kernel.ready=1` 与 demo loop，退出码 0，串口无 `PANIC`/`FATAL`，且无 `[input] ready`/`[input] ps2`/`[usb] ep slot` 诊断行（确认诊断不在产品路径）；`build/SnakeOS.iso` 5,971,968 B（生产内核，SHA-256 前缀 `c1b519ecf0717c89`）。
- 剩余：P0-3 其余全局单例（`thread`/`input`/`console`/`device`/`block`/`runtime`/`heap`/`xhci` 等）与自造 Cell；P0-4 的 `input/` 按 ps2/hid/ring 拆分与 `arch/cpu.rs` 拆分；P1-3 其余驱动接 `notify_io`；P1-4、P1-5、P1-8、P1-9、P2-1、P2-3、P2-4、P2-5、P3-2、P3-6 等。

### P0-3 第一步：共享 `arch::sync::IrqLock`，收敛自造 `XxxCell` 模板（2026-12-23）

- 背景：按 `docs/REVIEW.md` 重要度继续处理 P0-3（全局单例 + 手工初始化顺序 + 自造 Cell 并发单元）。本轮先消灭 `console::CONSOLE`、`input::RING` 两个最明显的隐式全局，并统一 IRQ 临界区原语、删除重复的 `XxxCell` 模板。
- 原语统一：新增 `src/kernel/src/arch/sync.rs` 的 `IrqLock<T>`（`const fn new`、`lock`、`try_lock`，guard 在 `Drop` 中清标志并按保存的 IF 恢复中断），从 `arch::interrupts` 移出；`task::sync::SpinLock` 改为 `IrqLock` 的薄封装（`try_lock` 失败时 panic，保留 `lock_depth_enter/leave`、`SPIN_LOCKS` 计数、`released with interrupts enabled` 检查与 selftest 的 `try_lock`/`is_locked`）。`arch` 仍不依赖 `task`。
- 状态迁移：
  1. `ui/console.rs`：`ConsoleCell`/`CONSOLE` → `IrqLock<Console>`，`attach`/`write_str`/`pointer_move`/`pointer_abs`/`show`/`hide` 改为持 guard（不再手写 `irq_save/restore` 与 `unsafe { &mut *CONSOLE.0.get() }`）。
  2. `input/mod.rs`：`RingCell`/`RING` → `IrqLock<Ring>`；新增 `push_event_locked(&mut Ring, _)`/`push_key_locked`，`feed_keyboard_byte(&mut Ring, _)`；`push_event`/`pop`/`reset_ring`/`on_irq`/`poll_ps2`/`on_mouse_irq` 入口各获取一次锁，`poll_ps2` 不再嵌套调用加锁函数；`input/selftest.rs` 直接读 `dropped` 处改用 `RING.lock()`。
  3. `ui/gfx.rs`：`GfxCell`（`busy` 标志）→ `IrqLock<Option<Gfx>>`，`with_gfx` 用 `try_lock()` 保持“重入/未安装返回 `None`”语义。
  4. `mm/heap.rs`：`PhysCell`（`busy` 标志）→ `IrqLock<Option<PhysAllocator>>`（`with_phys` 用 `try_lock`）；`KernelHeap`/`HEAP` → `IrqLock<Heap>` 并直接 `impl GlobalAlloc for IrqLock<Heap>`（`alloc`/`dealloc` 持 guard，`stats` 持 guard 读快照）；顶部模块文档改为 `IrqLock` 保护 + “ISR 仍不得分配”规则。
  5. `arch/cpu.rs`：删除 `GdtCell`/`TssCell`/`IstCell`/`ProbeCell`/`IdtCell`，`GDT`/`TSS`/`IST1_STACK`/`PROBE`/`IDT` 改为 `IrqLock<...>`；`init_tss`/`init_gdt`/`init_idt` 持 guard 取指针，`probe_arm`/`probe_finish`/`probe_handle` 持 guard 读写 `ProbeState`。
- 剩余（留待后续）：`task/thread` 的 `SchedCell`/`SCHED`（调度器状态跨上下文切换持有，尚未迁移）；`device` 的 `DEVICES/DRIVERS/ROOT`、`block` 注册表、`runtime` 挂载表、`xhci` 控制器表、`pci`/`apic`/`hpet` 状态；`Mutex`/`Semaphore`/`Completion` 保留内部 `UnsafeCell` 状态；统一 `Kernel` 上下文对象。
- 文档：`docs/DESIGN.md` 升 v0.2.6（C-LAYER-3、C-OWN-1、C-MEM-2、C-CONC-1、§6 表与结构债、§9）；`docs/REVIEW.md` 顶部同步行与 P0-3 状态更新；`docs/ROADMAP.md` 最近更新与下一步。
- 验证：
  - 四种特性组合编译 0 警告：生产（无特性）、`disk-write`、`selftest`（只读）、`selftest,disk-write`。
  - `check_layers.py`：`[layers] ok: 53 files, 13 modules, 38 edges, dependency table respected, graph is acyclic`；`check_fixtures.py` ok。
  - `check.ps1`（完整构建，2026-12-23 11:18）：15 条 QEMU 链路 + 2 条 ACPI 动作全部 PASS（像素差 7798/7819/7785/7760/7782/7826/7895/7801/7798/7832/7765/7922/7725/7801/7877；usb-apic/usb-legacy/usb-hub 鼠标差 8428/8167/8466）。
  - 生产构建冒烟（`make-iso.ps1` → `run-qemu.py --iso --run-dir build/prod-smoke`）：`kernel.ready=1`、退出码 0、串口无 `PANIC`/`FATAL`/`[input] ready`/`[input] ps2`/`[usb] ep slot` 诊断行；报告 156 键且无 `selftest` 键；`build/SnakeOS.iso` 5,971,968 B（KERNEL.ELF 563,744 B）。

### P0-3 第二步 + P0-4 收口：调度器迁入 `IrqLock`，拆分 `input/` 与 `arch/cpu/`（2026-12-23）

- 背景：按 `docs/REVIEW.md` 继续收口 P0-3（自造 Cell 与剩余全局状态）与 P0-4（巨型文件与职责混杂）。
- P0-3（调度器迁移，自造 `XxxCell` 清零）：
  1. `arch/sync.rs`：`IrqLock<T>` 新增 `unsafe fn lock_irq_off(&self) -> *mut T` 与 `unsafe fn release_irq_off(&self)`，供单核跨上下文切换的临界区在 IF=0 下取裸指针、切换前释放锁标志、恢复后重取（不能把 guard 留在被切走的栈上）。
  2. `task/thread/mod.rs`：删除 `SchedCell(UnsafeCell<Scheduler>)` 与 `unsafe impl Sync`，`SCHED` 改为 `IrqLock<Scheduler>`；新增 `with_sched` 供不切换路径持 guard 取裸指针（`init`/`spawn`/`wake`/`detach`/`lock_depth_*`/`on_tick`/`current_tid`/`current_stack_range`/`stats`）；切换路径（`yield_now`/`block_until_tick`/`block_current`/`block_until_or_wake`/`preempt_point`/`exit`）用 `lock_irq_off`/`release_irq_off`，`schedule_locked` 在 `snake_context_switch` 前释放标志、返回后重取，`thread_trampoline` 读入口后释放；提取 `wake_locked`（`exit` 直接调用，避免嵌套加锁）与 `try_reap_locked`（`join` 持有锁调用），`join` 在注册 joiner 到 `block_current` 之间保持 IF=0；`task/thread/selftest.rs` 读取调度器字段改用 `with_sched`。
  3. 其余全局单例核对：`device`（`DEVICES`/`DRIVERS`/`ROOT` 为 `SpinLock`，`IO_WAITERS`/`IO_GENERATION`/`PROBE_CALLS` 为原子量）、`block`（`Mutex` + 原子量）、`runtime`（`Mutex`）、`xhci`（`SpinLock<Vec<Controller>>` + 热路径原子量）、`pci`/`apic`/`hpet`/`vmem`（原子量）；`Mutex`/`Semaphore`/`Completion` 保留阻塞原语内部 `UnsafeCell` 状态；`entry.rs` 启动栈 `static mut` 仅由汇编引用。未做：统一 `Kernel` 上下文对象与初始化顺序下沉。
- P0-4（拆分，公开 API 不变）：
  1. `input/mod.rs` → `input/{mod,hid,ps2,ring,selftest}.rs`：`mod.rs` 保留模块文档、`Key`/`Source`/`KeyEvent`/`MouseEvent`/`AbsPointerEvent`/`InputEvent` 与重导出（`pub use hid::*`、`ring::{pop,push_event}`、`ps2::{init,on_irq,on_mouse_irq,poll_ps2}`，selftest 下重导出诊断访问器与 `selftest`）；`hid.rs` 为 HID 键盘/鼠标/指针/report map 解码器；`ps2.rs` 为 `Ps2Decoder`/`Ps2MouseDecoder`、8042 驱动、IRQ/poll 与诊断静态量；`ring.rs` 为 `Ring`/`RING`/`USB_POINTER_ACTIVE`/`push_event_locked`/`push_key_locked`/`reset_ring`/`push_event`/`pop`；`selftest.rs` 显式导入 `crate::kprintln`、`crate::error::{Error, Result}`、`Ps2Decoder`/`Ps2MouseDecoder`/`Ring` 相关项。
  2. `arch/cpu.rs` → `arch/cpu/{mod,io,features,gdt,idt,probe,crash}.rs`：`mod.rs` 保留模块文档、`mod` 声明、全部公开项重导出（`#[allow(unused_imports)]` 兼容二进制 crate 未用重导出）与 `init()`；`io.rs` 端口 I/O、CR/MSR/CPUID、TLB、中断开关、FPU 初始化与 `halt_loop`；`features.rs` PAT/PCID/SMEP/SMAP 与 `FeatureSet`；`gdt.rs` GDT/TSS/IST1 与 `DescriptorTablePointer`；`idt.rs` 异常/IRQ `global_asm!`、extern stub 声明、`IRQ_STUBS`/`ISR_STUBS`、`ExceptionFrame`、`IdtEntry`/`Idt`/`IDT`/`init_idt`；`probe.rs` 故障探测 stub/状态与 `ProbeOutcome`；`crash.rs` COM1 `crash_*` 与 `#[no_mangle] exception_handler`。
- 文档：`docs/DESIGN.md` 升 v0.2.7（C-LAYER-3、§6 结构债、§9）；`docs/REVIEW.md` 顶部同步行、P0-3/P0-4 状态与修复顺序；`docs/ROADMAP.md` 最近更新与下一步。
- 验证：
  - 四种特性组合编译 0 警告：生产（无特性）、`disk-write`、`selftest`（只读）、`selftest,disk-write`。
  - `check_layers.py`：`[layers] ok: 62 files, 13 modules, 38 edges, dependency table respected, graph is acyclic`；`check_fixtures.py` ok。
  - `check.ps1`（完整构建，2026-12-23 11:43）：15 条 QEMU 链路 + 2 条 ACPI 动作全部 PASS（像素差 7798/7924/7799/7790/7748/7858/7843/7682/7826/7849/7867/7821/7778/7809/7809；usb-apic/usb-legacy/usb-hub 鼠标差 8410/8300/8421）。
  - 生产构建冒烟（`make-iso.ps1` → `run-qemu.py --iso --run-dir build/prod-smoke`）：`kernel.ready=1`、`qemu_exit=0`、报告 156 键且无 `selftest` 键、串口无 `PANIC`/`FATAL`/`[input] ready`/`[input] ps2`/`[usb] ep slot` 诊断行；`build/SnakeOS.iso` 5,971,968 B（KERNEL.ELF 558,784 B，SHA-256 前缀 `0dc84cec01dd8b16`）；`build/target/.../snake-kernel` 已恢复为 `selftest,disk-write` 构建（952,224 B）。
- 剩余：P0-3 的统一 `Kernel` 上下文对象与初始化顺序下沉；P1-3 其余驱动接 `notify_io`；P1-4、P1-5、P1-8、P1-9、P2-1、P2-3、P2-4、P2-5、P3-2、P3-6 等。

### P0-3 收口：`Kernel` 上下文对象与初始化顺序下沉（`f4b6b13`，2026-12-23）
- 背景：`docs/REVIEW.md` P0-3 最后剩余项——`main.rs` 仍承担全部初始化序列（约 450 行），没有统一的 `Kernel` 上下文对象；全局单例已在前两步统一为 `IrqLock`/`SpinLock`/`Mutex`/原子量。
- 代码：
  1. 新增 `src/kernel/src/kernel.rs`：`pub struct Kernel { boot: BootConfig, mem: MapSummary, paging: PagingInfo, acpi: AcpiInfo, pci_devices: Vec<PciDevice>, back_buffer_pages, back_buffer_addr, ps2, loop_note }`；`pub(crate) fn fatal`；`Kernel::boot(*const BootConfig) -> !` 承接原 `kmain` 全文（串口/日志 sink/`cpu::init`/BootConfig 校验与 `[report]`/`PhysAllocator::init`/`paging::init`/各 selftest/`acpi::init`/帧缓冲 `vmem::map_mmio`（WC 回退 UC）/`Gfx::new`/`install`/`console::attach`/`heap::init`/`thread::init`/`pci::init`），随后构造 `Kernel` 并依次调用四个私有方法：`init_devices_and_interrupts`（`drivers::register_all` → `device::init` → `input::init` → 注册 timer/keyboard/mouse/preempt 四个 hook → `interrupts::init` → post_action → `loop_note`）、`run_selftests`（`cpu::sti()` 后全部 selftest）、`start_storage`（`drivers::init` → `partition::probe_all` → `fat32::selftest_disk` → `runtime::mount` → `runtime::selftest_api`）、`enter_demo`（`Info`、`kernel.ready=1`、`entering demo loop`、`diag::boot_summary`、`wait_for_demo`、`console::hide`、`KernelHost::new` + `snake_demo::run`）；`drivers_register_all`/`drivers_selftest`（`cfg(selftest)`）/`drivers_init` 薄包装、`on_timer_tick`、`wait_for_demo` 一并迁入。
  2. `src/kernel/src/main.rs`：新增 `mod kernel;`，`selftest!` 宏加 `#[macro_export]` 供 `kernel.rs` 以 `use crate::selftest` 导入；删除已迁走的 `fatal`/`on_timer_tick`/`wait_for_demo`、初始化代码与不再使用的 `use`；`kmain` 改为 `kernel::Kernel::boot(boot)`；保留模块声明、`kprint!`/`kprintln!`/`report!`/`selftest!` 宏与 `panic_handler`（`main.rs` 111 行，`kernel.rs` 532 行）。
  3. `scripts/check_layers.py`：`MODULES` 加 `kernel`，`ALLOWED["kernel"] = None`（组装点，与 `main` 同）；`[layers] ok: 63 files, 14 modules, 42 edges`。
- 文档：`docs/DESIGN.md` 升 v0.2.8（C-LAYER-1 依赖表新增 `kernel.rs` 行并更新 `main.rs` 行、C-LAYER-2/3/4 状态与强制说明、C-MEM-4、C-DEV-1、§6 结构债）；`docs/REVIEW.md` 顶部新增 P0-3 收口同步行，P0-3 状态改“已修复”，修复顺序第 5 条更新；`docs/ROADMAP.md` 最近更新、目录约定与下一步。
- 验证：
  - 四种特性组合 `cargo check` 0 警告：生产（无特性）、`disk-write`、`selftest`、`selftest,disk-write`。
  - `check_layers.py`：`[layers] ok: 63 files, 14 modules, 42 edges, dependency table respected, graph is acyclic`；`check_fixtures.py` ok。
  - `check.ps1`（完整构建，2026-12-23 11:52）：15 条 QEMU 链路 + 2 条 ACPI 动作全部 PASS（像素差 7797/7836/7782/7799/7868/7790/7885/7698/7878/7783/7822/7880/7805/7827/7898；usb-apic/usb-legacy/usb-hub 鼠标差 8384/8250/8408）。
  - 生产构建冒烟（`make-iso.ps1` → `run-qemu.py --iso --run-dir build/prod-smoke --timeout 30`）：`ready=true`、`qemu_exit=0`、报告 156 键且无 `selftest` 键、串口无 `PANIC`/`FATAL`/`[input] ready`/`[input] ps2`/`[usb] ep slot` 诊断行；`build/SnakeOS.iso` 5,971,968 B（KERNEL.ELF 566,456 B，SHA-256 前缀 `F8F26DF67FA1067A`）；`build/target/.../snake-kernel` 已恢复为 `selftest,disk-write` 构建（933,568 B）。
- 剩余：P1-3 其余驱动接 `notify_io`；P1-4、P1-5、P1-8、P1-9、P2-1、P2-3、P2-4、P2-5、P3-2、P3-6 等。

### P1-3 收口：AHCI/NVMe 接 MSI/MSI-X，I/O 完成中断唤醒（2026-12-23）

- 背景：按 `docs/REVIEW.md` 修复 P1-3 剩余项——此前只有 `xhci` ISR 调用 `device::notify_io()`，AHCI 与 NVMe 的块 I/O 仍靠 `device::wait_until` 的 1 tick 轮询兜底。
- 代码：
  1. `drivers/device.rs`：新增 `try_enable_msi`/`try_enable_msix`（APIC 后端 + 能力检查 + `alloc_vector_with_handler` + `pci::enable_msi`/`enable_msix`；编程失败记录日志并释放向量；PIC 后端或无能力返回 `None`）；`wait_until` 注释更新为 xHCI/AHCI/NVMe ISR 均唤醒。
  2. `drivers/ahci.rs`：`bring_up` 接收 `PciAddr` 并拆出 `identify()`；`enable_irq` 在 `PxSIG` 确认 ATA 盘后把端口接到 MSI（`PxIE` 使能 D2H/PIO/DMA/SDB/错误位，`GHC.IE` 置位），ISR 回写 `PxIS` 完成位（错误位留给 `issue()` 检查）并 `notify_io()`；bring-up 失败路径 `disable_irq` 清 `PxIE`/`GHC.IE` 并释放向量；新增报告键 `ahci.irq`（`msi`/`poll`/`skipped`/`none`）。
  3. `drivers/nvme.rs`：`bring_up` 拆为 wrapper + `bring_up_inner`（失败时 `INTMS` 屏蔽并释放向量）；控制器 ready 后优先 MSI-X（`Target.msix_table` 映射表项 0）再 MSI，成功则 `INTMC` 解除屏蔽、I/O CQ 以 `IEN=1` 创建，否则 `INTMS` 屏蔽全部中断保持轮询；ISR 仅 `notify_io()`（MSI/MSI-X 边沿触发无需设备侧 ack）；新增报告键 `nvme.irq`。
- 文档：`docs/DESIGN.md` 升 v0.2.9（C-IRQ-3、§6、§9）；`docs/REVIEW.md` 顶部同步行与 P1-3 状态改“已修复”；`docs/ROADMAP.md` 最近更新与下一步；`README.md` 回归参数说明。
- 验证：
  - 四种特性组合编译 0 警告：生产（无特性）、`disk-write`、`selftest`、`selftest,disk-write`；`check_layers.py`：`[layers] ok: 63 files, 14 modules, 42 edges, dependency table respected, graph is acyclic`；`check_fixtures.py` ok。
  - 单链路：`storage-sata` `ahci.irq=msi`、`ahci.selftest=ok`、`irq.unhandled=0`；`storage-apic` `nvme.irq=msi`（MSI-X）、`nvme.selftest=ok`；`uefi-hdd` `ahci.irq=msi`；`bios-hdd`（legacy PIC）`ahci.irq=poll`。
  - `check.ps1`（`-SkipBuild`，58s，2026-12-23 12:10）：15 条 QEMU 链路 + 2 条 ACPI 动作全部 PASS（像素差 7821/7823/7730/7742/7896/7783/7712/7406/7760/7773/7858/7957/7770/7865/7832；usb-apic/usb-legacy/usb-hub 鼠标差 8356/8011/8398）；新增断言“nvme/ahci completions interrupt-driven”与“ahci completion path follows the interrupt backend”全部 PASS。
- 剩余：P1-4、P1-5、P1-8（核实收尾）、P1-9、P2-1、P2-4 等。

### P1-4/P1-5/P1-8/P2-3/P2-5/P3-2/P3-6 收口：侵入式等待队列、持久化 flush、分块/降级分配、demo 接口收敛、控制台局部刷新、完整键码模型（2026-12-23）
- 背景：按 `docs/REVIEW.md` 收口代码已完成但状态滞后或仍有缺口的条目，并补齐 P1-4 的侵入式等待队列与 P3-6 的修饰键/LED/完整 usage 表。
- 代码：
  1. `task/thread/mod.rs`：`Thread` 增加 `sleep_prev`/`wait_next`，`joiner` 改为 `*mut Thread`；ready 队列保持 `ready_next` 单链，sleep 链表改双向（`sleep_unlink` O(1)）；新增 `wake_ref(s, t)` 直接操作目标 TCB（仅 `Blocked` 唤醒、摘睡眠链、置 Ready、入 ready 队列）与 `WaitQueue`（`push_current`/`remove_current`/`front_tid`/`wake_front`/`wake_all`，链在 TCB 的 `wait_next`，不分配、IF=0/IRQ 安全）；`block_locked` 双链插入，`on_tick` 用 `sleep_unlink`，`exit` 直接 `wake_ref(joiner)`，`join` 注册 `joiner` 后 `block_current()`。
  2. `task/sync/{mod,semaphore,completion}.rs`：`MutexState`/`SemState`/`CompletionState` 的 `VecDeque<u64>` 全部换成 `WaitQueue`；`Mutex::lock` 入队/唤醒后 `remove_current` 处理伪唤醒，`unlock` 用 `front_tid` 设 owner 再 `wake_front` 直接移交所有权；`Semaphore::release` `wake_front`，`Completion::complete` `wake_all`，`wait_timeout` 超时 `remove_current`。
  3. `input/{mod,hid,ps2,ring,selftest}.rs`：`Key` 扩展为完整 HID usage page 0x07（0x04..=0x73 + 0xE0..=0xE7 修饰键，含标点/锁键/F1..F24/系统键/导航/小键盘/国际反斜杠）；`map_hid_key` 完整表；`HidKeyboardDecoder` 解析 `report[0]` 修饰位图并做 make/break diff，`HidKeyboardLayout` 新增 `mods_bit`/`mods_count` 供 `HidReportMap` 解析描述符修饰位图，`HidMapDecoder` 同步解析修饰与锁键；新增 `LedState`（`LED_NUM_LOCK`/`LED_CAPS_LOCK`/`LED_SCROLL_LOCK`）由锁键按下切换，`Ring.leds` 在 `push_event_locked` 跟踪任意后端键事件并经 `input::leds()` 暴露；PS/2 `map_make`/`map_extended` 补齐主键区/左右修饰键/锁键/小键盘/扩展键，`poll_ps2` 末尾 `sync_leds` 用 `0xED` 命令把状态写入键盘 LED（线程上下文、IF=0、仅变化时发送）；`HID_MAX_KEY_EVENTS` 12→20；selftest 增加修饰键、完整 usage 样本、锁键 LED、PS/2 扩展键与通用键盘描述符修饰位图断言。
  4. `fs/runtime.rs`：核实 `write_file`/`mkdir`/`remove` 均 flush 且模块文档写明 Durability（代码已具备，仅补状态）。
  5. `ui/console.rs`（P3-2）与 `ui/gfx.rs`（P1-8）：核实脏行 `present_dirty`→`present_rows` 与后缓冲 16 段分块已实现；`mm/mem.rs` 核实合并后判断上限、丢弃报告、`largest_contiguous_bytes` 与 `allocate_zeroed`；`mm/heap.rs` 核实 `grow` 折半降级。
  6. `demo/src/lib.rs` + `ui/demo_host.rs`（P2-5）：`StorageHost` 收敛为 `session() -> Session { high_score, boot_count }` 与 `save_high_score(score)`，`/SNAKE.HI`、`/SNAKE.LOG` 路径、十进制格式、读写与 `fs.hiscore.*`/`fs.bootlog*` 报告回调全部移入 `KernelHost`（`read_counter`/`write_counter`/`report_high_score`/`report_boot_log`），demo 核心不再接触文件系统或报告契约；`draw_scene` 拆分为 `draw_top_bar`/`draw_info_panel`/`draw_play_field`/`draw_footer`/`draw_cursor`（`Snapshot` 8 子结构与 `StorageHost` 拆分此前已提交）。
- 文档：`docs/DESIGN.md` 升 v0.2.10（C-MEM-1/3、C-CONC-1/2、C-FS-2、C-IN-1、§4、§6、§7、§9）；`docs/REVIEW.md` 新增顶部同步行，P1-4/P1-5/P1-8/P2-3/P2-5/P3-2/P3-6 状态改“已修复”；`docs/ROADMAP.md` 最近更新与下一步。
- 验证：
  - 四种特性组合 0 警告（生产、`disk-write`、`selftest`、`selftest,disk-write`）；`snake-demo` 宿主 `cargo check` 0 警告；`check_layers.py` 63 文件/14 模块/42 边无环。
  - 完整回归（`check.ps1 -SkipBuild`，后台任务）：15 条 QEMU 链路 + 2 条 ACPI 动作全部 PASS（P1-4/P3-6 版本 52s；P2-5 收口版本见本次提交验证记录）。
- 剩余：P1-9（bios 入 workspace、宿主可测 crate、clippy/fmt）、P2-1（设备实例状态）、P2-4（`Error` 动态上下文、`let _`/`unwrap_or` 审计）；P3-6 遗留限制（USB HID LED 输出报告、PS/2 Pause）已在 DESIGN §7 声明。

### P1-9/P2-1/P2-4 收口：构建与验证结构、设备 driver data 与多实例、错误上下文与吞错审计（2026-12-23）
- 背景：收口 `docs/REVIEW.md` 最后三条——构建/验证结构（P1-9）、设备实例状态归属与多实例一致性（P2-1）、编译告警与错误信号（P2-4）。
- 代码：
  1. 构建与验证结构（P1-9）：根 `Cargo.toml` members 增加 `src/logic`、`src/bios`、`src/bios/mbr`；新增 `src/bios/Cargo.toml`（`snake-bios`，`stage2.rs`）与 `src/bios/mbr/Cargo.toml`（`snake-bios-mbr`，`mbr.rs`），`cargo check --target x86_64-unknown-none --release` 0 警告（`tools/mkbios.py` 仍直接调 rustc 编译同一源码）；新增宿主可测 crate `src/logic`（`snake-logic`：`#![cfg_attr(not(test), no_std)]`、`#![forbid(unsafe_code)]`，`elf`/`fat`/`hid`/`iso9660`/`partition`/`path` 六模块、30 个 `#[cfg(test)]` 测试），内核的 VFS 路径规范化（`snake_logic::path`）、`fat32` 低层编解码、分区 MBR/GPT 解析（`snake_logic::partition`）、HID report map 解析（`snake_logic::hid`）与 loader 的 ELF 校验（`snake_logic::elf`）、ISO-9660 目录遍历（`snake_logic::iso9660`）改为复用 `snake_logic`，内核/loader 只保留包装与硬件侧逻辑；内核链接参数迁入 `.cargo/config.toml`，删除 `src/kernel/build.rs`；`scripts/check.ps1` 拆为入口（参数/流程/汇总）+ `scripts/lib/{check-helpers,check-modes,check-runner,check-assertions,check-lint}.ps1`（全部纯 ASCII、无 BOM），回归顺序改为 layering guard → fixtures guard → `cargo test -p snake-logic` → `Invoke-Lint`（clippy 经 GNU cargo + `RUSTC_WORKSPACE_WRAPPER=clippy-driver.exe` 覆盖 `kernel`/`demo`/`logic`/`bios`/`bios-mbr` 的 `selftest,disk-write` 构建，0 警告即通过；`rustfmt --edition 2021 --check` 覆盖 `logic`/`boot-abi`/`demo`/`loader`/`bios` 共 15 个文件）→ 构建 loader/kernel → 15 条 QEMU 链路 + 2 条 ACPI 动作；`-SkipBuild` 只跳过 cargo 构建，宿主单测与 lint 仍执行；汇总行的像素差/鼠标差改为在 `check.ps1` 中直接读 `$sum.screen_diff`/`$sum.mouse_diff`（修复拆分后函数作用域导致的空值）。
  2. 设备实例状态（P2-1）：`drivers/device.rs` 的 `Device` 增加类型化 driver data（`set_driver_data<T: 'static>`/`driver_data<T>()`/`driver_data_mut<T>()`），表级新增 `with_driver_data<T, R>(index, f)`/`with_driver_data_mut<T, R>(index, f)`（删除 `clear_driver_data`/`with_devices_mut`）；`device::init(root, pci_devs: Vec<PciDevice>)` 按值接管设备表，`kernel.rs` 在 `device::init` 前用 `core::mem::take` 取出 `pci_devices` 跑 `pci::selftest`；`drivers/nvme.rs`/`drivers/ahci.rs` 删除只取首个匹配的 `find_controller()`，每个绑定设备一个控制器实例（`Arc<Mutex<Ctrl>>` 挂 driver data，注册到 `block` 的是薄句柄），AHCI 每个控制器槽独立 MSI 向量与 ISR（`isr0..isr3`、`IRQ_BAR[slot]`/`IRQ_PORT[slot]`）；`drivers/xhci/mod.rs` 删除全局 `CONTROLLERS`，每个控制器挂 `XhciDevice` driver data 并经 `SLOT_DEVICE` 槽位表 `ctrl(ci)` 访问（最多 4 个实例，bring-up 失败回滚槽位），`HidSetup`/`HidDecoder` 的 report map 改 `Box<HidReportMap>`/`Box<HidMapDecoder>` 避免大对象复制；`drivers/edu.rs` 保持单实例并在模块文档声明。
  3. 错误信号（P2-4）：`error.rs` 的 `Error` 增加 64 字节内联动态上下文（`context(fmt::Arguments)`/`context_str`/`context_text`，`Display`/`Debug` 输出上下文），块 I/O、VFS、FAT32、分区、驱动 bring-up、PCI 能力等关键失败点附加上下文；新增 `error::best_effort<T>(Result<T>)`，`let _ =`（52 处）/`unwrap_or`（25 处）逐类审计——清理/回滚/轮询/写入 `String` 等尽力而为路径改 `best_effort()`（24 处）或保留 `let _ =` 并注明原因，真实错误改为向上传播；局部 `allow(dead_code)` 由 40 处精简到 27 处（删除真实死代码，仅保留数据模型字段/公开 API 常量/仅 selftest 使用项并逐项注明）；clippy 清零（内核 87 + logic 9 + demo 1 个警告）并纳入回归。
- 文档：`docs/DESIGN.md` 升 v0.2.11（C-ABI-1、C-DEV-1/2、C-TEST-1/4/5、§4 两行、§6 表与结构债、§7 新增 5 条声明限制、§9）；`docs/REVIEW.md` 新增顶部同步行，P1-9/P2-1 加“已修复”状态、P2-4 状态改“已修复”，修复顺序第 8 条更新；`docs/ROADMAP.md` 最近更新/目录约定/下一步/文档段；`README.md` 目录树、快速开始、回归说明、已验证与已知边界。
- 验证：
  - `cargo test -p snake-logic`：30 passed / 0 failed（0.01s）。
  - `cargo check` 0 警告：kernel 四特性组合、loader（`x86_64-unknown-uefi`）、bios/bios-mbr（`x86_64-unknown-none`）、demo/logic（宿主）；clippy 0 警告；`rustfmt --check` 15 文件通过。
  - `check_layers.py`：63 文件 / 14 模块 / 42 边无环；`check_fixtures.py`：4 个 FAT32 夹具常量一致。
  - 完整回归（`check.ps1 -Timeout 0`，后台任务，1m19s）：15 条 QEMU 链路 + 2 条 ACPI 动作全部 PASS（汇总行像素差显示问题已在拆分脚本中修复）。
- 声明限制：ABI 偏移断言在 `boot-abi` 与 stage2 仍各一份；BIOS stage2 的 ISO-9660/ELF 加载仍为独立实现；内核树未批量 rustfmt，`loader` 不在 clippy wrapper 范围；ACPI 失败注入未做；edu 单实例。均记入 `docs/DESIGN.md` §7。

### 真机 HID 诊断构建 `hid-diag`（`89650c2`，2026-12-23）
- 背景：真机（AMD 平台，MCHOSE K99 V3 键盘 + G3 V2 鼠标，鼠标挂在 USB 2.1 Hub 下游）启动后鼠标仍无反应；现有 `[input] usb` 诊断输出冗长且分散在多行，单张照片难以看全设备、端点、报告布局与原始报告。
- 改动（`src/kernel/Cargo.toml`、`src/diag.rs`、`src/drivers/xhci/{mod,diag}.rs`）：
  1. 新增构建特性 `hid-diag = ["selftest"]`（隐含 `selftest`、保持只读，不启用 `disk-write`）；生产与普通 `selftest` 构建行为不变。
  2. `xhci::dump_hid_diag()`（`diag.rs` 在 `boot_summary` 中 `#[cfg(feature = "hid-diag")]` 调用）：用紧凑单屏 `[hidd]` 面板汇总控制器/设备/端点（`dev`/`ep`/`lay`/`dsc`/`skip`/`skd`），打印指针与跳过接口的报告描述符及解析出的报告布局（report ID、body 位数、按钮/X/Y 位域、相对/绝对）。
  3. `on_hid_transfer` 在 `hid-diag` 下限量记录原始指针报告 `[hidd] btn|mov|abs|raw ...`（按钮变化、移动、无事件报告，含十六进制字节与解码结果），并对相同字节去重/限量，避免日志淹没屏幕。
- 验证：`cargo build --release -p snake-kernel --target x86_64-unknown-none --features hid-diag` 0 警告；生成诊断 ISO `build/SnakeOS-hid-diag.iso`（只读）。
- 待真机确认：用诊断 ISO 启动，单张照片拍下 `[hidd]` 面板与按键/移动后的原始报告行。

### 真机 FAT32/运行期自测在非夹具卷上跳过（`b0e42f5`，2026-12-23）
- 背景：真机照片显示 `hid-diag`（隐含 `selftest`）内核在启动阶段 `[kernel] FATAL: open: no such file` 停机——`fat32::selftest_disk()` 把真机 NVMe 的 EFI 系统分区当成 FAT32 测试夹具卷去打开 `/HELLO.TXT`；`runtime::selftest_api()` 同样假定存在夹具文件。
- 改动（`src/kernel/src/fs/fat32/selftest.rs`、`src/kernel/src/fs/runtime.rs`）：
  1. `fat32/selftest.rs`：拆出 `ReadCheck` 与 `check_reads()`；新增 `is_fixture()` 校验 `HELLO.TXT` 与 `DOCS/README.TXT` 内容与夹具常量一致；`Outcome` 增加 `writable`；`mount_and_check()` 对非夹具卷打印 `[fat32] skipping FAT32 partition #N: not a SnakeOS test volume` 并返回 `Ok(None)`；按 `cfg!(feature = "disk-write")` 分派 `check_fs()`（读写自测）或只读的 `check_fs_readonly()`（`persist=skipped`，写/mkdir 报 `skipped`）。
  2. `runtime.rs`：`api_impl::run()` 先读 `HELLO.TXT`，失败或内容不匹配则报 `fs.api=skipped` 返回 `Ok(())`；`!WRITE_ENABLED` 时打印 `[fs] runtime api read ok (HELLO.TXT); write checks skipped (read-only build)` 并报 `fs.api=read-only`。
- 验证：QEMU 构造 GPT+FAT32（无夹具）模拟盘运行 `hid-diag` 内核，输出 `[fat32] skipping FAT32 partition #1: not a SnakeOS test volume`、`fs.api=skipped`、`kernel.ready=1` 与 `[hidd] ==== SnakeOS HID diag ====` 面板；`check.ps1` 17/17 PASS；生产 ISO 仍只读。

### 真机鼠标解码修复：boot 鼠标接口上的 report-ID 报告（`fcb0a2e`，2026-12-23）
- 背景：用户真机多轮照片（`build/machine_test` 对应照片）：`[hidd]` 面板显示 MCHOSE G3 V2（`3837:418c`）iface 0 为 boot-mouse 类接口（`03:01:02`，ep0x81，d3，mps 64，desc 148/148 B），但报告描述符声明 report ID 2（16 buttons、16-bit 相对 X/Y、wheel、AC 横向滚轮；`lay i0 e81 r0: ptr id 2 body 56b (8 B total) btn@0x5 X 16b@8 [-32768..32767] rel Y 16b@24 [-32768..32767] rel`）。原始报告 9 字节以 `02` 开头（如 `02 00 00 01 00 ...`、`02 01 00 00 00 ...`），解码结果却为 `Mouse dx=1/2/4 dy=0 btn=2` 或 `dx=0 dy=0 btn=2`：用户反馈“每次按键鼠标都往右移动相应 px、移动鼠标无反应、日志并非每次按键都有（`hid-diag` 去重/限量）”。
- 根因：设备在 boot-mouse 接口上仍发送 report-protocol 报告（带 report ID 前缀）。旧 `HidSetup::BootMouse` 仅发 `SET_PROTOCOL(0)` 并用固定 3 字节 `HidMouseDecoder` 读取 `[buttons, dx, dy]`：report[0]=`0x02` 被当成 buttons，report[1..2] 的按钮位被当成 dx（左/右/中键分别产生 dx=1/2/4），真正 X 位移在 report[3..4] 被当成 dy 或忽略，导致点按键即右移、移动鼠标反而 no-event。
- 改动：
  1. `src/kernel/src/drivers/xhci/mod.rs`：把原先仅针对 boot 键盘（含 pointer collection）的“切 report protocol + `HidSetup::Map { boot_iface: true }`”分支扩展为同时覆盖“boot 鼠标但描述符含 report ID 且有指针集合”：`mouse_with_ids = protocol == HID_PROTOCOL_MOUSE && parsed.uses_report_ids() && parsed.has_pointer()`；命中则发 `SET_PROTOCOL wValue=1`、用 `HidMapDecoder` 按 report ID 解码，日志 `[usb] HID boot mouse iface .. ep .. uses report IDs: report protocol (N report(s), max M byte(s))` 与 `[usb] HID mouse (report map) configured: ...`；其他 boot 鼠标（无 report ID 的标准 3 字节报告）仍走原 `BootMouse` 路径。
  2. `src/logic/src/hid.rs`：新增单元测试 `parses_boot_mouse_with_report_ids`，用 G3 V2 描述符（69 B）断言 `report_id=2`、`report_bits=64`、16 按钮、X 16b@16（-32768..32767）、Y 16b@32、`report_len=8`、`max_report_len=9`，`match_report` 只匹配 ID 2。
  3. `src/kernel/src/input/selftest.rs`：新增 5c 段用同一描述符与实拍 9 字节报告断言：`[02 00 00 ff ff 00 00 00 00]` → `dx=-1,dy=0,buttons=0`；按钮字节 `01/02/04` → `dx=0,dy=0,buttons=1/2/4`；拖拽 `[02 01 00 01 00 01 ...]` → `dx=1,dy=1,buttons=1`；按住左键无位移报告为 no-event。
- 验证：
  - `cargo test -p snake-logic`：31 passed / 0 failed；四种特性内核编译 0 警告。
  - `check.ps1 -Parallel 8`（2026-12-23 22:06）：17/17 PASS（15 条 QEMU 链路 + 2 条 ACPI；`usb-apic/usb-legacy/usb-hub` 鼠标像素差 7594/8338/8422；clippy 0 警告、rustfmt 15 文件通过、`check_layers`/`check_fixtures` ok）。
  - 重新生成 `build/SnakeOS-hid-diag.iso`（hid-diag 内核，1,113,080 B KERNEL.ELF）与生产 `build/SnakeOS.iso`（无特性，KERNEL.ELF 623,184 B，SHA-256 前缀 `94ee929f31172c0a`；诊断 ISO 前缀 `4a40402523989751`）。
- 待真机确认：用新 `build/SnakeOS-hid-diag.iso` 复测，启动日志应出现 `[usb] HID boot mouse iface 0 ep 0x81 uses report IDs: report protocol (1 report(s), max 9 byte(s))`、`[usb] HID mouse (report map) configured: iface 0 ep 0x81 ...`，`[hidd]` 面板中鼠标端点解码类型为 map，移动/左右中键/滚轮分别产生正确的 `Mouse dx/dy/buttons` 且不再出现按键导致 dx 跳变。

### 真机 demo 鼠标卡屏修复：相对鼠标事件日志限流（`d034fd9`，2026-12-23）
- 背景：真机复测新诊断 ISO 后鼠标已能正常移动/按键（`fcb0a2e` 生效），但在 demo 中移动鼠标时整个屏幕卡住，直到鼠标静止才跳到最终位置。
- 根因：`KernelHost::on_mouse` 对每个相对鼠标事件都 `kprintln!` + `report!` 写一行日志；`log` 在关中断临界区内扇出到 COM1（38400 波特，每行约 85 字节 ≈ 22 ms 阻塞）与帧缓冲控制台。G3 V2 在高回报率下每秒产生大量报告，demo 循环的 `while let Some(ev) = host.pop_event()` 全部耗在串口阻塞输出上，帧无法刷新、积压事件也无法及时消费；鼠标停止后队列一次性排空，光标跳到最终位置。QEMU 回归因注入事件少且虚拟串口不阻塞而未暴露（`on_pointer_abs` 早已对绝对指针限流并注释了同样原因，相对鼠标漏掉）。
- 改动（`src/kernel/src/ui/demo_host.rs`）：`KernelHost` 新增 `mouse_events`/`mouse_buttons`/`last_mouse_log_us`；`on_mouse` 只在事件序号 ≤2、按钮掩码变化、或距上次日志 ≥1 s 时输出 `[kernel] mouse event` 与 `[report] input.mouse`（与绝对指针路径一致的限流思路）。
- 验证：四种特性组合内核 `cargo check` 0 警告；`check.ps1 -Parallel 8`（2026-12-23 22:15）17/17 PASS（`usb-apic/usb-legacy/usb-hub` 鼠标像素差 8431/8266/8390，`input.mouse` 仍解码出移动与按键事件）；重新生成 `build/SnakeOS-hid-diag.iso`（SHA-256 前缀 `468b9236044b6d98`）与生产 `build/SnakeOS.iso`（生产内核 623,152 B，SHA-256 前缀 `838f4398f5ba7261`）。
- 待真机确认：新 ISO 下 demo 中移动鼠标应流畅无卡屏、光标实时跟随；`[kernel] mouse event` 日志仅在最初两条、按键变化和每秒采样时出现。

### hid-diag 进入 demo 后关闭 `[hidd]` 原始报告日志（`03cb3e1`，2026-12-23）
- 背景：用户真机复测：生产版 demo 鼠标流畅正常，`hid-diag` 版鼠标无反应。两版输入/解码代码相同，唯一差异是 `hid-diag` 在 `on_hid_transfer` 中对指针端点输出 `[hidd]` 原始报告行（COM1 38400 波特 ≈ 22 ms/行、关中断，且每端点最多 6 mov + 6 btn + 3 abs + 3 raw 行）；该日志本用于启动控制台面板，进入 demo 后控制台已隐藏、日志不可见，只会阻塞 demo 循环。另若用户仍在使用 22:07 旧诊断 ISO（未含 `d034fd9` 限流），则仍会每事件写 `[kernel] mouse event` 导致卡死。
- 改动（`src/kernel/src/drivers/xhci/mod.rs`、`src/kernel/src/kernel.rs`）：新增 `hid-diag` 专用 `HID_DIAG_LOGGING: AtomicBool` 与 `set_hid_diag_logging(on)`；`HidEndpoint::diag_observe` 在关闭时直接返回；`enter_demo` 在 `ui::console::hide()` 后调用 `set_hid_diag_logging(false)`，demo 中 `hid-diag` 版行为与生产版一致，启动控制台仍保留 `[hidd]` 面板与原始报告日志。
- 验证：五种特性组合内核 `cargo check` 0 警告；`check.ps1 -Parallel 8`（2026-12-23 22:29）17/17 PASS；重建 `build/SnakeOS-hid-diag.iso`（SHA-256 前缀 `7d96ca04e4d441877889`，诊断内核 1,113,288 B）与生产 `build/SnakeOS.iso`（SHA-256 前缀 `ab77bede07a34e5991c9`，生产内核 623,152 B，无 selftest 字符串）。
- 待真机确认：重新烧录新 `build/SnakeOS-hid-diag.iso` 后 demo 中鼠标应与生产版一致；启动控制台仍可看到 `[hidd]` 面板与 `mov/btn` 原始报告行。
