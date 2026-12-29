# Live 登录

默认 `SnakeOS.iso` 直接进入 root Shell。需要登录时，在仓库根目录运行以下命令。首次构建需联网缓存用户态依赖，后续构建可离线。

```powershell
. .\scripts\env.ps1
cargo fetch --locked --manifest-path src/user/Cargo.toml --target x86_64-unknown-none
python tools/mkaccounts.py build/accounts.db
.\scripts\make-iso.ps1 -Accounts build/accounts.db
```

依次为 `root` 和 `guest` 设置不同的密码，各 15–64 个可打印 ASCII 字符。工具不覆盖已有文件。运行 `.\scripts\run.ps1 login` 启动 `build/SnakeOS-login.iso`，在 `login:` 输入账户名，密码不回显。用 `whoami` 核对身份，`logout` 或 `exit` 返回该终端的登录提示。另一终端独立登录。仅 root 可请求关机或重启。

登录版仅支持只读 Live。`/.accounts` 为 root 只读，格式为 `SNAKEAC1` 加 root、guest 各一条记录，每条包含 16 字节随机盐和 32 字节 PBKDF2-HMAC-SHA256 验证值（600,000 轮）。失败重试间隔从 1 秒增至最多 8 秒。镜像持有者可以离线读取验证值，请保管好账户文件、打包目录和 ISO。登录不保护启动介质或磁盘数据。

## 恢复与验证

账户库缺失或格式错误时，登录程序拒绝启动 Shell，PID 1 连续启动失败后回到内核诊断控制台。忘记密码时，在可信主机上改用新文件名重新生成账户库并重制镜像。需要独立维护环境时使用可信的默认 Live 介质。

构建生产镜像后运行 `python scripts/check_login.py`。测试复用现有内核、加载器和用户 ELF，在临时目录中生成随机账户和测试 ISO，验证登录、权限、注销、错误恢复和默认直启。
