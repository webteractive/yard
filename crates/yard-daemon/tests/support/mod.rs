//! Shared test fixtures: a temp data root, a fake brew prefix whose nginx, dnsmasq and
//! php-fpm are `yard-fake-unit`, and an in-process helper.
#![allow(dead_code)]

pub mod daemon;

use std::collections::BTreeSet;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use yard_core::brew::Brew;
use yard_core::supervise::PolicyConfig;
use yard_core::{Paths, PhpVersion};
use yard_daemon::helper_client::HelperClient;
use yard_daemon::supervisor::SupervisorConfig;
use yard_helper::HelperConfig;

pub const FAKE: &str = env!("CARGO_BIN_EXE_yard-fake-unit");

/// What the fake brew's `ca-certificates` holds.
pub const PUBLIC_ROOTS: &str = "# the fake public roots\n";

pub struct Fixture {
    pub root: TempDir,
    pub brew: TempDir,
    pub paths: Paths,
    pub fake: PathBuf,
    /// The fake `/usr/bin/security`: `verify-cert` passes while `fake-trusted` sits
    /// beside it, and each call is appended to `security.log` there.
    pub security: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        let root = TempDir::new().unwrap();
        let brew_dir = TempDir::new().unwrap();
        let paths = Paths::new(root.path());
        let brew = Brew::new(brew_dir.path());
        let fake = PathBuf::from(FAKE);
        place(&brew_dir.path().join("bin/brew"), |dst| symlink(&fake, dst));
        place(&brew.nginx_bin(), |dst| symlink(&fake, dst));
        place(&brew.dnsmasq_bin(), |dst| symlink(&fake, dst));
        let security = brew_dir.path().join("security/security");
        place(&security, |dst| symlink(&fake, dst));
        let php_opt = brew_dir.path().join(format!("opt/php@{}", PhpVersion::FIRST_DEFAULT));
        for bin in ["sbin/php-fpm", "bin/php", "bin/pecl"] {
            place(&php_opt.join(bin), |dst| symlink(&fake, dst));
        }
        for file in [brew.nginx_mime_types(), brew.nginx_fastcgi_params()] {
            place(&file, |dst| std::fs::write(dst, ""));
        }
        std::fs::create_dir_all(brew.php_conf_d(&PhpVersion::FIRST_DEFAULT.into())).unwrap();
        // brew's public roots, which PHP's CA bundle starts with.
        place(&brew.ca_certificates(), |dst| std::fs::write(dst, PUBLIC_ROOTS));
        // What `brew trust --json=v1` reports: the two taps Yard's PHP and extension installs
        // come from, trusted as on a machine that ran `yard source trust --tap` for each.
        let trusted = r#"{"taps":["shivammathur/php","shivammathur/extensions"],"formulae":[],"casks":[],"commands":[]}"#;
        std::fs::write(brew_dir.path().join("fake-trust.json"), trusted).unwrap();
        for dir in [
            paths.nginx_sites_dir(),
            paths.nginx_dir().join("overrides"),
            paths.nginx_default_dir(),
            paths.logs_dir(),
            paths.run_dir(),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        Self { root, brew: brew_dir, paths, fake, security }
    }
}

impl Fixture {
    pub fn security_dir(&self) -> &Path {
        self.security.parent().unwrap()
    }

    /// A brew keg for `v` whose binaries are the fake, as `brew install` would leave it.
    pub fn add_php(&self, v: &str) {
        let opt = self.brew.path().join(format!("opt/php@{v}"));
        for bin in ["sbin/php-fpm", "bin/php", "bin/pecl", "bin/phpize", "bin/php-config"] {
            place(&opt.join(bin), |dst| symlink(&self.fake, dst));
        }
        std::fs::create_dir_all(self.brew.path().join(format!("etc/php/{v}/conf.d"))).unwrap();
    }
}

impl Fixture {
    /// Node `v` as fnm installs it under the data root: `node` and `npm` are the fake, `npx` an
    /// empty executable.
    pub fn add_node(&self, v: &str) {
        let bin = self.paths.node_versions_dir().join(format!("v{v}/installation/bin"));
        // npm is the fake, so an npm recipe can install, and node too, acting as a server on the
        // addresses it is given (recipes plan Task 8).
        place(&bin.join("npm"), |dst| symlink(&self.fake, dst));
        place(&bin.join("node"), |dst| symlink(&self.fake, dst));
        place(&bin.join("npx"), |dst| {
            std::fs::write(dst, "")?;
            std::fs::set_permissions(dst, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        });
    }
}

impl Fixture {
    /// brew's `fnm`, as the fake brew's `install fnm` leaves it: the fake, at `bin/fnm`.
    /// The fake emailulator where its installer puts it in the test daemon's home
    /// (`<root>/home/.local/bin`); returns its directory, which holds `agent.json`.
    pub fn add_emailulator(&self) -> PathBuf {
        let bin = self.paths.root().join("home/.local/bin/emailulator");
        place(&bin, |dst| symlink(&self.fake, dst));
        bin.parent().unwrap().to_path_buf()
    }

    /// The fake `yard-tailnet` beside a stand-in yardd; its switches (`login-needed`,
    /// `approve-needed`, `node-fails`, `start-fails`, `persist-now`, `logout-fails`) and its
    /// `tailnet.log` live in the returned binary's directory.
    pub fn add_tailnet(&self) -> PathBuf {
        let bin = self.brew.path().join("tailnet/yard-tailnet");
        place(&bin, |dst| symlink(&self.fake, dst));
        bin
    }

    pub fn add_fnm(&self) {
        place(&self.brew.path().join("bin/fnm"), |dst| symlink(&self.fake, dst));
    }

    /// The fake cloudflared at brew's keg path, as `brew install cloudflared` leaves it. Its
    /// state (`calls`, `tunnels.json`, `dns-records`, the switches) lives in the returned
    /// directory.
    pub fn add_cloudflared(&self) -> PathBuf {
        let bin = yard_core::brew::Brew::new(self.brew.path()).cloudflared_bin();
        place(&bin, |dst| symlink(&self.fake, dst));
        bin.parent().unwrap().to_path_buf()
    }
}

impl Fixture {
    /// A brew keg `opt/<name>` for a service formula (`mysql@8.4`, `postgresql@17`, `redis`,
    /// `minio`) whose binaries are the fake, as the fake brew's `install` leaves it.
    pub fn add_formula(&self, name: &str) {
        let bins: &[&str] = if name.starts_with("mysql") {
            &["mysqld", "mysql", "mysqldump"]
        } else if name.starts_with("postgresql@") {
            &["postgres", "initdb", "psql", "pg_dump", "pg_restore"]
        } else if name == "redis" {
            &["redis-server"]
        } else if name == "valkey" {
            &["valkey-server"]
        } else if name == "minio" {
            &["minio"]
        } else {
            panic!("add_formula: no engine binaries for {name}")
        };
        for bin in bins {
            place(&self.brew.path().join("opt").join(name).join("bin").join(bin), |dst| {
                symlink(&self.fake, dst)
            });
        }
    }

    /// A brew keg `opt/<formula>` whose `bin/fake-service` is the fake acting as any recipe
    /// engine's program (recipes plan Task 6); a test recipe runs `{home}/bin/fake-service`.
    pub fn add_fake_formula(&self, formula: &str) {
        let bin = self.brew.path().join("opt").join(formula).join("bin");
        place(&bin.join("fake-service"), |dst| symlink(&self.fake, dst));
    }

    /// Writes `engines/<key>.toml`, a user recipe.
    pub fn add_recipe(&self, key: &str, text: &str) {
        std::fs::create_dir_all(self.paths.engines_dir()).unwrap();
        std::fs::write(self.paths.engines_dir().join(format!("{key}.toml")), text).unwrap();
    }

    /// Appends one `[services."<instance>"]` table to `services.toml`, as `yard service add`
    /// would write it.
    pub fn add_service(&self, instance: &str, formula: &str, stopped: bool) {
        let (engine, line) = yard_core::services::parse_instance(instance).expect("an instance name");
        let mut text = std::fs::read_to_string(self.paths.services_toml()).unwrap_or_default();
        text.push_str(&format!("[services.\"{instance}\"]\nengine = \"{engine}\"\n"));
        if let Some(line) = line {
            text.push_str(&format!("version = \"{line}\"\n"));
        }
        text.push_str(&format!("formula = \"{formula}\"\n"));
        if stopped {
            text.push_str("stopped = true\n");
        }
        text.push('\n');
        std::fs::write(self.paths.services_toml(), text).unwrap();
    }
}

fn place(dst: &Path, make: impl FnOnce(&Path) -> std::io::Result<()>) {
    std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
    make(dst).unwrap();
}

/// Millisecond backoff and health checks, so supervised tests finish quickly.
pub fn fast() -> SupervisorConfig {
    SupervisorConfig {
        policy: PolicyConfig {
            backoff_base: Duration::from_millis(20),
            backoff_max: Duration::from_millis(200),
            failure_window: Duration::from_secs(60),
            max_failures: 5,
        },
        health_interval: Duration::from_millis(20),
        start_poll: Duration::from_millis(10),
        start_grace: Duration::from_secs(2),
        stop_timeout: Duration::from_millis(500),
        log_max_bytes: 1024 * 1024,
        log_keep: 2,
    }
}

/// A `ports.toml` pinning nginx and dnsmasq to the given ports.
pub fn ports_toml(http: u16, https: u16, dns: u16) -> String {
    format!(
        "[ports]\nnginx-http = {{ port = {http}, mode = \"pinned\" }}\nnginx-https = {{ port = {https}, mode = \"pinned\" }}\ndnsmasq = {{ port = {dns}, mode = \"pinned\" }}\n"
    )
}

/// A `range` line for `ports.toml`: ten ports of its own, below macOS's ephemeral range, so
/// parallel tests never hand two tunnels the same `auto` port.
pub fn auto_range() -> String {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let start = 41000 + (std::process::id() % 50) as u16 * 100 + NEXT.fetch_add(1, Ordering::Relaxed) * 10;
    format!("range = \"{start}-{}\"\n", start + 9)
}

/// A port that is free now and never handed to another test in this binary, taken from
/// 20000-29999: below macOS's ephemeral range (49152 on), so no process's outbound connection can
/// take it before the test's unit binds it (an OS-assigned `:0` port flaked nginx with
/// `PORT_IN_USE` this way), and clear of the registry's default 33000-33999 and `auto_range`.
/// Each process starts at its own offset.
pub fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let offset = std::process::id() % 100 * 100;
    let mut given = given();
    loop {
        let port = (20000 + (offset + NEXT.fetch_add(1, Ordering::Relaxed)) % 10000) as u16;
        if given.insert(port) && port_is_free(port) {
            return port;
        }
    }
}

/// Whether a unit could listen on `port` with nothing else answering there. A loopback bind
/// alone is not enough: Rust sets SO_REUSEADDR, which lets it succeed beside another
/// program's wildcard listener, and that listener answers a connect to 127.0.0.1.
pub fn port_is_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
        && std::net::TcpListener::bind(("0.0.0.0", port)).is_ok()
}

/// A listener a test holds, never on a port `free_port` gave out: that port is free only
/// until its unit binds it, and a listener there would answer the unit's health checks.
/// It comes from the OS's ephemeral range, which `free_port` never hands out.
pub fn held_listener() -> std::net::TcpListener {
    let given = given();
    loop {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        if !given.contains(&listener.local_addr().unwrap().port()) {
            return listener;
        }
    }
}

/// Every port a test in this binary was given or holds.
fn given() -> std::sync::MutexGuard<'static, BTreeSet<u16>> {
    static GIVEN: std::sync::Mutex<BTreeSet<u16>> = std::sync::Mutex::new(BTreeSet::new());
    GIVEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The helper, in-process as the current user, its socket under a short `/tmp` dir. `privileged_ports` stands in for 80 and
/// 443, which a test cannot bind.
pub async fn spawn_helper(fx: &Fixture, resolver_dir: &Path, privileged_ports: &[u16]) -> HelperClient {
    let dir = tempfile::Builder::new().prefix("yard-test-").tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("helper.sock");
    let cfg = HelperConfig {
        // SAFETY: getuid cannot fail.
        uid: unsafe { libc::getuid() },
        user: std::env::var("USER").unwrap_or_default(),
        root: fx.paths.root().to_path_buf(),
        brew_prefix: fx.brew.path().to_path_buf(),
        socket: socket.clone(),
        resolver_dir: resolver_dir.to_path_buf(),
        privileged_ports: privileged_ports.to_vec(),
    };
    tokio::spawn(async move {
        let _dir = dir;
        yard_helper::serve(cfg, std::future::pending::<()>()).await.unwrap();
    });
    assert!(wait_until(|| socket.exists(), Duration::from_secs(2)).await, "helper socket appears");
    HelperClient::new(socket)
}

pub async fn wait_until(mut done: impl FnMut() -> bool, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    done()
}

/// Opens a listener in the state macOS leaves every new socket in until FD_CLOEXEC is
/// set: inheritable by a child spawned from another thread in that window.
pub fn inheritable_listener() -> (std::net::TcpListener, u16) {
    use std::os::fd::AsRawFd;
    let l = held_listener();
    // SAFETY: clearing FD_CLOEXEC on a descriptor this function owns.
    assert_eq!(unsafe { libc::fcntl(l.as_raw_fd(), libc::F_SETFD, 0) }, 0);
    let port = l.local_addr().unwrap().port();
    (l, port)
}

/// The parent of `pid`, from `ps`; 0 when it cannot be read.
pub fn ppid(pid: u32) -> u32 {
    let out =
        std::process::Command::new("ps").args(["-o", "ppid=", "-p", &pid.to_string()]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0)
}

/// Something accepted a connection on `127.0.0.1:port` and greeted or closed it, as the fake
/// units do. A listener nobody accepts on still takes the connect into its backlog, so a bare
/// connect cannot tell a served socket from one yardd merely holds.
pub fn served(port: u16) -> bool {
    use std::io::Read;
    let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) else { return false };
    // macOS answers EINVAL when the peer has already closed the socket: it was served.
    if s.set_read_timeout(Some(Duration::from_secs(2))).is_err() {
        return true;
    }
    // A fake engine greets and then holds the connection; nginx answers and closes. Either
    // is a server; a connection left in a listener's backlog reads nothing.
    s.read(&mut [0; 1]).is_ok()
}

/// How many times nginx started on sockets it inherited, from the line real nginx logs
/// (and the fake copies): `using inherited sockets from "…"`.
pub fn inherited_starts(paths: &Paths) -> usize {
    let log = std::fs::read_to_string(paths.logs_dir().join("nginx.log")).unwrap_or_default();
    log.lines().filter(|l| l.contains("using inherited sockets from")).count()
}

/// `service status --json` as emailulator 0.1.3 prints it, on `smtp` and `http`.
pub fn agent_json(exit: i32, smtp: u16, http: u16) -> String {
    format!(
        r#"{exit}
{{"label":"com.webteractive.emailulator","installed":true,"answering":true,"loaded":true,"running":true,
"pid":4242,"smtp_addr":"127.0.0.1:{smtp}","http_addr":"127.0.0.1:{http}","tls":false,
"log":"/tmp/emailulator-server.log"}}"#
    )
}
