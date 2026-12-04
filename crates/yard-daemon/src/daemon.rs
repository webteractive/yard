//! `yardd`: owns the socket, runs the first reconcile, then serves until shutdown while
//! the watchers and the port scan run alongside.

use crate::describe;
use crate::events::EventBus;
use crate::helper_client::HelperClient;
use crate::jobs::Jobs;
use crate::privileged::PrivilegedSockets;
use crate::reconcile::Reconciler;
use crate::sleep::{SleepConfig, Sleeper};
use crate::supervisor::{Supervisor, SupervisorConfig};
use crate::{portscan, rpc, services, sleep, tunnel, wake, watch};
use std::collections::BTreeMap;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};
use yard_core::Paths;
use yard_core::brew::Brew;
use yard_proto::{ErrorCode, YardError};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const COMMIT: &str = env!("YARD_BUILD_COMMIT");
pub const BUILD_DATE: &str = env!("YARD_BUILD_DATE");

/// macOS `sun_path` is 104 bytes including the terminating NUL.
const MAX_SOCKET_PATH: usize = 103;

#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub paths: Paths,
    pub brew_prefix: PathBuf,
    pub helper_socket: PathBuf,
    /// The helper's LaunchDaemon plist: yardd asks the helper for the resolver and 80/443 only
    /// while it names this data root (`HelperClient::serving`).
    pub helper_plist: PathBuf,
    /// Where `doctor` looks for the resolver file the helper writes.
    pub resolver_dir: PathBuf,
    pub supervisor: SupervisorConfig,
    pub debounce: Duration,
    pub port_scan_interval: Duration,
    /// The `yard-shim` binary `bin/` links to; `None` leaves `bin/` alone.
    pub shim: Option<PathBuf>,
    /// `/usr/bin/security`, which `ca.info` asks whether the login keychain trusts the CA, and
    /// which keeps each share's node state in the login keychain.
    pub security: PathBuf,
    /// The `yard-tailnet` binary each share's unit runs, installed beside yardd; `None` shares
    /// nothing (sharing spec §6).
    pub tailnet: Option<PathBuf>,
    /// The port each service is offered first, keyed `mysql`, `postgres`, `redis`, `minio`
    /// and `minio-console`. `None` is the engine table's (3306, 5432, 6379, 9000, 9001);
    /// tests set every one from `free_port()`, so they never bind a real database's port.
    pub usual_ports: Option<BTreeMap<String, u16>>,
    /// Where DBngin.app and Postgres.app would be installed. Their usual ports stay unpinned
    /// while either is, since a probe only sees a running server.
    pub app_dirs: Vec<PathBuf>,
    /// How the idle loop samples service instances and keeps time (M4e).
    pub sleep: SleepConfig,
    /// The user's home, where emailulator's installer puts its binary (`.local/bin`), and the
    /// `HOME` cloudflared runs with.
    pub home: PathBuf,
    /// How often each running tunnel's metrics server is asked whether it is ready (M5).
    pub tunnel_poll: Duration,
    /// How long `tunnels.add` waits for a tunnel to reach Cloudflare.
    pub tunnel_ready_wait: Duration,
    /// Whether a host still resolves, for doctor's `dns_left` check (P10): `Some(false)` when it
    /// does not, `None` when the resolver could not say.
    pub resolve_host: fn(&str) -> Option<bool>,
    /// How long a `db.*` call waits for the instance it wakes (db spec §9).
    pub db_wake_wait: Duration,
    /// Whether a `download` recipe may name a `file://` URL: tests only (recipes spec §5).
    pub allow_file_urls: bool,
}

impl DaemonOptions {
    /// `YARD_TAILNET` and `YARD_SECURITY`, which a scratch yardd's checklist points at the fakes
    /// (as `YARD_BREW_PREFIX` points it at a fake brew), so a share there never starts a real
    /// tailnet device or writes the login keychain. `var` reads the environment.
    pub fn with_overrides(mut self, var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        if let Some(t) = var("YARD_TAILNET") {
            self.tailnet = Some(PathBuf::from(t));
        }
        if let Some(s) = var("YARD_SECURITY") {
            self.security = PathBuf::from(s);
        }
        self
    }

    /// How the user's recipes load.
    pub fn recipe_options(&self) -> yard_core::services::engines::LoadOptions {
        yard_core::services::engines::LoadOptions { allow_file_urls: self.allow_file_urls }
    }

    /// The spec's intervals: 500 ms FSEvents debounce, a port scan every 30 s.
    pub fn production(paths: Paths, brew_prefix: PathBuf) -> Self {
        Self {
            paths,
            brew_prefix,
            helper_socket: PathBuf::from(yard_core::paths::HELPER_SOCKET),
            helper_plist: PathBuf::from(yard_core::paths::HELPER_PLIST),
            resolver_dir: PathBuf::from(yard_core::paths::RESOLVER_DIR),
            supervisor: SupervisorConfig::default(),
            debounce: Duration::from_millis(500),
            port_scan_interval: Duration::from_secs(30),
            // Installed next to yardd.
            shim: std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("yard-shim"))),
            security: PathBuf::from(crate::share::keychain::SYSTEM_SECURITY),
            tailnet: std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("yard-tailnet"))),
            usual_ports: None,
            app_dirs: app_dirs(),
            sleep: SleepConfig::production(),
            home: std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default(),
            tunnel_poll: Duration::from_secs(2),
            tunnel_ready_wait: Duration::from_secs(30),
            resolve_host: tunnel::resolves_with_getaddrinfo,
            db_wake_wait: Duration::from_secs(30),
            allow_file_urls: false,
        }
    }
}

/// `/Applications` and `~/Applications`.
fn app_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/Applications")];
    dirs.extend(std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Applications")));
    dirs
}

/// What every connection and background task shares.
pub struct Context {
    pub paths: Paths,
    pub brew: Brew,
    pub helper: HelperClient,
    pub bus: EventBus,
    pub reconciler: Arc<Reconciler>,
    pub resolver_dir: PathBuf,
    pub jobs: Jobs,
    pub security: PathBuf,
    /// `DaemonOptions.usual_ports` and `app_dirs`, which `services.add` allocates ports from.
    pub usual_ports: Option<BTreeMap<String, u16>>,
    pub app_dirs: Vec<PathBuf>,
    /// Which service instances sleep; the reconciler holds the same one.
    pub sleeper: Arc<Sleeper>,
    /// The quick tunnels and what running tunnels said; the reconciler holds the same one.
    pub tunnels: Arc<tunnel::Runtime>,
    /// `DaemonOptions.tunnel_ready_wait`.
    pub tunnel_ready_wait: Duration,
    /// What running shares said; the monitor keeps it.
    pub shares: Arc<crate::share::Runtime>,
    /// Where each share's node state is kept: the login keychain through its API, or a fake
    /// `security` in tests.
    pub node_store: Arc<dyn crate::share::keychain::NodeStore>,
    /// `DaemonOptions.tailnet`.
    pub tailnet: Option<PathBuf>,
    /// `DaemonOptions.resolve_host`.
    pub resolve_host: fn(&str) -> Option<bool>,
    /// The asks that may wait on a wake at once (`wake::WAKE_SLOTS`).
    pub wake_slots: Arc<tokio::sync::Semaphore>,
    /// How recipes load (`DaemonOptions.allow_file_urls`).
    pub recipe_options: yard_core::services::engines::LoadOptions,
    /// `DaemonOptions.db_wake_wait`.
    pub db_wake_wait: Duration,
}

impl Context {
    pub fn supervisor(&self) -> &Arc<Supervisor> {
        self.reconciler.supervisor()
    }
}

pub async fn run(opts: DaemonOptions, shutdown: impl Future<Output = ()>) -> Result<(), YardError> {
    let socket = opts.paths.daemon_socket();
    let wake_socket = opts.paths.wake_socket();
    for socket in [&socket, &wake_socket] {
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            return Err(YardError::new(
                ErrorCode::InvalidArgument,
                format!("the socket path {} is longer than {MAX_SOCKET_PATH} bytes", socket.display()),
            )
            .with_hint("use a shorter --root or YARD_ROOT"));
        }
    }
    // `sites/` too, so the watcher sees the first managed `.yard` written into it, and `run/`
    // for the wake socket.
    for dir in [opts.paths.root().to_path_buf(), opts.paths.managed_sites_dir(), opts.paths.run_dir()] {
        std::fs::create_dir_all(&dir)
            .map_err(|e| YardError::internal(format!("cannot create {}: {e}", dir.display())))?;
    }
    private_root(opts.paths.root())?;
    let bus = EventBus::new();
    let helper = HelperClient::new(&opts.helper_socket).serving(opts.paths.root(), &opts.helper_plist);
    let brew = Brew::new(&opts.brew_prefix);
    let sockets = Arc::new(PrivilegedSockets::new(helper.clone()));
    let supervisor = Arc::new(Supervisor::new(opts.supervisor, opts.paths.logs_dir(), bus.clone(), sockets));
    let sleeper = Arc::new(Sleeper::new(opts.sleep.default_after));
    // Quick tunnels end with yardd: a new one starts with none.
    let tunnels = Arc::new(tunnel::Runtime::default());
    let reconciler = Arc::new(
        Reconciler::new(
            opts.paths.clone(),
            brew.clone(),
            supervisor.clone(),
            helper.clone(),
            bus.clone(),
            opts.resolver_dir.clone(),
        )?
        .with_shim(opts.shim.clone())
        .with_services(opts.usual_ports.clone(), opts.app_dirs.clone())
        .with_sleeper(sleeper.clone())
        .with_tunnels(tunnels.clone())
        .with_tailnet(opts.tailnet.clone())
        .with_home(opts.home.clone())
        .with_recipe_options(opts.recipe_options()),
    );
    let jobs = Jobs::new(bus.clone());
    let ctx = Arc::new(Context {
        paths: opts.paths.clone(),
        brew,
        helper,
        bus,
        reconciler,
        resolver_dir: opts.resolver_dir.clone(),
        jobs,
        security: opts.security.clone(),
        usual_ports: opts.usual_ports.clone(),
        app_dirs: opts.app_dirs.clone(),
        sleeper,
        tunnels,
        tunnel_ready_wait: opts.tunnel_ready_wait,
        shares: Arc::new(crate::share::Runtime::default()),
        node_store: crate::share::keychain::node_store(&opts.security),
        tailnet: opts.tailnet.clone(),
        db_wake_wait: opts.db_wake_wait,
        recipe_options: opts.recipe_options(),
        resolve_host: opts.resolve_host,
        wake_slots: Arc::new(tokio::sync::Semaphore::new(crate::wake::WAKE_SLOTS)),
    });

    claim(&socket).await?;
    let listener = UnixListener::bind(&socket)
        .map_err(|e| YardError::internal(format!("cannot listen on {}: {e}", socket.display())))?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| YardError::internal(format!("cannot set the mode of {}: {e}", socket.display())))?;
    // yardd.sock is ours now, so a wake.sock left behind is a killed yardd's.
    let _ = std::fs::remove_file(&wake_socket);
    let wake_listener = UnixListener::bind(&wake_socket)
        .map_err(|e| YardError::internal(format!("cannot listen on {}: {e}", wake_socket.display())))?;
    std::fs::set_permissions(&wake_socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| YardError::internal(format!("cannot set the mode of {}: {e}", wake_socket.display())))?;

    // A service a killed yardd left running holds its port and data directory. This runs one
    // instance after another, up to the stop timeout (30 s) for each orphan that ignores its
    // stop signal, before the watchers start; the socket is bound, so clients wait meanwhile.
    for (instance, pid) in services::stop_orphans(
        &opts.paths,
        &ctx.brew,
        &crate::engines::load_once(&opts.paths, &opts.recipe_options()),
    )
    .await
    {
        tracing::warn!("stopped {instance} (pid {pid}), which an earlier yardd left running");
    }
    for (unit, pid) in crate::tunnel::stop_orphans(&opts.paths, &ctx.brew).await {
        tracing::warn!("stopped {unit} (pid {pid}), which an earlier yardd left running");
    }
    for (unit, pid) in crate::share::stop_orphans(&opts.paths, opts.tailnet.as_deref(), &ctx.node_store).await
    {
        tracing::warn!("stopped {unit} (pid {pid}), which an earlier yardd left running");
    }
    // Every instance starts awake (M4e spec §6.4), so a list a killed yardd left is stale.
    let sleeping = opts.paths.sleeping_file();
    if let Err(e) = yard_core::generated::write_atomic(&sleeping, "") {
        tracing::warn!("cannot empty {}: {e}", sleeping.display());
    }
    match ctx.reconciler.reconcile().await {
        Ok(report) => report.warnings.iter().for_each(|w| tracing::warn!("{w}")),
        Err(e) => tracing::error!("first reconcile failed: {}", describe(&e)),
    }
    // Docroots are rechecked on the port scan's cadence.
    let watcher = watch::spawn(ctx.clone(), opts.debounce, opts.port_scan_interval).await;
    let scan = portscan::spawn(ctx.clone(), opts.port_scan_interval);
    let idle = sleep::spawn(ctx.clone(), opts.sleep);
    let wakes = tokio::spawn(wake::serve(wake_listener, ctx.clone()));
    let monitor = tunnel::monitor::spawn(ctx.clone(), opts.tunnel_poll);
    let shares = crate::share::monitor::spawn(ctx.clone(), opts.tunnel_poll);

    rpc::server::serve(listener, ctx.clone(), shutdown).await;

    watcher.abort();
    scan.abort();
    idle.abort();
    wakes.abort();
    monitor.abort();
    shares.abort();
    // Node state a share reported since the last pass is saved before its unit stops.
    crate::share::monitor::pass(&ctx, false).await;
    let _ = std::fs::remove_file(&wake_socket);
    ctx.supervisor().shutdown().await;
    // The port goes back to the system: the next yardd asks the helper again.
    ctx.supervisor().sockets().release_except(&[]);
    let _ = std::fs::remove_file(&socket);
    Ok(())
}

/// Keeps the data root `0700`. `~/.yard` sits in a home folder other local users can list,
/// and the root holds logs, configs and service data that no one else should read; the keys
/// and sockets in it carry their own `0600` as well.
fn private_root(root: &Path) -> Result<(), YardError> {
    let mode = std::fs::metadata(root)
        .map_err(|e| YardError::internal(format!("cannot read {}: {e}", root.display())))?
        .permissions()
        .mode();
    if mode & 0o077 == 0 {
        return Ok(());
    }
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
        YardError::internal(format!("cannot make {} private: {e}", root.display()))
            .with_hint(format!("chmod 700 {}", root.display()))
    })
}

/// A socket that still answers belongs to a running yardd; one that refuses is stale.
async fn claim(socket: &Path) -> Result<(), YardError> {
    if std::fs::symlink_metadata(socket).is_err() {
        return Ok(());
    }
    if UnixStream::connect(socket).await.is_ok() {
        return Err(YardError::internal(format!("yardd is already running on {}", socket.display()))
            .with_hint("yard status talks to it; yard stop stops it"));
    }
    std::fs::remove_file(socket)
        .map_err(|e| YardError::internal(format!("cannot remove the stale {}: {e}", socket.display())))
}

#[cfg(test)]
mod override_tests {
    use super::*;

    #[test]
    fn env_overrides_point_at_fakes() {
        let opts = DaemonOptions::production(Paths::new("/r"), PathBuf::from("/opt/homebrew"));
        let vars = |k: &str| match k {
            "YARD_TAILNET" => Some(std::ffi::OsString::from("/fake/yard-tailnet")),
            "YARD_SECURITY" => Some(std::ffi::OsString::from("/fake/security")),
            _ => None,
        };
        let o = opts.clone().with_overrides(vars);
        assert_eq!(o.tailnet.as_deref(), Some(Path::new("/fake/yard-tailnet")));
        assert_eq!(o.security, Path::new("/fake/security"));
        let none = opts.clone().with_overrides(|_| None);
        assert_eq!((none.tailnet, none.security), (opts.tailnet, opts.security));
    }
}
