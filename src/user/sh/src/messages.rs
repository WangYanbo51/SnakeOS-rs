//! Only shell UI text belongs here. Paths, data, and errno names stay intact.
use snake_user_libc::errno::*;
use snake_user_liblocale::{Locale, Message};

const fn pair(en: &'static str, zh: &'static str) -> Message {
    Message { en, zh: Some(zh) }
}

pub const WELCOME: Message = pair(
    "SnakeOS sh - type help\n",
    "SnakeOS sh - 输入 help 查看帮助\n",
);
pub const HELP: Message = pair(
    "Pipes |  redirects < > >>  lists ; && ||  quotes ' \" \\\n\
     Tab completes, arrows edit, Ctrl+R searches, Ctrl+L clears\n\
     Try ls /BIN, mkdir /tmp/test, snake, gfxtest or myapp | cat\n\
     Language selection with locale zh_CN or locale en_US\n\
     Resident shell: poweroff or shutdown turns off the machine, reboot restarts it\n",
    "管道 |  重定向 < > >>  命令列表 ; && ||  引号与转义 ' \" \\\n\
     Tab 补全，方向键编辑，Ctrl+R 搜索历史，Ctrl+L 清屏\n\
     试试 ls /BIN、mkdir /tmp/test、snake、gfxtest 或 myapp | cat\n\
     输入 locale zh_CN 或 locale en_US 切换语言\n\
     常驻 Shell 中输入 poweroff 或 shutdown 关机，reboot 重启\n",
);
pub const POWER_OFF: Message = pair("Powering off...\n", "正在关机...\n");
pub const REBOOT: Message = pair("Rebooting...\n", "正在重启...\n");
pub const SLEEPING: Message = pair("sleeping\n", "休眠中\n");
pub const INTERRUPTED: Message = pair("interrupted\n", "已中断\n");
pub const FAULT: Message = pair("program fault\n", "程序异常终止\n");
pub const EXIT: Message = pair("shell exit\n", "退出 Shell\n");
pub const SYNTAX: Message = pair("syntax error\n", "语法错误\n");
pub const BUILTIN: Message = pair(" is a shell builtin\n", " 是 Shell 内建命令\n");
pub const DIRECTORY: Message = pair("directory ", "目录 ");
pub const FILE: Message = pair("file ", "文件 ");
pub const DEVICE: Message = pair("device ", "设备 ");
pub const BYTES: Message = pair(" bytes\n", " 字节\n");
pub const SECONDS: Message = pair(" s\n", " 秒\n");

pub fn error_suffix(locale: Locale, code: Errno) -> &'static [u8] {
    let zh = match code {
        ENOENT => " 文件或目录不存在\n",
        EINVAL => " 参数无效\n",
        ENOTSUP => " 当前环境不支持该操作\n",
        E2BIG => " 参数过多或过长\n",
        ENOEXEC => " 无法执行该文件\n",
        EIO => " 输入输出错误\n",
        EACCES | EPERM => " 权限不足\n",
        ENOMEM => " 内存不足\n",
        EEXIST => " 文件已存在\n",
        ENOTDIR => " 路径不是目录\n",
        EISDIR => " 路径是目录\n",
        EROFS => " 只读文件系统\n",
        ENOSPC => " 空间不足\n",
        EFBIG => " 文件过大\n",
        ENAMETOOLONG => " 文件名过长\n",
        EPIPE => " 管道已断开\n",
        _ => return b"\n",
    };
    locale.get(pair("\n", zh))
}
