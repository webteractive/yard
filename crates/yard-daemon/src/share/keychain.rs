//! The share node key in the login Keychain (sharing spec §6): one generic password per site,
//! service `dev.more.yard.tailnet`, written and read only by yardd through `security`. The
//! state goes to `security -i` on stdin, so no process's arguments ever carry it.

use base64::Engine;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use yard_core::share::KEYCHAIN_SERVICE;
use yard_proto::{ErrorCode, YardError};

/// Where a share's node state is kept. yardd's is [`Keychain`]; tests give it a fake
/// `security`.
pub trait NodeStore: Send + Sync {
    fn read(&self, site: &str) -> Result<Option<Vec<u8>>, YardError>;
    fn write(&self, site: &str, blob: &[u8]) -> Result<(), YardError>;
    fn delete(&self, site: &str) -> Result<(), YardError>;
}

/// The login Keychain through `security` (`/usr/bin/security` outside tests).
pub struct Keychain {
    pub security: PathBuf,
}

/// `security`'s exit status for an item that is not there.
const NOT_FOUND: i32 = 44;

/// How long one `security` run may take; a locked Keychain's prompt or a stalled
/// securityd would otherwise hold the share monitor.
const TIMEOUT: Duration = Duration::from_secs(10);

fn failed(what: &str, why: impl std::fmt::Display) -> YardError {
    YardError::new(
        ErrorCode::Internal,
        format!("could not {what} the share's node state in the Keychain: {why}"),
    )
    .with_hint("check that the login keychain is unlocked (Keychain Access)")
}

/// Only a site name (a host label: letters, digits, `-` and `.`) names an item, so a name is
/// always one word on `security -i`'s command line.
fn check_site(site: &str) -> Result<(), YardError> {
    if yard_core::sites::is_site_name(site) {
        Ok(())
    } else {
        Err(YardError::new(ErrorCode::InvalidArgument, format!("{site:?} is not a site name")))
    }
}

impl Keychain {
    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.security);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        // SAFETY: the hook makes only async-signal-safe calls.
        unsafe { cmd.pre_exec(crate::fds::cloexec_inherited) };
        crate::fds::settle_before_fork();
        cmd
    }

    fn run(&self, mut cmd: Command, stdin: Option<&[u8]>, what: &str) -> Result<Output, YardError> {
        cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
        let mut child = cmd.spawn().map_err(|e| failed(what, e))?;
        if let Some(input) = stdin {
            let mut pipe = child.stdin.take().ok_or_else(|| failed(what, "no stdin"))?;
            pipe.write_all(input).map_err(|e| failed(what, e))?;
        }
        wait(child, what)
    }
}

/// Waits up to [`TIMEOUT`], killing a `security` that does not finish.
fn wait(mut child: Child, what: &str) -> Result<Output, YardError> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().map_err(|e| failed(what, e)),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failed(what, "security did not answer"));
            }
            Err(e) => return Err(failed(what, e)),
        }
    }
}

impl NodeStore for Keychain {
    fn read(&self, site: &str) -> Result<Option<Vec<u8>>, YardError> {
        check_site(site)?;
        let mut cmd = self.command();
        cmd.args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-a", site, "-w"]);
        let out = self.run(cmd, None, "read")?;
        match out.status.code() {
            Some(0) => {}
            Some(NOT_FOUND) => return Ok(None),
            _ => return Err(failed("read", String::from_utf8_lossy(&out.stderr).trim())),
        }
        let text = String::from_utf8_lossy(&out.stdout);
        base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .map(Some)
            .map_err(|_| failed("read", "the item is not Yard's"))
    }

    fn write(&self, site: &str, blob: &[u8]) -> Result<(), YardError> {
        check_site(site)?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(blob);
        // The site is one word (check_site) and base64 has no spaces, so the line splits as
        // written; nothing goes through a shell.
        let script = format!("add-generic-password -U -s {KEYCHAIN_SERVICE} -a {site} -w {encoded}\nquit\n");
        let mut cmd = self.command();
        cmd.arg("-i");
        let out = self.run(cmd, Some(script.as_bytes()), "save")?;
        if !out.status.success() {
            return Err(failed("save", String::from_utf8_lossy(&out.stderr).trim()));
        }
        // security -i can exit 0 when the command inside it failed: read it back.
        match self.read(site)? {
            Some(saved) if saved == blob => Ok(()),
            _ => Err(failed("save", "the item did not change")),
        }
    }

    fn delete(&self, site: &str) -> Result<(), YardError> {
        check_site(site)?;
        let mut cmd = self.command();
        cmd.args(["delete-generic-password", "-s", KEYCHAIN_SERVICE, "-a", site]);
        let out = self.run(cmd, None, "delete")?;
        match out.status.code() {
            Some(0 | NOT_FOUND) => Ok(()),
            _ => Err(failed("delete", String::from_utf8_lossy(&out.stderr).trim())),
        }
    }
}
