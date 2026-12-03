//! The reconcile loop (spec §6.1): read the TOML files, render every config, write what
//! changed, check it with `nginx -t`, then bring units and the resolver in line. Each
//! step either completes or leaves the previous state in place.

use crate::describe;
use crate::emailulator;
use crate::events::EventBus;
use crate::helper_client::HelperClient;
use crate::nginx::NginxCommand;
use crate::probe::{self, Proto};
use crate::services;
use crate::sleep::{Sleeper, instances_for, write_sleeping};
use crate::state::{Snapshot, State};
use crate::supervisor::{Health, Reload, Supervisor, UnitSpec};
use crate::tls;
use crate::tunnel;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use time::OffsetDateTime;
use tokio::sync::Mutex;
use yard_core::brew::Brew;
use yard_core::config::edit::TomlFile;
use yard_core::config::yard::DEFAULT_TLD;
use yard_core::config::{ServicesConfig, load_services, load_sites, load_yard};
use yard_core::emailulator::{HTTP_UNIT, MAIL_HOST_LABEL, NAME as EMAILULATOR, SMTP_UNIT};
use yard_core::generated::{self, Action};
use yard_core::paths::RESOLVER_MARKER;
use yard_core::php::system_timezone;
use yard_core::ports::{DNSMASQ, DNSMASQ_PORT, NGINX_HTTP, NGINX_HTTPS, Registry};
use yard_core::render::RenderCtx;
use yard_core::render::dnsmasq::dnsmasq_conf;
use yard_core::render::nginx::{
    MailHost, ShareListener, TunnelListener, default_index, mail_host, nginx_main, nginx_site, service_site,
    setup_page,
};
use yard_core::render::php::{brew_inis, ca_bundle, ext_ini, fpm_conf, is_stale, php_fpm_env, php_ini};
use yard_core::services::Engines;
use yard_core::services::sleep::effective_sleep;
use yard_core::shim::SHIMS;
use yard_core::sites;
use yard_core::tls::{LEAF_DAYS, needs_issue};
use yard_core::{Paths, PhpBuild};
use yard_proto::{
    CaInfo, ErrorCode, Event, PortMode, PortRef, Profile, SiteInfo, SiteKind, UnitState, YardError,
};

const USER_OWNED_NGINX: &str =
    "# USER-OWNED — Yard never rewrites this file. nginx directives for this site go here.\n";
pub(crate) const USER_OWNED_INI: &str =
    "; USER-OWNED — Yard changes this file only for yard php config set and unset\n";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReconcileReport {
    pub written: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub hand_edited: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

pub struct Reconciler {
    state: Mutex<State>,
    /// The last good snapshot, read without the state lock, which a reconcile holds while it
    /// stops units one at a time: a wake ask or an RPC never waits on that.
    published: std::sync::RwLock<Option<Snapshot>>,
    supervisor: Arc<Supervisor>,
    helper: HelperClient,
    bus: EventBus,
    nginx: NginxCommand,
    /// The zone php.ini uses.
    timezone: String,
    /// Where resolver files live, read to refuse a TLD another tool owns.
    resolver_dir: PathBuf,
    /// The `yard-shim` binary `bin/<shim>` links to; `None` leaves `bin/` alone.
    shim: Option<PathBuf>,
    /// The port each service is offered first (`DaemonOptions.usual_ports`); `None` is the
    /// engine table's.
    usual_ports: Option<BTreeMap<String, u16>>,
    /// Where DBngin.app and Postgres.app would be, for the ports they keep.
    app_dirs: Vec<PathBuf>,
    /// The instances asleep, which get no unit (M4e).
    sleeper: Arc<Sleeper>,
    /// The quick tunnels and what running tunnels said (M5).
    tunnels: Arc<tunnel::Runtime>,
    /// The user's home, where emailulator's installer puts it.
    home: PathBuf,
    /// The `yard-tailnet` binary each share's unit runs; `None` shares nothing.
    tailnet: Option<PathBuf>,
    /// The data root, read without the state lock to find the recorded emailulator.
    paths: Paths,
    /// The last thing emailulator said, from a reconcile or the port scan.
    mail_probe: std::sync::Mutex<Option<emailulator::Probe>>,
}

const HERD_APP: &str = "/Applications/Herd.app";

/// How long a reconcile waits for a PHP pool it started to listen before nginx sends it the
/// pool's sites, and how often it looks. php-fpm listens within half a second.
const POOL_READY_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const POOL_READY_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// `<resolver_dir>/<tld>` when it exists without Yard's marker, i.e. belongs to someone else.
pub(crate) fn foreign_resolver(resolver_dir: &Path, tld: &str) -> Option<PathBuf> {
    let file = resolver_dir.join(tld);
    std::fs::read_to_string(&file).is_ok_and(|t| t.lines().next() != Some(RESOLVER_MARKER)).then_some(file)
}

impl Reconciler {
    pub fn new(
        paths: Paths,
        brew: Brew,
        supervisor: Arc<Supervisor>,
        helper: HelperClient,
        bus: EventBus,
        resolver_dir: PathBuf,
    ) -> Result<Self, YardError> {
        let localtime = std::fs::read_link("/etc/localtime").ok();
        Ok(Self {
            nginx: NginxCommand::new(&paths, &brew),
            paths: paths.clone(),
            mail_probe: std::sync::Mutex::new(None),
            state: Mutex::new(State::new(paths, brew)?),
            published: std::sync::RwLock::new(None),
            supervisor,
            helper,
            bus,
            timezone: system_timezone(localtime.as_deref()),
            resolver_dir,
            shim: None,
            usual_ports: None,
            app_dirs: Vec::new(),
            sleeper: Arc::new(Sleeper::default()),
            tunnels: Arc::new(tunnel::Runtime::default()),
            home: PathBuf::new(),
            tailnet: None,
        })
    }

    /// Where service ports start (`None`: each engine's usual port) and where DBngin.app
    /// and Postgres.app would be installed.
    pub fn with_services(
        mut self,
        usual_ports: Option<BTreeMap<String, u16>>,
        app_dirs: Vec<PathBuf>,
    ) -> Self {
        self.usual_ports = usual_ports;
        self.app_dirs = app_dirs;
        self
    }

    /// The sleep state yardd's `Context` shares.
    pub fn with_sleeper(mut self, sleeper: Arc<Sleeper>) -> Self {
        self.sleeper = sleeper;
        self
    }

    pub fn sleeper(&self) -> &Arc<Sleeper> {
        &self.sleeper
    }

    /// The tunnel state yardd's `Context` shares.
    pub fn with_tunnels(mut self, tunnels: Arc<tunnel::Runtime>) -> Self {
        self.tunnels = tunnels;
        self
    }

    pub fn tunnels(&self) -> &Arc<tunnel::Runtime> {
        &self.tunnels
    }

    /// The `yard-tailnet` binary shares run (`DaemonOptions.tailnet`).
    pub fn with_tailnet(mut self, tailnet: Option<PathBuf>) -> Self {
        self.tailnet = tailnet;
        self
    }

    pub fn tailnet(&self) -> Option<&Path> {
        self.tailnet.as_deref()
    }

    /// The user's home, where emailulator's installer puts it.
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn with_home(mut self, home: PathBuf) -> Self {
        self.home = home;
        self
    }

    /// How recipes load: `allow_file_urls` lets a `download` name a `file://` URL (tests).
    pub fn with_recipe_options(mut self, opts: yard_core::services::engines::LoadOptions) -> Self {
        self.state.get_mut().recipes = crate::engines::RecipeLoader::new(opts.clone());
        self.state.get_mut().runtime_recipes = crate::runtimes::RuntimeLoader::new(opts);
        self
    }

    pub fn with_shim(mut self, shim: Option<PathBuf>) -> Self {
        self.shim = shim;
        self
    }

    pub fn supervisor(&self) -> &Arc<Supervisor> {
        &self.supervisor
    }

    /// The last good snapshot, without waiting for a reconcile in progress.
    pub async fn snapshot(&self) -> Option<Snapshot> {
        self.published.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `f` of the last good snapshot, read in place: what a wake polls, without a copy.
    pub fn read<T>(&self, f: impl FnOnce(&Snapshot) -> T) -> Option<T> {
        self.published.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(f)
    }

    /// Whether the last good reconcile ran nothing for the instance, for a reason
    /// (`FORMULA_MISSING`).
    pub fn is_left_out(&self, instance: &str) -> bool {
        self.read(|s| s.left_out.contains_key(instance)).unwrap_or(false)
    }

    /// Starts each instance that is awake again but has no unit, from the unit the last good
    /// reconcile made for it, beside every unit that reconcile asked for. A wake falls back on
    /// this when its own reconcile fails (a TOML that does not parse), as a parse error keeps
    /// the last good config serving.
    pub async fn wake_from_last_good(&self) {
        let mut state = self.state.lock().await;
        let woken: Vec<String> = state.slept.keys().filter(|i| !self.sleeper.is_asleep(i)).cloned().collect();
        if woken.is_empty() {
            return;
        }
        let mut desired = state.applied.clone();
        for instance in &woken {
            if let Some(spec) = state.slept.remove(instance) {
                desired.push(spec);
            }
        }
        tracing::info!("waking {} from the last good config", woken.join(", "));
        if let Some(snapshot) = &state.snapshot {
            write_sleeping(
                &state.paths,
                &snapshot.resolution.sites,
                &snapshot.services,
                &snapshot.projects,
                &self.sleeper,
            );
        }
        self.supervisor.apply(desired.clone()).await;
        state.applied = desired;
    }

    pub async fn last_error(&self) -> Option<YardError> {
        self.state.lock().await.last_error.clone()
    }

    /// A copy, so `doctor` does not hold up a reconcile while it waits on the helper.
    pub async fn state(&self) -> State {
        self.state.lock().await.clone()
    }

    /// After a hand edit of `nginx/overrides/`: test nginx, then reload it or report why
    /// not. Nothing is rendered, so nothing is rolled back; nginx keeps the old config.
    pub async fn apply_overrides(&self) -> Result<(), YardError> {
        let mut state = self.state.lock().await;
        let ports = inherited_ports(state.snapshot.as_ref());
        self.nginx_test(&ports)
            .await?
            .map_err(|o| nginx_rejected(&o, false))
            .inspect_err(|e| state.last_error = Some(e.clone()))?;
        if state.last_error.as_ref().is_some_and(|e| e.code == ErrorCode::NginxConfigInvalid) {
            state.last_error = None;
        }
        self.supervisor.reload("nginx").await
    }

    /// A served PHP site whose detected docroot changed since the last reconcile, e.g.
    /// `public/` appearing after `laravel new` created the project. Nothing watches project
    /// directories, so the periodic scan finds it.
    pub async fn docroots_stale(&self) -> bool {
        let state = self.state.lock().await;
        let Some(snap) = &state.snapshot else { return false };
        snap.resolution.sites.iter().any(|site| {
            let SiteKind::Php { path, docroot, .. } = &site.kind else { return false };
            let pinned = match snap.projects.get(&site.name).map(|l| &l.parsed) {
                Some(Ok(file)) => file.docroot.is_some(),
                Some(Err(_)) => false,
                None => snap.sites_cfg.sites.get(&site.name).is_some_and(|e| e.docroot.is_some()),
            };
            !pinned && sites::detect_docroot(Path::new(path), &|p: &Path| p.is_dir()) != Path::new(docroot)
        })
    }

    /// Whether what Yard shows of emailulator changed since the last good reconcile: its agent
    /// appeared, went away, crashed, came back or moved its ports or TLS. Asked without the
    /// state lock.
    pub async fn emailulator_moved(&self) -> bool {
        let Some(snap) = self.snapshot().await else { return false };
        let now = self.probe_emailulator().await;
        emailulator::shown(now.as_ref()) != emailulator::shown(snap.emailulator.as_ref())
    }

    /// Finds and asks emailulator (two commands, up to 5 s each when it hangs), never under the
    /// state lock: a wake ask or `yard status` must not wait on it. The recorded path is read
    /// from `services.toml` as it is now, so the first reconcile after `[emailulator]` is written
    /// already uses it.
    async fn probe_emailulator(&self) -> Option<emailulator::Probe> {
        let recorded = load_services(&self.paths).ok().and_then(|s| s.emailulator).and_then(|e| e.path);
        let previous = self.mail_probe.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let now = emailulator::find_and_probe(
            recorded.as_deref(),
            &self.home,
            previous.as_ref(),
            emailulator::TIMEOUT,
        )
        .await;
        *self.mail_probe.lock().unwrap_or_else(|e| e.into_inner()) = now.clone();
        now
    }

    /// Whether brew's public roots or Yard's CA changed since PHP's CA bundle was made, or one
    /// appeared or went away. Nothing watches brew's `etc`, so the periodic scan asks; PHP reads
    /// the bundle on each connection, so a new one needs no restart.
    /// A PHP, Node or runtime version installed or removed since the defaults were last filled
    /// in, without a command that reconciles (copied in by hand, restored from a backup).
    pub async fn installs_changed(&self) -> bool {
        let state = self.state.lock().await;
        let Some(seen) = &state.installs_seen else { return false };
        let runtimes = match &state.snapshot {
            Some(snap) => snap.runtimes.clone(),
            None => Arc::new(crate::runtimes::load_once(&state.paths, &Default::default())),
        };
        crate::defaults::installed_now(&state.paths, &runtimes, &state.brew, &self.home) != *seen
    }

    pub async fn php_ca_stale(&self) -> bool {
        let state = self.state.lock().await;
        let Some(snap) = &state.snapshot else { return false };
        crate::php_ca::sources(&state.paths, &state.brew) != snap.php_ca
    }

    /// A secured site whose certificate is missing, from another CA, for other names or
    /// close to expiry. Nothing watches `certs/` or the clock, so the periodic scan finds it.
    pub async fn certs_due(&self) -> bool {
        let state = self.state.lock().await;
        let Some(snap) = &state.snapshot else { return false };
        let mut secure = snap.resolution.sites.iter().filter(|s| s.secure).peekable();
        let mail = emailulator::serving_agent(snap.emailulator.as_ref()).is_some();
        let hosts = secure_service_hosts(
            &snap.engines,
            &snap.services,
            &snap.resolution.sites,
            &snap.yard,
            &snap.tld,
            mail,
        );
        if secure.peek().is_none() && hosts.is_empty() {
            return false;
        }
        let now = OffsetDateTime::now_utc();
        if tls::ca_due(&state.paths, now) {
            return true;
        }
        let ca = std::fs::read(state.paths.ca_cert()).ok();
        let now = now.unix_timestamp();
        secure.any(|s| {
            needs_issue(tls::facts_against(&state.paths, &s.name, ca.as_deref()).as_ref(), &s.host, now)
        }) || hosts.iter().any(|(name, host)| {
            needs_issue(tls::service_facts_against(&state.paths, name, ca.as_deref()).as_ref(), host, now)
        })
    }

    /// Yard's CA, made now if it is missing, and whether `security` says the login
    /// keychain trusts it. The CA is made under the reconcile lock, so a reconcile never
    /// signs with one half written.
    pub async fn ca_info(&self, security: &Path) -> Result<CaInfo, YardError> {
        let paths = {
            let state = self.state.lock().await;
            tls::ensure_ca(&state.paths, &services::macos_user(), OffsetDateTime::now_utc())?;
            state.paths.clone()
        };
        let cert = paths.ca_cert();
        let trusted = tls::trusted(security, &cert).await.unwrap_or(false);
        Ok(CaInfo {
            cert: cert.display().to_string(),
            sha256: tls::ca_sha256(&paths)?,
            trusted,
            expires: tls::ca_expires(&paths)?,
        })
    }

    /// `Ok(Err(..))` when nginx rejects the config; `Err` when the test could not run.
    pub async fn test_nginx(&self) -> Result<Result<(), YardError>, YardError> {
        let ports = inherited_ports(self.state.lock().await.snapshot.as_ref());
        Ok(self.nginx_test(&ports).await?.map_err(|output| nginx_rejected(&output, false)))
    }

    /// `nginx -t` with the privileged sockets for `inherit` (none in the standard profile).
    /// Sockets yardd cannot have skip the test: nginx could not start either, and its unit
    /// says why (`PORT_IN_USE`, the helper's refusal).
    async fn nginx_test(&self, inherit: &[u16]) -> Result<Result<(), String>, YardError> {
        if inherit.is_empty() {
            return self.nginx.test(&[]).await;
        }
        match self.supervisor.sockets().get(inherit).await {
            Ok(fds) => self.nginx.test(&fds).await,
            Err(_) => Ok(Ok(())),
        }
    }

    /// Serialized: a second call waits for the first to finish.
    pub async fn reconcile(&self) -> Result<ReconcileReport, YardError> {
        let mail = self.probe_emailulator().await;
        let mut state = self.state.lock().await;
        let result = self.run(&mut state, mail).await;
        state.last_error = result.as_ref().err().cloned();
        // Once per call, after last_error is set: a client refetches what it shows (protocol 2.11).
        self.bus.emit(Event::Reconciled { config_error: state.last_error.clone() });
        if std::mem::take(&mut state.engines_changed) {
            self.bus.emit(Event::EnginesChanged);
        }
        if std::mem::take(&mut state.runtimes_changed) {
            self.bus.emit(Event::RuntimesChanged);
        }
        result
    }

    async fn run(
        &self,
        state: &mut State,
        mail: Option<emailulator::Probe>,
    ) -> Result<ReconcileReport, YardError> {
        let mut report = ReconcileReport::default();

        // 0. The engines: the built-ins, the carried recipes and the user's (recipes spec §7). A
        // recipe that does not load is a warning; its last good version keeps running.
        let (engines, engines_changed) = state.recipes.load(&state.paths);
        state.engines_changed |= engines_changed;
        report.warnings.extend(crate::engines::errors(&engines).into_iter().map(|e| e.message));
        let engines = Arc::new(engines);
        // The runtimes: the carried recipes and the user's (runtimes spec §5.3), each broken
        // one's last good version kept.
        let (runtimes, runtimes_changed) = state.runtime_recipes.load(&state.paths);
        state.runtimes_changed |= runtimes_changed;
        report.warnings.extend(crate::runtimes::errors(&runtimes).into_iter().map(|e| e.message));
        let runtimes = Arc::new(runtimes);

        // 0b. Check the PHP builds' prefixes (runtimes spec §10.3), so a path build counts as
        // installed for all that follows. Then write any default that is missing, and the pins
        // old-PHP sites need, before the config is read (explicit-defaults spec §2.2).
        // What is installed is recorded first, so a version added while this runs is seen by
        // the next scan.
        crate::php_builds::check(&state.paths, &self.home);
        state.installs_seen =
            Some(crate::defaults::installed_now(&state.paths, &runtimes, &state.brew, &self.home));
        let written = crate::defaults::fill(&state.paths, &runtimes, &state.brew);
        state.defaults_written.extend(written);

        // 1. Load config. A parse error keeps the last good state serving.
        let loaded = load_yard(&state.paths).and_then(|y| {
            Ok((y, load_sites(&state.paths)?, load_services(&state.paths)?, Registry::load(&state.paths)?))
        });
        let ((yard, yard_warnings), sites_cfg, services_cfg, mut registry) = loaded?;
        report.warnings.extend(yard_warnings);
        // The shims' fallback while a hand edit leaves yard.toml unreadable (spec §2.4).
        let defaults = yard_core::config::yard::render_defaults(&yard);
        if std::fs::read_to_string(state.paths.defaults_toml()).ok().as_deref() != Some(defaults.as_str())
            && let Err(e) = yard_core::generated::write_atomic(&state.paths.defaults_toml(), &defaults)
        {
            report.warnings.push(format!("could not write {}: {e}", state.paths.defaults_toml().display()));
        }
        // emailulator's agent decides its ports and whether mail.<tld> is served (M4d); it was
        // asked before the lock was taken.
        state.emailulator = mail;
        let mail_agent = emailulator::serving_agent(state.emailulator.as_ref()).cloned();
        let tld = yard.effective_tld().to_string();
        // Moving to a TLD another tool's resolver claims would serve nothing (Herd's `.test`).
        let old_tld = state.snapshot.as_ref().map(|s| s.tld.as_str());
        if old_tld != Some(tld.as_str())
            && let Some(file) = foreign_resolver(&self.resolver_dir, &tld)
        {
            let owner = if tld == "test" && Path::new(HERD_APP).exists() { "Herd" } else { "another tool" };
            let back = old_tld.unwrap_or(DEFAULT_TLD);
            return Err(YardError::new(
                ErrorCode::ResolverForeign,
                format!("{} belongs to {owner}, so .{tld} would not reach Yard", file.display()),
            )
            .with_hint(format!("set `tld` in yard.toml back to {back:?}, or remove it")));
        }

        // 2. Settle ports. A port one of our running units holds is free for that unit.
        let before = registry.clone();
        let own = self.own_ports(state.snapshot.as_ref());
        let is_free = |p: u16| own.contains(&p) || probe::is_free(p, Proto::Tcp);
        let profile = registry.profile;
        let http = registry.ensure(NGINX_HTTP, PortMode::Pinned, Some(profile.http_port()), &is_free)?;
        let https = registry.ensure(NGINX_HTTPS, PortMode::Pinned, Some(profile.https_port()), &is_free)?;
        let dns = registry.ensure(DNSMASQ, PortMode::Pinned, Some(DNSMASQ_PORT), &is_free)?;
        let mut proxies = BTreeSet::new();
        for (name, entry) in &sites_cfg.sites {
            let Some(target) = &entry.proxy else { continue };
            let Ok((_, port)) = sites::parse_proxy_target(target) else { continue };
            let unit = format!("proxy:{name}");
            match registry.ensure(&unit, PortMode::External, Some(port), &is_free) {
                Ok(_) => {
                    proxies.insert(unit);
                }
                Err(e) => report.warnings.push(format!("{unit}: {}", describe(&e))),
            }
        }
        registry.entries.retain(|unit, _| !unit.starts_with("proxy:") || proxies.contains(unit));
        // The agent's ports are its own, recorded so nothing else takes them. An entry the user
        // pinned by hand is dropped first: the agent decides its ports, and `ensure` would keep
        // a pinned one where it is.
        match &mail_agent {
            Some(agent) => {
                for (unit, port) in [(SMTP_UNIT, agent.smtp.port()), (HTTP_UNIT, agent.http.port())] {
                    if registry.entries.get(unit).is_some_and(|e| e.mode != PortMode::External) {
                        registry.entries.remove(unit);
                    }
                    if let Err(e) = registry.ensure(unit, PortMode::External, Some(port), &is_free) {
                        report.warnings.push(format!("{unit}: {}", describe(&e)));
                    }
                }
            }
            None => {
                registry.entries.remove(SMTP_UNIT);
                registry.entries.remove(HTTP_UNIT);
            }
        }
        // A service's ports were pinned when it was added. Reconcile only reads them, and
        // pins a new one the same way when `ports.toml` lost its entry.
        let mut left_out = BTreeMap::new();
        let service_ports = self.settle_service_ports(
            &engines,
            &services_cfg,
            &mut registry,
            &is_free,
            &mut report,
            &mut left_out,
        );

        // 3. Resolve sites.
        let (projects, ignored_managed) = crate::project::read_projects(&sites_cfg, &state.paths);
        let mut resolution =
            sites::resolve(&yard, &sites_cfg, &projects, &tld, http, https, &|p: &Path| p.is_dir());
        sites::mark_ignored(&mut resolution.sites, &ignored_managed);
        crate::project::fill_needs(
            &mut resolution.sites,
            &projects,
            &yard,
            Some((&services_cfg, &engines)),
            state.emailulator.as_ref(),
            &state.brew,
            &state.paths,
        );
        report.warnings.extend(resolution.warnings.iter().cloned());
        // Tunnels run only for sites that resolved, so their ports are settled here.
        let tunnels = tunnel::settle_ports(
            &sites_cfg,
            &resolution.sites,
            &self.tunnels,
            &state.paths,
            &state.brew,
            &mut registry,
            &is_free,
            &mut report.warnings,
        );
        // Shares after tunnels: neither one's entries are the other's to keep or drop. A
        // share's WireGuard port is UDP on every interface.
        let is_free_udp = |p: u16| own.contains(&p) || probe::is_free(p, Proto::Udp);
        let shares = crate::share::settle_ports(
            &sites_cfg,
            &resolution.sites,
            self.tailnet.as_deref(),
            &mut registry,
            &is_free,
            &is_free_udp,
            &mut report.warnings,
        );

        // 4. Issue the certificates secured sites need, which `nginx -t` loads.
        let paths = state.paths.clone();
        let service_hosts = secure_service_hosts(
            &engines,
            &services_cfg,
            &resolution.sites,
            &yard,
            &tld,
            mail_agent.is_some(),
        );
        if issue_certs(&paths, &resolution.sites, &service_hosts, &mut report)? {
            state.nginx_reload_pending = true;
        }

        // 5. Render, and create the user-owned files the rendered ones include.
        let ctx = RenderCtx {
            paths: &paths,
            brew: &state.brew,
            tld: &tld,
            http_port: http,
            https_port: https,
            timezone: &self.timezone,
        };
        // Pools run for the versions sites use; every installed version gets its inis, so
        // the CLI shims load the same extensions and overrides.
        let versions = php_versions(&resolution.sites);
        let mut inis: BTreeSet<PhpBuild> =
            crate::php_builds::installed(&paths, &state.brew).into_iter().collect();
        inis.extend(versions.iter().cloned());
        let mut rendered = BTreeMap::new();
        rendered.insert(paths.nginx_conf(), nginx_main(&ctx));
        rendered.insert(paths.nginx_default_index(), default_index(&ctx, &resolution.sites));
        rendered.insert(paths.dnsmasq_conf(), dnsmasq_conf(&ctx, dns));
        // Sleep follows the files: an instance stopped, removed or no longer set to sleep is
        // not asleep, so this pass starts it and its sites leave `run/sleeping`.
        let may_sleep = |instance: &str| {
            services_cfg.services.get(instance).is_some_and(|e| {
                !e.stopped
                    && effective_sleep(e.sleep_after, yard.service_sleep_after, self.sleeper.default_after())
                        .0
                        .is_some()
            })
        };
        for name in self.sleeper.asleep().keys().filter(|name| !may_sleep(name)) {
            self.sleeper.forget(name);
        }
        for site in &resolution.sites {
            // A PHP site that needs an instance which may sleep asks yardd to wake it (M4e spec
            // §5.1); with sleeping off, no request reaches yardd.
            let wake = matches!(site.kind, SiteKind::Php { .. })
                && !site.needs_setup()
                && instances_for(&services_cfg, &projects, &site.name).iter().any(|i| may_sleep(i));
            let listener = tunnels.get(&site.name).map(|t| TunnelListener {
                port: t.origin_port,
                real_ip_header: tunnel::provider().real_ip_header(),
            });
            let share = shares.get(&site.name).filter(|s| !s.stopped).map(|s| ShareListener { port: s.port });
            rendered.insert(
                paths.nginx_site(&site.name),
                nginx_site(&ctx, site, wake, listener.as_ref(), share.as_ref()),
            );
            if site.needs_setup() {
                rendered.insert(paths.nginx_setup_page(&site.name), setup_page(&ctx, site));
            }
        }
        let no_exts = BTreeMap::new();
        // PHP verifies against brew's roots plus Yard's CA once there is one.
        let ca_inputs = crate::php_ca::read(&paths, &state.brew);
        for v in &inis {
            if let Some(ca) = &ca_inputs {
                rendered.insert(paths.php_ca_bundle(v), ca_bundle(&ctx, v, &ca.public, &ca.ca));
            }
            rendered.insert(paths.php_ini(v), php_ini(&ctx, v, ca_inputs.is_some()));
            rendered.insert(paths.fpm_conf(v), fpm_conf(&ctx, v));
            let exts = yard.extensions.get(v).unwrap_or(&no_exts);
            let conf_d = paths.php_conf_d(v);
            let (brew_files, mirror) = match crate::php_builds::ini_source(&paths, &state.brew, v) {
                Some((dir, mirror)) => (brew_conf_d(&dir), mirror),
                None => (vec![], "10-build-"),
            };
            for (name, text) in brew_inis(&ctx, &brew_files, exts, mirror) {
                rendered.insert(conf_d.join(name), text);
            }
            for (name, entry) in exts {
                if let Some(text) = ext_ini(&ctx, name, entry, &brew_files) {
                    rendered.insert(conf_d.join(format!("50-{name}.ini")), text);
                }
            }
        }
        // Each instance's own config, and each console's `<instance>.<tld>` unless a site has
        // the name.
        let mut service_confs = BTreeMap::new();
        let user = services::macos_user();
        for (instance, entry) in &services_cfg.services {
            let Some(ports) = service_ports.get(instance) else { continue };
            let Some(engine) = engines.get(entry.engine.as_str()) else { continue };
            let Some(home) = services::home(&state.brew, &paths, engine.as_ref(), entry) else { continue };
            if engine.needs_secret()
                && let Err(e) = services::ensure_secret(&paths, instance)
            {
                report.warnings.push(format!("{instance}: cannot make its secret: {e}"));
            }
            let secret = services::secret(&paths, instance);
            let mut ictx = services::instance_ctx(instance, &home, &paths, ports, &user);
            ictx.secret = secret.as_deref();
            if let Some((file, text)) = engine.config_file(&ictx) {
                service_confs.insert(instance.clone(), file.clone());
                rendered.insert(file, text);
            }
            if let Some(console) = engine.console()
                && serves_console(&engines, &services_cfg, &resolution.sites, instance)
            {
                let port = ictx.port(engine.as_ref(), &console.port);
                let overrides = console_overrides(&paths, instance, console.nginx_overrides);
                let site = service_site(
                    &ctx,
                    instance,
                    port,
                    yard.secure_by_default,
                    console.host_header,
                    &overrides,
                );
                rendered.insert(paths.nginx_service(instance), site);
            }
        }
        let serve_mail = mail_agent.is_some() && serves_mail(&resolution.sites);
        if let Some(agent) = mail_agent.as_ref().filter(|_| serve_mail) {
            let host = MailHost {
                host: format!("{MAIL_HOST_LABEL}.{tld}"),
                upstream: agent.http,
                upstream_tls: agent.tls,
                secure: yard.secure_by_default,
            };
            rendered.insert(paths.nginx_service(EMAILULATOR), mail_host(&ctx, &host));
        }
        tunnel::render(&paths, &tunnels, &mut rendered);
        prepare_dirs(
            &paths,
            &resolution.sites,
            &inis,
            &engines,
            &services_cfg,
            serve_mail,
            &tunnels,
            &shares,
        )
        .map_err(io_error)?;

        // 6. Write.
        let mut hashes = state.hashes.clone();
        let mut managed = vec![
            paths.nginx_sites_dir(),
            paths.nginx_setup_dir(),
            paths.nginx_services_dir(),
            paths.tunnels_dir(),
        ];
        for dir in subdirs(&paths.root().join("php")) {
            managed.push(dir.join("conf.d"));
            managed.push(dir);
        }
        let read = |p: &Path| std::fs::read_to_string(p).ok();
        let plan = generated::plan(&rendered, &hashes, &managed, &read, &files_in);
        let applied = generated::apply(&plan, &rendered, &mut hashes).map_err(io_error)?;
        for (path, action) in &plan.actions {
            match action {
                Action::Write | Action::BackupThenWrite => report.written.push(path.clone()),
                Action::Remove | Action::BackupThenRemove => report.removed.push(path.clone()),
                Action::Unchanged | Action::KeepHandEdit => {}
            }
            if matches!(action, Action::BackupThenWrite | Action::BackupThenRemove) {
                let backup = generated::backup_path(path);
                report.warnings.push(format!(
                    "{} was edited by hand; saved it as {}",
                    path.display(),
                    backup.display()
                ));
            }
        }
        for path in &plan.hand_edited {
            report.warnings.push(format!("kept your edit of {}; Yard will not update it", path.display()));
        }
        report.hand_edited = plan.hand_edited.clone();
        if let Some(shim) = &self.shim {
            let wanted: BTreeSet<String> = runtimes.iter().flat_map(|r| r.shims()).collect();
            report.warnings.extend(link_shims(&paths.bin_dir(), shim, &wanted, &paths.shims_state()));
        }

        // 7. Test nginx. Only a failed test rolls back; an nginx that cannot run is a warning.
        // A new certificate is loaded only by a reload.
        let changed: BTreeSet<PathBuf> = applied.changed().map(Path::to_path_buf).collect();
        let nginx_changed =
            state.nginx_reload_pending || changed.iter().any(|p| p.starts_with(paths.nginx_dir()));
        let privileged = profile == Profile::Privileged;
        let inherit = if privileged { vec![http, https] } else { vec![] };
        if nginx_changed || state.snapshot.is_none() {
            match self.nginx_test(&inherit).await {
                Ok(Err(output)) => {
                    generated::rollback(&applied, &mut hashes).map_err(io_error)?;
                    return Err(nginx_rejected(&output, true));
                }
                Ok(Ok(())) => {}
                Err(e) => report.warnings.push(format!("nginx -t did not run: {}", describe(&e))),
            }
        }
        if let Err(e) = hashes.save(&paths.hashes()) {
            report.warnings.push(format!("cannot save {}: {e}", paths.hashes().display()));
        }
        state.hashes = hashes;
        // Only now: until the new confs passed, the old ones still named these files.
        let keep: BTreeSet<&str> = service_hosts.iter().map(|(name, _)| name.as_str()).collect();
        report.removed.extend(prune_certs(&paths, &resolution.sites, &keep));

        // 8. Apply units; restart the ones whose files changed and reload nginx. In the
        // privileged profile nginx inherits the helper's sockets, whose bind is the probe.
        let existing: BTreeSet<String> = self.supervisor.list().into_iter().map(|u| u.name).collect();
        let mut desired = vec![
            UnitSpec {
                name: "dnsmasq".into(),
                program: state.brew.dnsmasq_bin(),
                args: vec![
                    "--keep-in-foreground".into(),
                    OsString::from(format!("--conf-file={}", paths.dnsmasq_conf().display())),
                ],
                env: vec![],
                health: Health::Tcp(dns),
                ports: vec![(dns, Proto::TcpUdp)],
                reload: Reload::Restart,
                stop: libc::SIGTERM,
                inherit: vec![],
                stop_timeout: None,
                start_timeout: None,
                pid_file: None,
            },
            UnitSpec {
                name: "nginx".into(),
                program: self.nginx.program().to_path_buf(),
                args: self.nginx.args(),
                env: vec![],
                health: Health::Tcp(http),
                ports: if privileged { vec![] } else { vec![(http, Proto::Tcp)] },
                reload: Reload::Signal(libc::SIGHUP),
                stop: libc::SIGQUIT,
                inherit: inherit.clone(),
                stop_timeout: None,
                start_timeout: None,
                pid_file: None,
            },
        ];
        let mut restart = vec![];
        if changed.contains(&paths.dnsmasq_conf()) {
            restart.push("dnsmasq".to_string());
        }
        for v in &versions {
            let opt = match crate::php_builds::prefix(&paths, &state.brew, v) {
                Ok(opt) => opt,
                Err(e) => {
                    report.warnings.push(describe(&e));
                    continue;
                }
            };
            let name = fpm_unit(v);
            let conf_d = paths.php_conf_d(v);
            if changed.contains(&paths.fpm_conf(v))
                || changed.contains(&paths.php_ini(v))
                || changed.iter().any(|p| p.starts_with(&conf_d))
            {
                restart.push(name.clone());
            }
            desired.push(UnitSpec {
                name,
                program: Brew::php_fpm(&opt),
                args: vec![
                    "--nodaemonize".into(),
                    "-y".into(),
                    paths.fpm_conf(v).into(),
                    "-c".into(),
                    paths.php_ini(v).into(),
                ],
                env: php_fpm_env(&ctx, v),
                health: Health::Unix(paths.fpm_socket(v)),
                ports: vec![],
                reload: Reload::Signal(libc::SIGUSR2),
                stop: libc::SIGTERM,
                inherit: vec![],
                stop_timeout: None,
                start_timeout: None,
                pid_file: None,
            });
        }
        // An asleep instance keeps its ports and gets no unit, which stops a running one. The
        // unit it would run is kept, for a wake while a later TOML does not parse.
        let mut slept = BTreeMap::new();
        for (instance, entry) in services_cfg.services.iter().filter(|(_, e)| !e.stopped) {
            let Some(ports) = service_ports.get(instance) else { continue };
            let asleep = self.sleeper.is_asleep(instance);
            let (engine, cmd) =
                match services::runnable(&state.brew, &paths, &engines, instance, entry, ports) {
                    Ok(found) => found,
                    Err(missing) => {
                        if !asleep {
                            report.warnings.push(left_out_warning(instance, &missing));
                            left_out.insert(instance.clone(), missing);
                        }
                        continue;
                    }
                };
            let health = engine.health_port();
            let health_port = ictx_port(engine.as_ref(), instance, ports, &health);
            let spec = UnitSpec {
                name: instance.clone(),
                program: cmd.program,
                args: cmd.args,
                env: cmd.env,
                health: Health::Tcp(health_port),
                ports: ports.iter().map(|p| (p.port, Proto::Tcp)).collect(),
                reload: Reload::Restart,
                stop: cmd.stop_signal,
                inherit: vec![],
                stop_timeout: Some(services::STOP_TIMEOUT),
                start_timeout: engine.start_timeout(),
                pid_file: Some(paths.service_pid(instance)),
            };
            if asleep {
                slept.insert(instance.clone(), spec);
                continue;
            }
            if service_confs.get(instance).is_some_and(|conf| changed.contains(conf)) {
                restart.push(instance.clone());
            }
            desired.push(spec);
        }
        let (tunnel_units, tunnel_restarts) =
            tunnel::units(&paths, &state.brew, &self.home, &tunnels, &changed);
        desired.extend(tunnel_units);
        restart.extend(tunnel_restarts);
        if let Some(tailnet) = &self.tailnet {
            desired.extend(crate::share::units(&paths, tailnet, &shares));
        }
        if !existing.contains("nginx")
            && let Some(pid) = self.nginx.stop_orphan().await
        {
            report.warnings.push(format!("stopped nginx (pid {pid}), which an earlier yardd left running"));
        }
        // The shims read which sites need an asleep instance before any unit stops (M4e spec
        // §6.2), so one run during a stop asks for a wake instead of finding a stopping engine.
        write_sleeping(&paths, &resolution.sites, &services_cfg, &projects, &self.sleeper);
        // A unit apply started reads the new files itself; restarting or reloading it on
        // top would start it twice.
        // This apply stops the unit of an instance that fell asleep: a wake waits past that
        // process. One woken before now stays in `desired`, and its process is the instance.
        let units = self.supervisor.list();
        for instance in slept.keys() {
            let pid = units.iter().find(|u| u.name == *instance).and_then(|u| u.pid);
            self.sleeper.set_stopping(instance, pid);
        }
        for spec in desired.iter().filter(|s| services_cfg.services.contains_key(&s.name)) {
            self.sleeper.set_stopping(&spec.name, None);
        }
        state.applied = desired.clone();
        state.slept = slept;
        let started = self.supervisor.apply(desired).await;
        self.supervisor.sockets().release_except(&inherit);
        // nginx sends a new pool's sites to its socket as soon as it reloads, and its call
        // returns: a request in between is a 502. So a pool this pass started listens first.
        let pools: Vec<String> = versions.iter().map(fpm_unit).filter(|n| started.contains(n)).collect();
        await_pools(&self.supervisor, &pools, &mut report).await;
        for name in restart.iter().filter(|n| existing.contains(*n) && !started.contains(*n)) {
            if let Err(e) = self.supervisor.restart(name).await {
                report.warnings.push(format!("restarting {name}: {}", describe(&e)));
            }
        }
        if nginx_changed && existing.contains("nginx") && !started.contains("nginx") {
            match self.supervisor.reload("nginx").await {
                Ok(()) => state.nginx_reload_pending = false,
                Err(e) => report.warnings.push(format!("reloading nginx: {}", describe(&e))),
            }
        } else if started.contains("nginx") {
            state.nginx_reload_pending = false;
        }

        // 9. Resolver: install the new TLD's file, then drop the old one.
        let want = (tld.clone(), dns);
        if state.applied_resolver.as_ref() != Some(&want) {
            match self.helper.install_resolver(&tld, dns).await {
                Ok(()) => {
                    if let Some((old, _)) = state.applied_resolver.take()
                        && old != tld
                        && let Err(e) = self.helper.remove_resolver(&old).await
                    {
                        report.warnings.push(format!("removing the .{old} resolver: {}", describe(&e)));
                    }
                    state.applied_resolver = Some(want);
                }
                Err(e) => report.warnings.push(format!("installing the .{tld} resolver: {}", describe(&e))),
            }
        }

        // 10. Commit.
        if registry != before {
            TomlFile::edit(&paths.ports_toml(), |file| {
                registry.save(file);
                Ok(())
            })?;
        }
        let old: BTreeSet<String> = state
            .snapshot
            .as_ref()
            .map(|s| s.resolution.sites.iter().map(|s| s.name.clone()).collect())
            .unwrap_or_default();
        for site in resolution.sites.iter().filter(|s| !old.contains(&s.name)) {
            self.bus.emit(Event::SiteAdded { site: Box::new(site.clone()) });
        }
        let new: BTreeSet<&str> = resolution.sites.iter().map(|s| s.name.as_str()).collect();
        for name in old.iter().filter(|n| !new.contains(n.as_str())) {
            self.bus.emit(Event::SiteRemoved { name: name.clone() });
        }
        // A stopped instance runs nothing on purpose; only the others were left out.
        left_out.retain(|instance, _| services_cfg.services.get(instance).is_some_and(|e| !e.stopped));
        let snapshot = Snapshot {
            yard,
            sites_cfg,
            services: services_cfg,
            projects,
            ignored_managed,
            registry,
            engines,
            runtimes,
            tld,
            resolution,
            left_out,
            emailulator: state.emailulator.clone(),
            tunnels,
            shares,
            php_ca: ca_inputs.map(|ca| ca.sources),
        };
        *self.published.write().unwrap_or_else(|e| e.into_inner()) = Some(snapshot.clone());
        state.snapshot = Some(snapshot);
        Ok(report)
    }

    /// The registry entries of every instance in `services.toml`, as the `PortRef`s its unit
    /// command takes, main port first. An existing entry is read as it is (a user's edit of
    /// `ports.toml` wins); a missing one is pinned at the first free port from the engine's
    /// usual one, around the ports DBngin and Postgres.app keep. An instance whose port
    /// cannot be had is a warning and has no unit.
    fn settle_service_ports(
        &self,
        engines: &Engines,
        services: &ServicesConfig,
        registry: &mut Registry,
        is_free: &dyn Fn(u16) -> bool,
        report: &mut ReconcileReport,
        left_out: &mut BTreeMap<String, YardError>,
    ) -> BTreeMap<String, Vec<PortRef>> {
        let entries = |i: &str, e: &yard_core::config::services::ServiceEntry| {
            engines
                .get(e.engine.as_str())
                .map(|engine| services::port_entries(engine.as_ref(), i))
                .unwrap_or_default()
        };
        let missing = services
            .services
            .iter()
            .any(|(i, e)| entries(i, e).iter().any(|(n, ..)| !registry.entries.contains_key(n)));
        let reserved = if missing {
            services::reserved(&self.app_dirs, self.usual_ports.as_ref())
        } else {
            Default::default()
        };
        let mut settled = BTreeMap::new();
        'instances: for (instance, entry) in &services.services {
            // An instance whose engine is unknown keeps the ports it has, and gets no new ones.
            let mut ports = vec![];
            for (name, key, usual) in entries(instance, entry) {
                let port = match registry.entries.get(&name) {
                    Some(e) => e.port,
                    None => {
                        let usual =
                            self.usual_ports.as_ref().and_then(|p| p.get(&key)).copied().unwrap_or(usual);
                        match registry.allocate_from(&name, usual, &reserved, is_free) {
                            Ok(port) => port,
                            Err(e) => {
                                report.warnings.push(format!("{instance}: {}", describe(&e)));
                                left_out.insert(instance.clone(), e);
                                continue 'instances;
                            }
                        }
                    }
                };
                ports.push(PortRef { name, port });
            }
            settled.insert(instance.clone(), ports);
        }
        settled
    }

    /// Registered ports whose unit is running now: nginx-http and nginx-https belong to nginx.
    fn own_ports(&self, snapshot: Option<&Snapshot>) -> BTreeSet<u16> {
        let running: BTreeSet<String> = self
            .supervisor
            .list()
            .into_iter()
            .filter(|u| u.state == UnitState::Running)
            .map(|u| u.name)
            .collect();
        let Some(snapshot) = snapshot else { return BTreeSet::new() };
        snapshot
            .registry
            .entries
            .iter()
            .filter(|(unit, _)| running.contains(port_owner(unit, &snapshot.services)))
            .map(|(_, e)| e.port)
            .collect()
    }
}

/// The ports nginx inherits from the helper in the last good state: both nginx ports in the
/// privileged profile, none in the standard one.
fn inherited_ports(snapshot: Option<&Snapshot>) -> Vec<u16> {
    let Some(s) = snapshot.filter(|s| s.registry.profile == Profile::Privileged) else { return vec![] };
    [NGINX_HTTP, NGINX_HTTPS]
        .iter()
        .filter_map(|unit| s.registry.entries.get(*unit).map(|e| e.port))
        .collect()
}

/// The supervised unit behind a registry entry: nginx owns both nginx ports and each tunnel's
/// and share's listener (`nginx-tunnel-<site>`, `nginx-share-<site>`), a share's WireGuard port
/// is its unit's (`share-<site>`), and an instance's other ports (`minio-console`,
/// `<instance>-<port name>`) belong to the instance, the longest name that fits.
pub fn port_owner<'a>(entry: &'a str, services: &ServicesConfig) -> &'a str {
    owner_among(entry, &services.services.keys().map(String::as_str).collect::<Vec<_>>())
}

/// [`port_owner`] among the instances named `instances`.
pub fn owner_among<'a>(entry: &'a str, instances: &[&str]) -> &'a str {
    match entry {
        NGINX_HTTP | NGINX_HTTPS => "nginx",
        _ if entry.starts_with("nginx-tunnel-") || entry.starts_with("nginx-share-") => "nginx",
        // No instance key starts with share- (it is reserved), but one named `share` would.
        _ if entry.starts_with(yard_core::share::UNIT_PREFIX) => entry,
        _ if instances.contains(&entry) => entry,
        _ => instances
            .iter()
            .filter(|i| {
                entry.len() > i.len() + 1 && entry.starts_with(**i) && entry.as_bytes()[i.len()] == b'-'
            })
            .max_by_key(|i| i.len())
            .map_or(entry, |i| &entry[..i.len()]),
    }
}

/// The port of `instance`'s entry with `suffix` (`""`, the main one).
fn ictx_port(
    engine: &dyn yard_core::services::ServiceEngine,
    instance: &str,
    ports: &[PortRef],
    suffix: &str,
) -> u16 {
    let paths = Paths::new("/");
    services::instance_ctx(instance, std::path::Path::new("/"), &paths, ports, "").port(engine, suffix)
}

/// What a console's nginx block ends with: MinIO's `services/minio/overrides.conf` (nginx
/// directives, M4b §5.4), else the override a site named `instance` would have.
fn console_overrides(paths: &Paths, instance: &str, own: bool) -> std::path::PathBuf {
    if own { paths.service_overrides(instance) } else { paths.nginx_override(instance) }
}

pub fn fpm_unit(v: &PhpBuild) -> String {
    format!("php-fpm-{v}")
}

/// The versions served sites run; a site on its setup page runs none.
fn php_versions(sites: &[SiteInfo]) -> BTreeSet<PhpBuild> {
    sites
        .iter()
        .filter(|s| !s.needs_setup())
        .filter_map(|s| match &s.kind {
            SiteKind::Php { php, .. } => php.parse().ok(),
            SiteKind::Proxy { .. } | SiteKind::Other => None,
        })
        .collect()
}

/// Makes the CA when a site is secure and issues each secure site whose certificate
/// `needs_issue`, and likewise each of `hosts`, the `(name, host)` of a secured service host
/// (`minio.<tld>`, `mail.<tld>`). `Ok(true)` when it issued one.
fn issue_certs(
    paths: &Paths,
    sites: &[SiteInfo],
    hosts: &[(String, String)],
    report: &mut ReconcileReport,
) -> Result<bool, YardError> {
    let secure: Vec<&SiteInfo> = sites.iter().filter(|s| s.secure).collect();
    if secure.is_empty() && hosts.is_empty() {
        return Ok(false);
    }
    let now = OffsetDateTime::now_utc();
    tls::ensure_ca(paths, &services::macos_user(), now)?;
    let ca = std::fs::read(paths.ca_cert()).ok();
    let mut issued = false;
    for site in secure {
        let facts = tls::facts_against(paths, &site.name, ca.as_deref());
        if needs_issue(facts.as_ref(), &site.host, now.unix_timestamp()) {
            tls::issue(paths, &site.name, &site.host, now, LEAF_DAYS)?;
            report.written.push(paths.cert(&site.name));
            issued = true;
        }
    }
    for (name, host) in hosts {
        let facts = tls::service_facts_against(paths, name, ca.as_deref());
        if needs_issue(facts.as_ref(), host, now.unix_timestamp()) {
            tls::issue_service(paths, name, host, now, LEAF_DAYS)?;
            report.written.push(paths.services_certs_dir().join(format!("{name}.pem")));
            issued = true;
        }
    }
    Ok(issued)
}

/// Whether `<instance>.<tld>` is served: the instance exists, its engine has a console, and no
/// site took the name.
pub(crate) fn serves_console(
    engines: &Engines,
    services: &ServicesConfig,
    sites: &[SiteInfo],
    instance: &str,
) -> bool {
    services
        .services
        .get(instance)
        .and_then(|e| engines.get(e.engine.as_str()))
        .is_some_and(|e| e.console().is_some())
        && !sites.iter().any(|s| s.name == instance)
}

/// Whether `mail.<tld>` may be served: no site took the name `mail`.
pub(crate) fn serves_mail(sites: &[SiteInfo]) -> bool {
    !sites.iter().any(|s| s.name == MAIL_HOST_LABEL)
}

/// The service hosts served over HTTPS, as `(certificate name, host)`: `minio.<tld>`, and
/// `mail.<tld>` while emailulator's agent serves mail (`mail`). `secure_by_default` decides:
/// a service has no `secure` setting of its own.
fn secure_service_hosts(
    engines: &Engines,
    services: &ServicesConfig,
    sites: &[SiteInfo],
    yard: &yard_core::config::YardConfig,
    tld: &str,
    mail: bool,
) -> Vec<(String, String)> {
    if !yard.secure_by_default {
        return vec![];
    }
    let consoles = services
        .services
        .keys()
        .filter(|i| serves_console(engines, services, sites, i))
        .map(|i| (i.clone(), format!("{i}.{tld}")));
    let mail =
        (mail && serves_mail(sites)).then(|| (EMAILULATOR.to_string(), format!("{MAIL_HOST_LABEL}.{tld}")));
    consoles.chain(mail).collect()
}

/// Waits, up to `POOL_READY_WAIT`, until each of `pools` has left `Starting` (its health check,
/// a connect to its socket, passed, or it failed and will say so in `yard status`). A pool
/// still starting then is a warning: its sites answer 502 until it listens.
async fn await_pools(supervisor: &Supervisor, pools: &[String], report: &mut ReconcileReport) {
    if pools.is_empty() {
        return;
    }
    let deadline = tokio::time::Instant::now() + POOL_READY_WAIT;
    loop {
        let units = supervisor.list();
        let starting: Vec<&String> = pools
            .iter()
            .filter(|p| {
                units
                    .iter()
                    .any(|u| u.name == **p && matches!(u.state, UnitState::Stopped | UnitState::Starting))
            })
            .collect();
        if starting.is_empty() {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            for pool in starting {
                report.warnings.push(format!(
                    "{pool} did not listen within {} s; its sites answer 502 until it does",
                    POOL_READY_WAIT.as_secs()
                ));
            }
            return;
        }
        tokio::time::sleep(POOL_READY_POLL).await;
    }
}

/// The reconcile warning for an instance left out for `why` (`services::missing_program`):
/// `mysql-8.4: <keg> is missing (brew install mysql@8.4)`.
fn left_out_warning(instance: &str, why: &YardError) -> String {
    match &why.hint {
        Some(hint) => format!("{instance}: {} ({hint})", why.message),
        None => format!("{instance}: {}", why.message),
    }
}

/// Removes every `certs/<name>.{pem,key}` whose site is not secure, and any `.yard-tmp`
/// file an interrupted write left there; the same under `certs/services/` for every name
/// not in `keep` (the secured service hosts).
fn prune_certs(paths: &Paths, sites: &[SiteInfo], keep: &BTreeSet<&str>) -> Vec<PathBuf> {
    let secure: BTreeSet<&str> = sites.iter().filter(|s| s.secure).map(|s| s.name.as_str()).collect();
    let stale = |f: &Path, keep: &dyn Fn(&str) -> bool| match f.extension().and_then(|e| e.to_str()) {
        Some("yard-tmp") => true,
        Some("pem" | "key") => f.file_stem().and_then(|s| s.to_str()).is_none_or(|s| !keep(s)),
        _ => false,
    };
    let sites_certs = files_in(&paths.certs_dir()).into_iter().filter(|f| stale(f, &|s| secure.contains(s)));
    let service_certs =
        files_in(&paths.services_certs_dir()).into_iter().filter(|f| stale(f, &|s| keep.contains(s)));
    sites_certs.chain(service_certs).filter(|f| std::fs::remove_file(f).is_ok()).collect()
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    files.sort();
    files
}

/// The `bin/` names reconcile linked for recipe runtimes, as `state/shims.json` records them;
/// a record that cannot be read is empty, so nothing is removed on a guess.
fn recorded_links(state_file: &Path) -> BTreeSet<String> {
    #[derive(serde::Deserialize)]
    struct Record {
        links: Vec<String>,
    }
    std::fs::read_to_string(state_file)
        .ok()
        .and_then(|t| serde_json::from_str::<Record>(&t).ok())
        .map(|r| r.links.into_iter().collect())
        .unwrap_or_default()
}

/// Keeps each `bin/<shim>` a symlink to `shim`: the carried names and every name in `wanted`
/// (the loaded runtimes' shims, runtimes spec §5.3). A link to another `yard-shim` (an older
/// build) is Yard's and is moved; anything else there is the user's and stays, reported. The
/// recipe names it links are recorded in `state_file`; a recorded name no runtime wants any
/// more is removed while it is still a link to a `yard-shim`, and dropped from the record.
fn link_shims(bin: &Path, shim: &Path, wanted: &BTreeSet<String>, state_file: &Path) -> Vec<String> {
    if !shim.is_file() {
        return vec![format!(
            "{} is missing, so the shims in {} are not linked",
            shim.display(),
            bin.display()
        )];
    }
    if let Err(e) = std::fs::create_dir_all(bin) {
        return vec![format!("cannot create {}: {e}", bin.display())];
    }
    let mut warnings = vec![];
    let carried: BTreeSet<&str> = SHIMS.iter().copied().collect();
    let names: BTreeSet<&str> = carried.iter().copied().chain(wanted.iter().map(String::as_str)).collect();
    let mut linked = BTreeSet::new();
    for name in names {
        let link = bin.join(name);
        let ours = match std::fs::read_link(&link) {
            Ok(target) if target == shim => true,
            Ok(target) => target.file_name().is_some_and(|n| n == "yard-shim"),
            Err(_) => link.symlink_metadata().is_err(),
        };
        if !ours {
            warnings.push(format!("{} is not Yard's shim; left it alone", link.display()));
            continue;
        }
        if std::fs::read_link(&link).ok().as_deref() != Some(shim) {
            let _ = std::fs::remove_file(&link);
            if let Err(e) = std::os::unix::fs::symlink(shim, &link) {
                warnings.push(format!("cannot link {}: {e}", link.display()));
                continue;
            }
        }
        if !carried.contains(name) {
            linked.insert(name.to_string());
        }
    }
    for gone in
        recorded_links(state_file).iter().filter(|n| !carried.contains(n.as_str()) && !wanted.contains(*n))
    {
        let link = bin.join(gone);
        if std::fs::read_link(&link).is_ok_and(|t| t.file_name().is_some_and(|n| n == "yard-shim")) {
            let _ = std::fs::remove_file(&link);
        }
    }
    let record = serde_json::json!({ "links": linked.iter().collect::<Vec<_>>() }).to_string() + "\n";
    if std::fs::read_to_string(state_file).ok().as_deref() != Some(record.as_str())
        && let Err(e) = yard_core::generated::write_atomic(state_file, &record)
    {
        warnings.push(format!("could not write {}: {e}", state_file.display()));
    }
    warnings
}

/// Brew's conf.d for one version, without the inis brew left behind for an uninstalled
/// extension (whose `.so` is gone).
pub(crate) fn brew_conf_d(dir: &Path) -> Vec<(String, String)> {
    let mut files = ini_files(dir);
    files.retain(|(_, text)| !is_stale(text, &|p: &Path| p.exists()));
    files
}

/// The `.ini` files in brew's conf.d for one version, as `(name, text)`; a missing
/// directory has none.
pub(crate) fn ini_files(dir: &Path) -> Vec<(String, String)> {
    files_in(dir)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "ini"))
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?.to_string();
            Some((name, std::fs::read_to_string(&p).ok()?))
        })
        .collect()
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

/// Directories nginx and the units write into, and the user-owned files the generated
/// configs include, which must exist before `nginx -t` or a unit starts.
#[allow(clippy::too_many_arguments)]
fn prepare_dirs(
    paths: &Paths,
    sites: &[SiteInfo],
    versions: &BTreeSet<PhpBuild>,
    engines: &Engines,
    services: &ServicesConfig,
    mail: bool,
    tunnels: &BTreeMap<String, tunnel::Planned>,
    shares: &BTreeMap<String, crate::share::Planned>,
) -> std::io::Result<()> {
    for dir in [
        paths.logs_dir(),
        paths.run_dir().join("nginx"),
        paths.nginx_sites_dir(),
        paths.nginx_setup_dir(),
        paths.nginx_services_dir(),
        paths.nginx_dir().join("overrides"),
        paths.engines_dir(),
        paths.tunnels_dir(),
        paths.tunnel_overrides_dir(),
    ] {
        std::fs::create_dir_all(dir)?;
    }
    for site in sites {
        generated::ensure_user_file(&paths.nginx_override(&site.name), USER_OWNED_NGINX)?;
    }
    for site in tunnels.keys() {
        let header = format!(
            "# USER-OWNED — Yard never writes this file. Included only in {site}'s tunnel listener.\n"
        );
        generated::ensure_user_file(&paths.tunnel_override(site), &header)?;
    }
    // tsnet's state directory holds the device's certificate and its key (sharing spec §6).
    for site in shares.keys() {
        for dir in [paths.root().join("tailnet"), paths.tailnet_dir(site)] {
            std::fs::create_dir_all(&dir)?;
            std::fs::set_permissions(
                &dir,
                <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
            )?;
        }
    }
    if mail {
        // mail.<tld>'s block includes the override a site named mail would have.
        generated::ensure_user_file(&paths.nginx_override(MAIL_HOST_LABEL), USER_OWNED_NGINX)?;
    }
    for v in versions {
        generated::ensure_user_file(&paths.php_overrides(v), USER_OWNED_INI)?;
    }
    for (instance, entry) in &services.services {
        let Some(engine) = engines.get(entry.engine.as_str()) else { continue };
        // The file my.cnf, redis.conf or minio.<tld>'s block includes; PostgreSQL has none.
        if let Some(initial) = engine.user_overrides() {
            generated::ensure_user_file(&paths.service_overrides(instance), &initial)?;
        }
        // A console whose block ends with the override a site of its name would have.
        if engine.console().is_some_and(|c| !c.nginx_overrides) {
            generated::ensure_user_file(&paths.nginx_override(instance), USER_OWNED_NGINX)?;
        }
        // The directories the engine lists (redis-server exits at config load when its `dir`
        // is missing). MySQL's and PostgreSQL's init needs the data directory empty or absent,
        // and MinIO makes its own, so they list none.
        for dir in engine.dirs() {
            std::fs::create_dir_all(paths.service_dir(instance).join(dir))?;
        }
    }
    Ok(())
}

/// `rolled_back`: Yard rendered a change and put its previous files back. Otherwise
/// nothing was rendered (an override edit, a restart) and nginx keeps what it had.
fn nginx_rejected(output: &str, rolled_back: bool) -> YardError {
    let first = output
        .lines()
        .find(|l| l.contains("[emerg]"))
        .or_else(|| output.lines().find(|l| !l.trim().is_empty()))
        .unwrap_or("nginx -t failed")
        .trim();
    let (message, hint) = if rolled_back {
        (
            format!("nginx rejected the new config ({first}); Yard kept serving the previous config"),
            "fix the file named above; your change is saved and applies once nginx accepts it",
        )
    } else {
        (
            format!("nginx rejected the config ({first}); nginx keeps serving the config it had"),
            "fix the file named above; Yard applies it when the file changes",
        )
    };
    YardError::new(ErrorCode::NginxConfigInvalid, message)
        .with_hint(hint)
        .with_data(serde_json::json!({ "output": output }))
}

fn io_error(e: std::io::Error) -> YardError {
    YardError::internal(format!("writing generated files: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_builds_pool_is_a_unit_of_its_own() {
        assert_eq!(fpm_unit(&"8.4-zts".parse().unwrap()), "php-fpm-8.4-zts");
        assert_eq!(fpm_unit(&"8.4".parse().unwrap()), "php-fpm-8.4");
    }

    #[test]
    fn a_missing_keg_names_the_command_that_fixes_it() {
        let dir = tempfile::tempdir().unwrap();
        let brew = Brew::new(dir.path());
        let program = dir.path().join("opt/mysql@8.4/bin/mysqld");
        let keg = dir.path().join("opt/mysql@8.4");
        let warning = |brew: &Brew| {
            services::missing_program(brew, "mysql@8.4", &program).map(|e| left_out_warning("mysql-8.4", &e))
        };
        assert_eq!(
            warning(&brew),
            Some(format!("mysql-8.4: {} is missing (brew install mysql@8.4)", keg.display()))
        );
        // A keg with no binary in it is a broken install, which `brew install` would skip.
        std::fs::create_dir_all(&keg).unwrap();
        assert_eq!(
            warning(&brew),
            Some(format!("mysql-8.4: {} is missing (brew reinstall mysql@8.4)", program.display()))
        );
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, "").unwrap();
        assert_eq!(warning(&brew), None);
    }
}
