//! The Go archive's C API (`go/binding.go`). Only `lib.rs` calls these.

use libc::{c_char, c_int, c_void, size_t};

unsafe extern "C" {
    pub fn ytn_start(
        hostname: *const c_char,
        dir: *const c_char,
        udp_port: u16,
        state: *const u8,
        len: size_t,
    ) -> i64;
    pub fn ytn_status(h: i64) -> *mut c_char;
    pub fn ytn_take_persist(h: i64, after: u64, out: *mut *mut u8, len: *mut size_t, seq: *mut u64) -> c_int;
    pub fn ytn_listen(h: i64, port: u16, tls: c_int) -> i64;
    pub fn ytn_accept(listener: i64, fd: *mut c_int, remote: *mut *mut c_char) -> c_int;
    pub fn ytn_logout(h: i64) -> c_int;
    pub fn ytn_close(h: i64);
    pub fn ytn_free(p: *mut c_void);
    pub fn ytn_last_error() -> *mut c_char;
}
