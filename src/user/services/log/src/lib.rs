//! Log service v1: APPEND carries one UTF-8 line without terminator.
//! RESULT carries zero or a positive SnakeOS errno as a little-endian i32.
#![no_std]
pub const APPEND: u8 = 1;
pub const RESULT: u8 = 2;
pub const SERVER: &[u8] = b"/BIN/LOGD.ELF";
pub const LOG: &[u8] = b"/tmp/logd.log";
