use snake_user_libc::errno::*;
use snake_user_liblocale::{Locale, Message};

const fn pair(en: &'static str, zh: &'static str) -> Message {
    Message { en, zh: Some(zh) }
}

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
