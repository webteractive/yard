//! Yard's binding over Tailscale's `tsnet` (sharing spec §6): a thin, safe face on the Go
//! archive, and the `yard-tailnet` process's parts (`proxy`, `redirect`, `serve`).

mod ffi;
pub mod proxy;
pub mod redirect;
pub mod serve;

use serde::Deserialize;
use std::ffi::{CStr, CString};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::Path;

/// Why a call into the binding failed: `ytn_last_error`'s text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn last_error() -> Error {
    // SAFETY: ytn_last_error returns a C string Go allocated with C.CString, freed here.
    unsafe { Error(take_string(ffi::ytn_last_error()).unwrap_or_else(|| "the binding failed".into())) }
}

/// Copies and frees a string Go allocated; `None` for null or empty.
unsafe fn take_string(p: *mut libc::c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: p is a NUL-terminated string from C.CString, alive until freed below.
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    // SAFETY: p came from C.malloc (C.CString) and is freed exactly once.
    unsafe { ffi::ytn_free(p.cast()) };
    (!s.is_empty()).then_some(s)
}

fn cstring(s: &str, what: &str) -> Result<CString> {
    CString::new(s).map_err(|_| Error(format!("{what} has a NUL byte")))
}

/// What a node starts from.
pub struct StartArgs<'a> {
    pub hostname: &'a str,
    pub dir: &'a Path,
    pub udp_port: u16,
    /// The node state yardd kept (`None` the first time).
    pub state: Option<&'a [u8]>,
}

/// tsnet's status, as the binding reports it. Its Debug leaves out the sign-in link.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct RawStatus {
    pub backend_state: String,
    #[serde(default)]
    pub auth_url: String,
    #[serde(default)]
    pub dns_name: String,
    #[serde(default)]
    pub key_expiry: Option<String>,
}

impl std::fmt::Debug for RawStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawStatus")
            .field("backend_state", &self.backend_state)
            .field("auth_url", &if self.auth_url.is_empty() { "" } else { "<login link>" })
            .field("dns_name", &self.dns_name)
            .field("key_expiry", &self.key_expiry)
            .finish()
    }
}

/// One tsnet node. Closed on drop.
pub struct Node {
    handle: i64,
}

impl Node {
    pub fn start(args: &StartArgs) -> Result<Node> {
        let host = cstring(args.hostname, "the hostname")?;
        let dir = cstring(&args.dir.to_string_lossy(), "the state directory")?;
        let (ptr, len) = args.state.map_or((std::ptr::null(), 0), |s| (s.as_ptr(), s.len()));
        // SAFETY: the strings and the state slice outlive the call; Go copies what it keeps.
        let handle = unsafe { ffi::ytn_start(host.as_ptr(), dir.as_ptr(), args.udp_port, ptr, len) };
        if handle <= 0 { Err(last_error()) } else { Ok(Node { handle }) }
    }

    pub fn status(&self) -> Result<RawStatus> {
        // SAFETY: the handle is live until drop; the string is freed by take_string.
        let json = unsafe { take_string(ffi::ytn_status(self.handle)) }.ok_or_else(last_error)?;
        serde_json::from_str(&json).map_err(|e| Error(format!("the binding's status does not read: {e}")))
    }

    /// The node state, when it changed since write `after`: its sequence and the blob.
    pub fn take_persist(&self, after: u64) -> Option<(u64, Vec<u8>)> {
        let (mut out, mut len, mut seq) = (std::ptr::null_mut(), 0, 0);
        // SAFETY: the out-pointers are valid; a returned buffer came from C.CBytes and is
        // copied, then freed once.
        unsafe {
            if ffi::ytn_take_persist(self.handle, after, &mut out, &mut len, &mut seq) != 1 || out.is_null() {
                return None;
            }
            let blob = std::slice::from_raw_parts(out, len).to_vec();
            ffi::ytn_free(out.cast());
            Some((seq, blob))
        }
    }

    /// Listens on the tailnet only; `tls` ends TLS with the device's ts.net certificate. It
    /// waits for the node to be running.
    pub fn listen(&self, port: u16, tls: bool) -> Result<Listener> {
        // SAFETY: plain values.
        let id = unsafe { ffi::ytn_listen(self.handle, port, i32::from(tls)) };
        if id <= 0 { Err(last_error()) } else { Ok(Listener { id }) }
    }

    pub fn logout(&self) -> Result<()> {
        // SAFETY: plain value.
        if unsafe { ffi::ytn_logout(self.handle) } == 0 { Ok(()) } else { Err(last_error()) }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        // SAFETY: the handle is closed once.
        unsafe { ffi::ytn_close(self.handle) }
    }
}

/// A tailnet listener.
pub struct Listener {
    id: i64,
}

impl Listener {
    /// Blocks for the next visitor: a socket carrying their bytes (TLS ended) and their
    /// tailnet address (`100.x.y.z:51234`).
    pub fn accept(&self) -> Result<(OwnedFd, String)> {
        let (mut fd, mut remote) = (-1, std::ptr::null_mut());
        // SAFETY: the out-pointers are valid; fd is ours to own, remote is freed by take_string.
        unsafe {
            if ffi::ytn_accept(self.id, &mut fd, &mut remote) != 0 || fd < 0 {
                return Err(last_error());
            }
            let remote = take_string(remote).unwrap_or_default();
            Ok((OwnedFd::from_raw_fd(fd), remote))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The archive links and an error crosses the boundary, with no network.
    #[test]
    fn binding_links_and_reports_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let args = StartArgs { hostname: "", dir: dir.path(), udp_port: 0, state: None };
        let e = Node::start(&args).err().expect("an empty hostname is refused");
        assert!(e.0.contains("hostname is empty"), "{e}");
    }

    #[test]
    fn a_status_never_prints_its_login_link() {
        let raw = RawStatus {
            backend_state: "NeedsLogin".into(),
            auth_url: "https://login.tailscale.com/a/1f2e".into(),
            dns_name: String::new(),
            key_expiry: None,
        };
        let shown = format!("{raw:?}");
        assert!(!shown.contains("1f2e") && shown.contains("NeedsLogin"), "{shown}");
    }

    #[test]
    fn a_garbled_state_is_refused_before_tsnet_starts() {
        let dir = tempfile::tempdir().unwrap();
        let args =
            StartArgs { hostname: "x-k7m2q9", dir: dir.path(), udp_port: 0, state: Some(b"{not json") };
        let e = Node::start(&args).err().expect("a garbled state is refused");
        assert!(e.0.contains("does not read"), "{e}");
    }
}
