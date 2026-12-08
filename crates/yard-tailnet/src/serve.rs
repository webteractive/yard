//! The control socket and the accept loops (sharing spec §6). The node sits behind a trait,
//! so tests run a fake one.

use crate::RawStatus;
use base64::Engine;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::sync::{Mutex, Notify};
use yard_core::share::control::{NodeState, NodeStatus, Persist, Reply, Request};
use yard_core::share::valid_login_url;

/// A started node, as `serve` uses it: the real binding or a test's fake.
pub trait TailnetNode: Send + Sync + 'static {
    fn status(&self) -> Result<RawStatus, String>;
    fn take_persist(&self, after: u64) -> Option<(u64, Vec<u8>)>;
    fn listen(&self, port: u16, tls: bool) -> Result<Box<dyn Accept>, String>;
    fn logout(&self) -> Result<(), String>;
}

/// A tailnet listener: blocks for the next visitor.
pub trait Accept: Send + Sync + 'static {
    fn accept(&self) -> Result<(OwnedFd, String), String>;
}

/// Starts the node from the state yardd sent with `init`.
pub type Starter = Box<dyn FnOnce(Option<Vec<u8>>) -> Result<Box<dyn TailnetNode>, String> + Send>;

pub struct Config {
    /// nginx's loopback listener for the share.
    pub origin: u16,
    /// How often to look for the node running before listening.
    pub dns_wait: Duration,
    /// How long to wait before trying a listen that failed again.
    pub listen_retry: Duration,
}

impl TailnetNode for crate::Node {
    fn status(&self) -> Result<RawStatus, String> {
        crate::Node::status(self).map_err(|e| e.0)
    }
    fn take_persist(&self, after: u64) -> Option<(u64, Vec<u8>)> {
        crate::Node::take_persist(self, after)
    }
    fn listen(&self, port: u16, tls: bool) -> Result<Box<dyn Accept>, String> {
        crate::Node::listen(self, port, tls).map(|l| Box::new(l) as Box<dyn Accept>).map_err(|e| e.0)
    }
    fn logout(&self) -> Result<(), String> {
        crate::Node::logout(self).map_err(|e| e.0)
    }
}

impl Accept for crate::Listener {
    fn accept(&self) -> Result<(OwnedFd, String), String> {
        crate::Listener::accept(self).map_err(|e| e.0)
    }
}

/// What tsnet's backend state means for a share. A login link is passed on only when it is
/// Tailscale's own.
pub fn node_state(raw: &RawStatus) -> NodeState {
    match raw.backend_state.as_str() {
        "NeedsLogin" => NodeState::NeedsLogin,
        "NeedsMachineAuth" => NodeState::NeedsApproval,
        "Running" => NodeState::Running,
        "Starting" | "NoState" | "" => NodeState::Starting,
        "Stopped" => NodeState::Failed { reason: "the device was stopped".into() },
        other => NodeState::Failed { reason: format!("the device is {other}") },
    }
}

/// Binds the control socket, user-only, removing one a crashed run left.
pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

struct Shared {
    starter: Option<Starter>,
    node: Option<Arc<dyn TailnetNode>>,
    /// The last write yardd acknowledged with `saved`.
    acked: u64,
    /// Why listening failed (HTTPS off in the tailnet, say).
    failed: Option<String>,
    dns_name: Option<String>,
}

/// Answers the control socket until `logout`, and serves visitors once the node runs.
pub async fn serve(control: UnixListener, starter: Starter, config: Config) {
    let shared = Arc::new(Mutex::new(Shared {
        starter: Some(starter),
        node: None,
        acked: 0,
        failed: None,
        dns_name: None,
    }));
    let config = Arc::new(config);
    let done = Arc::new(Notify::new());
    loop {
        tokio::select! {
            conn = control.accept() => {
                let Ok((conn, _)) = conn else { continue };
                tokio::spawn(control_conn(conn, shared.clone(), config.clone(), done.clone()));
            }
            () = done.notified() => return,
        }
    }
}

async fn control_conn(conn: UnixStream, shared: Arc<Mutex<Shared>>, config: Arc<Config>, done: Arc<Notify>) {
    let mut conn = BufReader::new(conn);
    let mut line = String::new();
    loop {
        line.clear();
        match conn.read_line(&mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let (reply, exit) = match serde_json::from_str::<Request>(&line) {
            Ok(req) => answer(req, &shared, &config).await,
            Err(e) => (Reply::Error { message: format!("the request does not read: {e}") }, false),
        };
        let Ok(mut text) = serde_json::to_string(&reply) else { return };
        text.push('\n');
        if conn.get_mut().write_all(text.as_bytes()).await.is_err() {
            return;
        }
        if exit {
            done.notify_one();
            return;
        }
    }
}

async fn answer(req: Request, shared: &Arc<Mutex<Shared>>, config: &Arc<Config>) -> (Reply, bool) {
    match req {
        Request::Init { state } => (init(state, shared, config).await, false),
        Request::Status => (Reply::Status(status(shared).await), false),
        Request::Saved { seq } => {
            let mut s = shared.lock().await;
            s.acked = s.acked.max(seq);
            (Reply::Ok, false)
        }
        Request::Logout => {
            let node = shared.lock().await.node.clone();
            let Some(node) = node else {
                return (Reply::Error { message: "the device has not started".into() }, false);
            };
            match tokio::task::spawn_blocking(move || node.logout()).await {
                Ok(Ok(())) => {
                    eprintln!("yard-tailnet: signed out");
                    (Reply::Ok, true)
                }
                Ok(Err(e)) => (Reply::Error { message: e }, false),
                Err(e) => (Reply::Error { message: e.to_string() }, false),
            }
        }
    }
}

async fn init(state: Option<String>, shared: &Arc<Mutex<Shared>>, config: &Arc<Config>) -> Reply {
    let mut s = shared.lock().await;
    let Some(starter) = s.starter.take() else { return Reply::Ok };
    let blob = match state.map(|b| base64::engine::general_purpose::STANDARD.decode(b)).transpose() {
        Ok(blob) => blob,
        Err(_) => {
            s.starter = Some(starter);
            return Reply::Error { message: "the node state is not base64".into() };
        }
    };
    match tokio::task::spawn_blocking(move || starter(blob)).await {
        Ok(Ok(node)) => {
            let node: Arc<dyn TailnetNode> = Arc::from(node);
            s.node = Some(node.clone());
            drop(s);
            tokio::spawn(listen_when_running(node, shared.clone(), config.clone()));
            Reply::Ok
        }
        Ok(Err(e)) => {
            s.failed = Some(e.clone());
            Reply::Error { message: e }
        }
        Err(e) => Reply::Error { message: e.to_string() },
    }
}

async fn status(shared: &Arc<Mutex<Shared>>) -> NodeStatus {
    let (node, acked, failed) = {
        let s = shared.lock().await;
        (s.node.clone(), s.acked, s.failed.clone())
    };
    let empty =
        |state| NodeStatus { state, login_url: None, dns_name: None, key_expiry: None, persist: None };
    let Some(node) = node else {
        return empty(failed.map_or(NodeState::Starting, |reason| NodeState::Failed { reason }));
    };
    let asked = node.clone();
    let raw = match tokio::task::spawn_blocking(move || (asked.status(), asked.take_persist(acked))).await {
        Ok(r) => r,
        Err(e) => return empty(NodeState::Failed { reason: e.to_string() }),
    };
    let persist = raw
        .1
        .map(|(seq, blob)| Persist { seq, state: base64::engine::general_purpose::STANDARD.encode(blob) });
    let raw = match raw.0 {
        Ok(raw) => raw,
        Err(reason) => return NodeStatus { persist, ..empty(NodeState::Failed { reason }) },
    };
    let mut state = node_state(&raw);
    if let (NodeState::Running, Some(reason)) = (&state, failed) {
        state = NodeState::Failed { reason };
    }
    let login_url =
        (state == NodeState::NeedsLogin && valid_login_url(&raw.auth_url)).then(|| raw.auth_url.clone());
    let dns_name = Some(raw.dns_name.trim_end_matches('.').to_string()).filter(|d| !d.is_empty());
    if let Some(d) = &dns_name {
        shared.lock().await.dns_name = Some(d.clone());
    }
    NodeStatus { state, login_url, dns_name, key_expiry: raw.key_expiry, persist }
}

/// Once the node runs, listens on 443 (TLS) and 80 and serves visitors until the process ends.
async fn listen_when_running(node: Arc<dyn TailnetNode>, shared: Arc<Mutex<Shared>>, config: Arc<Config>) {
    loop {
        let asked = node.clone();
        if let Ok(Ok(raw)) = tokio::task::spawn_blocking(move || asked.status()).await
            && node_state(&raw) == NodeState::Running
        {
            let name = raw.dns_name.trim_end_matches('.').to_string();
            shared.lock().await.dns_name = Some(name).filter(|n| !n.is_empty());
            break;
        }
        tokio::time::sleep(config.dns_wait).await;
    }
    // A listen fails when the tailnet has HTTPS certificates or MagicDNS off; the share reports
    // failed with tsnet's reason and tries again, so turning them on needs no restart.
    for (port, tls) in [(443, true), (80, false)] {
        loop {
            let asked = node.clone();
            let listened = tokio::task::spawn_blocking(move || asked.listen(port, tls))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            match listened {
                Ok(listener) => {
                    eprintln!("yard-tailnet: listening on the tailnet on {port}");
                    shared.lock().await.failed = None;
                    accept_loop(listener, port, shared.clone(), config.clone());
                    break;
                }
                Err(reason) => {
                    let reason = format!("listening on {port} failed: {reason}");
                    eprintln!("yard-tailnet: {reason}; trying again in {}s", config.listen_retry.as_secs());
                    shared.lock().await.failed = Some(reason);
                    tokio::time::sleep(config.listen_retry).await;
                }
            }
        }
    }
}

/// Accepts on a thread of its own (the binding's accept blocks) and hands each visitor to a
/// task: 443 is forwarded to nginx, 80 redirected.
fn accept_loop(listener: Box<dyn Accept>, port: u16, shared: Arc<Mutex<Shared>>, config: Arc<Config>) {
    let runtime = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        let mut failures = AcceptFailures::default();
        loop {
            match listener.accept() {
                Ok((fd, visitor)) => {
                    failures.succeeded();
                    let (shared, config) = (shared.clone(), config.clone());
                    runtime.spawn(async move {
                        let Ok(stream) = visitor_stream(fd) else { return };
                        if port == 80 {
                            let name = shared.lock().await.dns_name.clone().unwrap_or_default();
                            redirect(stream, &name).await;
                        } else if let Err(e) = forward(stream, &visitor, port, config.origin).await {
                            eprintln!("yard-tailnet: a visitor's connection ended: {e}");
                        }
                    });
                }
                Err(e) => {
                    let (log, wait) = failures.failed(&e);
                    if log {
                        eprintln!("yard-tailnet: accepting on {port} failed: {e}");
                    }
                    std::thread::sleep(wait);
                }
            }
        }
    });
}

/// A run of failed accepts: a listener closed as the process ends fails every accept at once,
/// so each new reason is logged once and the wait doubles from 200 ms to 5 s, until a visitor
/// is accepted again.
#[derive(Default)]
struct AcceptFailures {
    last: Option<String>,
    wait: Duration,
}

impl AcceptFailures {
    const FIRST: Duration = Duration::from_millis(200);
    const MOST: Duration = Duration::from_secs(5);

    /// Whether to log `reason`, and how long to wait before the next accept.
    fn failed(&mut self, reason: &str) -> (bool, Duration) {
        let log = self.last.as_deref() != Some(reason);
        self.last = Some(reason.to_string());
        self.wait = if self.wait.is_zero() { Self::FIRST } else { (self.wait * 2).min(Self::MOST) };
        (log, self.wait)
    }

    fn succeeded(&mut self) {
        *self = Self::default();
    }
}

fn visitor_stream(fd: OwnedFd) -> std::io::Result<UnixStream> {
    let std = std::os::unix::net::UnixStream::from(fd);
    std.set_nonblocking(true)?;
    UnixStream::from_std(std)
}

/// Opens nginx's share listener, names the visitor in a PROXY header, and splices the two.
async fn forward(mut visitor: UnixStream, address: &str, port: u16, origin: u16) -> std::io::Result<()> {
    let header = crate::proxy::header(address, port).map_err(std::io::Error::other)?;
    let mut nginx = TcpStream::connect(("127.0.0.1", origin)).await?;
    nginx.write_all(header.as_bytes()).await?;
    tokio::io::copy_bidirectional(&mut visitor, &mut nginx).await?;
    Ok(())
}

async fn redirect(mut visitor: UnixStream, dns_name: &str) {
    if !yard_core::tunnel::valid_host(dns_name) {
        return;
    }
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    let read = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match visitor.read(&mut buf).await {
                Ok(0) | Err(_) => return None,
                Ok(n) => head.extend_from_slice(&buf[..n]),
            }
            if let Some(r) = crate::redirect::response(&head, dns_name) {
                return Some(r);
            }
            if head.len() >= crate::redirect::MAX_LINE {
                return None;
            }
        }
    });
    if let Ok(Some(response)) = read.await {
        let _ = visitor.write_all(&response).await;
        let _ = visitor.shutdown().await;
    }
}

/// base64 of a test's bytes.
#[cfg(test)]
fn base64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;
    use yard_core::share::control::{NodeState, Reply, Request};

    fn raw(state: &str, auth: &str) -> RawStatus {
        RawStatus {
            backend_state: state.into(),
            auth_url: auth.into(),
            dns_name: String::new(),
            key_expiry: None,
        }
    }

    #[test]
    fn backend_states_map() {
        let url = "https://login.tailscale.com/a/1f2e";
        assert_eq!(node_state(&raw("NeedsLogin", url)), NodeState::NeedsLogin);
        assert_eq!(node_state(&raw("NeedsMachineAuth", "")), NodeState::NeedsApproval);
        assert_eq!(node_state(&raw("Running", "")), NodeState::Running);
        assert_eq!(node_state(&raw("Starting", "")), NodeState::Starting);
        assert_eq!(node_state(&raw("NoState", "")), NodeState::Starting);
        assert!(matches!(node_state(&raw("Stopped", "")), NodeState::Failed { .. }));
        assert!(matches!(node_state(&raw("InUseOtherUser", "")), NodeState::Failed { .. }));
    }

    #[test]
    fn a_failing_accept_is_logged_once_and_backs_off() {
        // A closed listener fails every accept at once; its thread must neither log each one
        // nor spin.
        let mut f = AcceptFailures::default();
        assert_eq!(f.failed("listener closed"), (true, Duration::from_millis(200)));
        assert_eq!(f.failed("listener closed"), (false, Duration::from_millis(400)));
        for _ in 0..10 {
            f.failed("listener closed");
        }
        assert_eq!(f.failed("listener closed"), (false, Duration::from_secs(5)));
        assert_eq!(f.failed("another reason"), (true, Duration::from_secs(5)));
        f.succeeded();
        assert_eq!(f.failed("listener closed"), (true, Duration::from_millis(200)));
    }

    #[derive(Default)]
    struct Fake {
        started_with: Mutex<Option<Option<Vec<u8>>>>,
        persist: Mutex<u64>,
        logged_out: Mutex<bool>,
        /// Reports running, and fails this many listens before one succeeds.
        running: bool,
        listen_fails: Mutex<u32>,
        listens: Mutex<Vec<u16>>,
    }

    /// A listener nobody visits: its accept blocks until the test ends.
    struct Quiet;

    impl Accept for Quiet {
        fn accept(&self) -> Result<(OwnedFd, String), String> {
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    }

    impl TailnetNode for Arc<Fake> {
        fn status(&self) -> Result<RawStatus, String> {
            if self.running {
                return Ok(RawStatus {
                    backend_state: "Running".into(),
                    auth_url: String::new(),
                    dns_name: "awesome-squid-k7m2q9.tailnet.example.".into(),
                    key_expiry: None,
                });
            }
            Ok(RawStatus {
                backend_state: "NeedsLogin".into(),
                auth_url: "https://login.tailscale.com/a/1f2e".into(),
                dns_name: String::new(),
                key_expiry: None,
            })
        }
        fn take_persist(&self, after: u64) -> Option<(u64, Vec<u8>)> {
            let seq = *self.persist.lock().unwrap();
            (seq > after).then(|| (seq, format!("blob{seq}").into_bytes()))
        }
        fn listen(&self, port: u16, _tls: bool) -> Result<Box<dyn Accept>, String> {
            self.listens.lock().unwrap().push(port);
            let mut fails = self.listen_fails.lock().unwrap();
            if *fails > 0 {
                *fails -= 1;
                return Err("tsnet: you must enable HTTPS in the admin panel to proceed".into());
            }
            Ok(Box::new(Quiet))
        }
        fn logout(&self) -> Result<(), String> {
            *self.logged_out.lock().unwrap() = true;
            Ok(())
        }
    }

    async fn ask(conn: &mut BufReader<UnixStream>, req: &Request) -> Reply {
        let mut line = serde_json::to_string(req).unwrap();
        line.push('\n');
        conn.get_mut().write_all(line.as_bytes()).await.unwrap();
        let mut answer = String::new();
        conn.read_line(&mut answer).await.unwrap();
        serde_json::from_str(&answer).unwrap()
    }

    async fn started(fake: Arc<Fake>) -> (tempfile::TempDir, BufReader<UnixStream>) {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("share-blog.sock");
        let starter: Starter = {
            let fake = fake.clone();
            Box::new(move |state| {
                *fake.started_with.lock().unwrap() = Some(state);
                Ok(Box::new(fake) as Box<dyn TailnetNode>)
            })
        };
        let control = bind(&sock).unwrap();
        let config = Config {
            origin: 1,
            dns_wait: Duration::from_millis(50),
            listen_retry: Duration::from_millis(100),
        };
        tokio::spawn(serve(control, starter, config));
        let conn = BufReader::new(UnixStream::connect(&sock).await.unwrap());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);
        (dir, conn)
    }

    #[tokio::test]
    async fn control_waits_for_init_then_answers_status() {
        let fake = Arc::new(Fake::default());
        let (_dir, mut conn) = started(fake.clone()).await;
        let Reply::Status(s) = ask(&mut conn, &Request::Status).await else { panic!() };
        assert_eq!(s.state, NodeState::Starting);
        assert!(fake.started_with.lock().unwrap().is_none(), "nothing starts before init");

        let init = Request::Init { state: Some(base64("saved")) };
        assert_eq!(ask(&mut conn, &init).await, Reply::Ok);
        assert_eq!(*fake.started_with.lock().unwrap(), Some(Some(b"saved".to_vec())));
        let Reply::Status(s) = ask(&mut conn, &Request::Status).await else { panic!() };
        assert_eq!(s.state, NodeState::NeedsLogin);
        assert_eq!(s.login_url.as_deref(), Some("https://login.tailscale.com/a/1f2e"));
        assert_eq!(ask(&mut conn, &init).await, Reply::Ok, "a second init changes nothing");
    }

    #[tokio::test]
    async fn saved_clears_only_the_acknowledged_persist() {
        let fake = Arc::new(Fake::default());
        let (_dir, mut conn) = started(fake.clone()).await;
        ask(&mut conn, &Request::Init { state: None }).await;
        *fake.persist.lock().unwrap() = 3;
        let Reply::Status(s) = ask(&mut conn, &Request::Status).await else { panic!() };
        assert_eq!(s.persist.as_ref().map(|p| p.seq), Some(3));
        assert_eq!(ask(&mut conn, &Request::Saved { seq: 2 }).await, Reply::Ok);
        let Reply::Status(s) = ask(&mut conn, &Request::Status).await else { panic!() };
        assert_eq!(s.persist.as_ref().map(|p| p.seq), Some(3), "3 is still unsaved");
        ask(&mut conn, &Request::Saved { seq: 3 }).await;
        let Reply::Status(s) = ask(&mut conn, &Request::Status).await else { panic!() };
        assert_eq!(s.persist, None);
    }

    #[tokio::test]
    async fn a_failed_listen_is_tried_again_until_it_works() {
        // HTTPS turned on in the admin console after the share started: the device recovers
        // without a restart.
        let fake = Arc::new(Fake { running: true, listen_fails: Mutex::new(2), ..Fake::default() });
        let (_dir, mut conn) = started(fake.clone()).await;
        ask(&mut conn, &Request::Init { state: None }).await;
        let mut failed_seen = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let Reply::Status(s) = ask(&mut conn, &Request::Status).await else { panic!() };
            match &s.state {
                NodeState::Failed { reason } => {
                    assert!(reason.contains("enable HTTPS"), "{reason}");
                    failed_seen = true;
                }
                NodeState::Running if failed_seen => break,
                _ => {}
            }
            assert!(std::time::Instant::now() < deadline, "still {:?}", s.state);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let listens = fake.listens.lock().unwrap().clone();
        assert_eq!(listens, [443, 443, 443, 80], "443 is retried, then 80 opens");
    }

    #[tokio::test]
    async fn logout_signs_out_and_answers() {
        let fake = Arc::new(Fake::default());
        let (_dir, mut conn) = started(fake.clone()).await;
        ask(&mut conn, &Request::Init { state: None }).await;
        assert_eq!(ask(&mut conn, &Request::Logout).await, Reply::Ok);
        assert!(*fake.logged_out.lock().unwrap());
    }

    #[tokio::test]
    async fn a_visitor_reaches_nginx_after_a_proxy_header() {
        use tokio::io::AsyncReadExt;
        let nginx = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = nginx.local_addr().unwrap().port();
        let (visitor, mut phone) = UnixStream::pair().unwrap();
        let forwarding = tokio::spawn(async move { forward(visitor, "192.0.2.7:51234", 443, origin).await });
        let (mut conn, _) = nginx.accept().await.unwrap();
        phone.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        phone.shutdown().await.unwrap();
        let mut got = Vec::new();
        conn.read_to_end(&mut got).await.unwrap();
        assert_eq!(
            String::from_utf8(got).unwrap(),
            "PROXY TCP4 192.0.2.7 127.0.0.1 51234 443\r\nGET / HTTP/1.1\r\n\r\n"
        );
        drop(conn);
        forwarding.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_unlabelled_visitor_is_never_forwarded() {
        let nginx = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = nginx.local_addr().unwrap().port();
        let (visitor, _phone) = UnixStream::pair().unwrap();
        assert!(forward(visitor, "garbage", 443, origin).await.is_err());
        let accepted = tokio::time::timeout(Duration::from_millis(100), nginx.accept()).await;
        assert!(accepted.is_err(), "nginx saw no connection");
    }

    #[tokio::test]
    async fn a_garbled_request_is_an_error_reply() {
        let (_dir, mut conn) = started(Arc::new(Fake::default())).await;
        conn.get_mut().write_all(b"{\"op\":\"nope\"}\n").await.unwrap();
        let mut answer = String::new();
        conn.read_line(&mut answer).await.unwrap();
        assert!(matches!(serde_json::from_str(&answer).unwrap(), Reply::Error { .. }), "{answer}");
    }
}
