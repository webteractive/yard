//! The share node key in the login Keychain (sharing spec §6): one generic password per site,
//! service `dev.more.yard.tailnet`, written and read only by yardd. yardd calls the Keychain API
//! (Security.framework), so no process's arguments ever carry the state and its size has no
//! limit. A `security` other than the system's (tests, `YARD_SECURITY`) is run instead, through
//! `security -i` on stdin.

use base64::Engine;
use security_framework::passwords::{self, PasswordOptions};
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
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

/// The system's `security`, which yardd never runs for the node state: the API stands in for it.
pub const SYSTEM_SECURITY: &str = "/usr/bin/security";

/// The node store for yardd's `security`: the Keychain API for the system's, else that program.
pub fn node_store(security: &Path) -> Arc<dyn NodeStore> {
    if uses_api(security) {
        Arc::new(Keychain { calls: Calls::new(API_WAIT) })
    } else {
        Arc::new(SecurityTool { security: security.to_path_buf() })
    }
}

fn uses_api(security: &Path) -> bool {
    security == Path::new(SYSTEM_SECURITY)
}

/// The login Keychain through Security.framework. An item it writes trusts yardd's own code
/// signature, so a dev build's first read or write after a rebuild opens a macOS dialog asking
/// for the keychain password, and the call waits until it is answered.
pub struct Keychain {
    calls: Calls,
}

/// How long the monitor waits for one Keychain call before it reports the share as waiting.
const API_WAIT: Duration = Duration::from_secs(10);

type Answer = Result<Option<Vec<u8>>, YardError>;

/// What a Keychain call does, so a call left waiting is matched with the same call asked again.
#[derive(Debug, Clone, PartialEq)]
enum Op {
    Read,
    Write(Vec<u8>),
    Delete,
}

/// Runs each Keychain call on its own thread and waits up to `wait` for it. A call still out
/// after that (a dialog nobody has answered) is left running, never started twice for the same
/// site, and its answer goes to the next identical call; until then that site's calls report
/// that they are waiting, and other sites' calls go ahead.
struct Calls {
    wait: Duration,
    out: Mutex<HashMap<String, (Op, mpsc::Receiver<Answer>)>>,
}

fn waiting() -> YardError {
    YardError::new(
        ErrorCode::Internal,
        "waiting for Keychain access: answer the macOS dialog asking for yardd's access to the \
         share's node state (your login password, then Always Allow)",
    )
}

impl Calls {
    fn new(wait: Duration) -> Self {
        Calls { wait, out: Mutex::new(HashMap::new()) }
    }

    fn run(&self, site: &str, op: Op, call: impl FnOnce() -> Answer + Send + 'static) -> Answer {
        {
            let mut out = self.out.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((earlier, rx)) = out.get(site) {
                match rx.try_recv() {
                    Err(TryRecvError::Empty) => return Err(waiting()),
                    Ok(answer) => {
                        let same = *earlier == op;
                        out.remove(site);
                        if same {
                            return answer;
                        }
                    }
                    Err(TryRecvError::Disconnected) => {
                        out.remove(site);
                    }
                }
            }
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(call());
        });
        match rx.recv_timeout(self.wait) {
            Ok(answer) => answer,
            Err(RecvTimeoutError::Timeout) => {
                self.out.lock().unwrap_or_else(PoisonError::into_inner).insert(site.to_string(), (op, rx));
                Err(waiting())
            }
            Err(RecvTimeoutError::Disconnected) => Err(failed("reach", "the call ended without an answer")),
        }
    }
}

/// The Keychain API's status for an item that is not there (`errSecItemNotFound`).
const API_NOT_FOUND: i32 = -25300;

fn api_failed(what: &str, e: security_framework::base::Error) -> YardError {
    failed(what, e.message().unwrap_or_else(|| format!("OSStatus {}", e.code())))
}

impl NodeStore for Keychain {
    fn read(&self, site: &str) -> Result<Option<Vec<u8>>, YardError> {
        check_site(site)?;
        let account = site.to_string();
        self.calls.run(site, Op::Read, move || {
            match passwords::generic_password(PasswordOptions::new_generic_password(
                KEYCHAIN_SERVICE,
                &account,
            )) {
                Ok(blob) => Ok(Some(blob)),
                Err(e) if e.code() == API_NOT_FOUND => Ok(None),
                Err(e) => Err(api_failed("read", e)),
            }
        })
    }

    fn write(&self, site: &str, blob: &[u8]) -> Result<(), YardError> {
        check_site(site)?;
        let (account, data) = (site.to_string(), blob.to_vec());
        self.calls
            .run(site, Op::Write(blob.to_vec()), move || {
                passwords::set_generic_password(KEYCHAIN_SERVICE, &account, &data)
                    .map(|()| None)
                    .map_err(|e| api_failed("save", e))
            })
            .map(|_| ())
    }

    fn delete(&self, site: &str) -> Result<(), YardError> {
        check_site(site)?;
        let account = site.to_string();
        self.calls
            .run(site, Op::Delete, move || {
                match passwords::delete_generic_password(KEYCHAIN_SERVICE, &account) {
                    Err(e) if e.code() != API_NOT_FOUND => Err(api_failed("delete", e)),
                    _ => Ok(None),
                }
            })
            .map(|_| ())
    }
}

/// A `security` program other than the system's (the tests' fake), run per call.
pub struct SecurityTool {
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

impl SecurityTool {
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

impl NodeStore for SecurityTool {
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
        // written; nothing goes through a shell. security -i ends at end of input (it has no
        // quit) and reads lines of about 4 KB at most.
        let script = format!("add-generic-password -U -s {KEYCHAIN_SERVICE} -a {site} -w {encoded}\n");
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

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    fn counted(n: &Arc<AtomicUsize>, blob: &'static [u8]) -> impl FnOnce() -> Answer + Send + 'static {
        let n = n.clone();
        move || {
            n.fetch_add(1, Ordering::SeqCst);
            Ok(Some(blob.to_vec()))
        }
    }

    #[test]
    fn a_quick_call_answers_at_once() {
        let calls = Calls::new(Duration::from_secs(5));
        let n = Arc::new(AtomicUsize::new(0));
        assert_eq!(calls.run("blog", Op::Read, counted(&n, b"x")).unwrap(), Some(b"x".to_vec()));
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_waiting_call_is_left_running_and_not_repeated() {
        let calls = Calls::new(Duration::from_millis(50));
        let (release, gate) = mpsc::channel::<()>();
        let first = calls.run("blog", Op::Read, move || {
            let _ = gate.recv();
            Ok(Some(b"kept".to_vec()))
        });
        let e = first.unwrap_err();
        assert!(e.message.contains("waiting for Keychain access"), "{}", e.message);
        // Asked again while the first is out (a dialog nobody answered): no second call.
        let n = Arc::new(AtomicUsize::new(0));
        let e = calls.run("blog", Op::Read, counted(&n, b"new")).unwrap_err();
        assert!(e.message.contains("waiting for Keychain access"), "{}", e.message);
        assert_eq!(n.load(Ordering::SeqCst), 0);
        // Another site is not held up by it.
        assert_eq!(calls.run("shop", Op::Read, counted(&n, b"s")).unwrap(), Some(b"s".to_vec()));
        // Once answered, the same call takes the first one's result.
        release.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(calls.run("blog", Op::Read, counted(&n, b"new")).unwrap(), Some(b"kept".to_vec()));
        assert_eq!(n.load(Ordering::SeqCst), 1, "only shop's call ran");
    }

    #[test]
    fn a_different_call_after_a_finished_one_runs_anew() {
        let calls = Calls::new(Duration::from_millis(50));
        let (release, gate) = mpsc::channel::<()>();
        let _ = calls.run("blog", Op::Write(b"one".to_vec()), move || {
            let _ = gate.recv();
            Ok(None)
        });
        release.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let n = Arc::new(AtomicUsize::new(0));
        calls.run("blog", Op::Write(b"two".to_vec()), counted(&n, b"")).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_system_security_means_the_keychain_api() {
        assert!(uses_api(Path::new(SYSTEM_SECURITY)));
        assert!(!uses_api(Path::new("/fake/security")));
        assert!(!uses_api(Path::new("/usr/bin/security2")));
    }
}
