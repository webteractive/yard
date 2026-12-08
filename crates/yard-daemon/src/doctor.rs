//! `yard doctor`: read-only checks, each non-Ok one with the command that fixes it.
//!
//! yardd runs them against its state. The CLI runs them in-process when yardd is down,
//! and then every check that needs config re-reads the TOML files itself.

use crate::emailulator::{OFFLINE_TIMEOUT, Probe, find_and_probe, is_exec, next_step, serving_agent};
use crate::helper_client::HelperClient;
use crate::reconcile::serves_mail;
use crate::sources::{self, BREW_TIMEOUT, TrustRead};
use crate::state::State;
use crate::tunnel;
use crate::{holder, portscan, services, tls};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use time::OffsetDateTime;
use yard_core::brew::Brew;
use yard_core::config::{ServiceEntry, ServicesConfig, YardConfig, load_services, load_sites, load_yard};
use yard_core::constraint::{best_version, satisfies};
use yard_core::emailulator::{MAIL_HOST_LABEL, MIN_VERSION, NAME as EMAILULATOR, locate};
use yard_core::generated::{Hashes, sha256_hex};
use yard_core::node::{LtsMap, NodeSpec, NodeVersion, install_hint, pick};
use yard_core::paths::RESOLVER_MARKER;
use yard_core::ports::{DNSMASQ, DNSMASQ_PORT, NGINX_HTTP, NGINX_HTTPS, Registry};
use yard_core::project::{Loaded, Projects, ServiceWant};
use yard_core::render::overrides_for;
use yard_core::render::php::{ini_loads, is_stale};
use yard_core::runtimes::RuntimeKind;
use yard_core::runtimes::version::RuntimeVersion;
use yard_core::services::brew_info;
use yard_core::services::engines::{EngineKey, LineSpec, ServiceEngine, SourceSpec, versioned_lines};
use yard_core::services::render::old_php_can_log_in;
use yard_core::services::{instance_name, plain_line};
use yard_core::sources::{tap_dir, tap_of};
use yard_core::tunnel::cloudflared::cert_path;
use yard_core::tunnel::facts::Facts;
use yard_core::{Paths, PhpBuild, PhpVersion, sites};
use yard_proto::helper::{HELPER_REVISION, HelperStatus};
use yard_proto::{
    Check, CheckStatus, DoctorReport, Holder, HolderKind, IgnoredBecause, Need, PortInfo, PortMode,
    PortStatus, SettingSource, ShareInfo, ShareState, SiteInfo, SiteKind, TunnelInfo, TunnelState, UnitInfo,
    UnitState, YardError,
};

/// How many of a failed unit's last log lines the `units` check quotes.
const UNIT_LINES: usize = 5;

pub struct DoctorInput<'a> {
    pub paths: &'a Paths,
    pub brew: &'a Brew,
    pub helper: &'a HelperClient,
    /// yardd's state; `None` when yardd is down.
    pub state: Option<&'a State>,
    pub units: Vec<UnitInfo>,
    pub daemon_running: bool,
    /// `/etc/resolver` outside tests.
    pub resolver_dir: &'a Path,
    /// `/usr/bin/security` outside tests.
    pub security: &'a Path,
    /// What the CLI's shell sets that brew reads (`DoctorParams::client_env`). Empty when
    /// doctor runs in the CLI itself: its environment is then yardd's too.
    pub client_env: BTreeMap<String, String>,
    /// The service instances asleep and since when (M4e); empty without yardd.
    pub sleeping: BTreeMap<String, OffsetDateTime>,
    /// The user's home, where emailulator's installer puts it (M4d).
    pub home: &'a Path,
    /// The tunnels yardd runs, as `tunnels.list` shows them; empty without yardd (M5).
    pub tunnels: Vec<TunnelInfo>,
    /// Whether a host still resolves (`DaemonOptions.resolve_host`).
    pub resolve_host: fn(&str) -> Option<bool>,
    /// The shares yardd runs, as `shares.list` shows them; empty without yardd, when doctor
    /// reads `state/shares.json` instead.
    pub shares: Vec<ShareInfo>,
    /// The `yard-tailnet` shares run (`DaemonOptions.tailnet`).
    pub tailnet: Option<&'a Path>,
}

/// What the config-dependent checks read: yardd's last good snapshot, or the files.
/// A `None` field could not be worked out because a TOML file does not parse.
struct View {
    config_error: Option<YardError>,
    default_php: Option<PhpBuild>,
    tld: Option<String>,
    registry: Option<Registry>,
    /// The resolution warnings, and the sites.
    sites: Option<(Vec<String>, Vec<SiteInfo>)>,
    /// The `yard.toml` the sites were resolved with, and their projects' `.yard`.
    yard: Option<YardConfig>,
    projects: Projects,
    /// The service instances; `None` when `services.toml` does not parse.
    services: Option<ServicesConfig>,
    hashes: Result<Hashes, YardError>,
    /// What emailulator said about itself; `None` when it is not installed.
    emailulator: Option<Probe>,
    /// The engines: the snapshot's, or with no daemon the built-ins and carried recipes.
    engines: std::sync::Arc<yard_core::services::Engines>,
    /// The runtimes: the snapshot's, or with no daemon the carried and user recipes read now.
    runtimes: std::sync::Arc<yard_core::runtimes::Runtimes>,
    /// What yardd's defaults check wrote since it started; empty without yardd.
    defaults_written: Vec<crate::defaults::Written>,
}

impl View {
    fn from_state(state: &State) -> Option<View> {
        let snap = state.snapshot.as_ref()?;
        Some(View {
            config_error: None,
            default_php: snap.yard.default_php.clone(),
            tld: Some(snap.tld.clone()),
            registry: Some(snap.registry.clone()),
            sites: Some((snap.resolution.warnings.clone(), snap.resolution.sites.clone())),
            yard: Some(snap.yard.clone()),
            projects: snap.projects.clone(),
            services: Some(snap.services.clone()),
            hashes: Ok(state.hashes.clone()),
            emailulator: snap.emailulator.clone(),
            engines: snap.engines.clone(),
            runtimes: snap.runtimes.clone(),
            defaults_written: state.defaults_written.clone(),
        })
    }

    /// Asks emailulator as reconcile does, so the offline doctor sees what yardd would.
    async fn from_files(paths: &Paths, brew: &Brew, home: &Path) -> View {
        let recorded = load_services(paths).ok().and_then(|s| s.emailulator).and_then(|e| e.path);
        let emailulator = find_and_probe(recorded.as_deref(), home, None, OFFLINE_TIMEOUT).await;
        let (yard, yard_warnings) = match load_yard(paths) {
            Ok((y, w)) => (Ok(y), w),
            Err(e) => (Err(e), vec![]),
        };
        let sites_cfg = load_sites(paths);
        let registry = Registry::load(paths);
        let services = load_services(paths);
        let config_error =
            [yard.as_ref().err(), sites_cfg.as_ref().err(), registry.as_ref().err(), services.as_ref().err()]
                .into_iter()
                .flatten()
                .next()
                .cloned();
        let tld = match (&yard, &registry) {
            (Ok(y), Ok(_)) => Some(y.effective_tld().to_string()),
            _ => None,
        };
        let engines = std::sync::Arc::new(crate::engines::load_once(paths, &Default::default()));
        let runtimes = std::sync::Arc::new(crate::runtimes::load_once(paths, &Default::default()));
        let mut projects = Projects::new();
        let sites = match (&yard, &sites_cfg, &registry, &tld) {
            (Ok(y), Ok(s), Ok(r), Some(tld)) => {
                let mut warnings = yard_warnings.clone();
                let http = r.entries.get(NGINX_HTTP).map_or(r.profile.http_port(), |e| e.port);
                let https = r.entries.get(NGINX_HTTPS).map_or(r.profile.https_port(), |e| e.port);
                let ignored;
                (projects, ignored) = crate::project::read_projects(s, paths);
                let mut resolution =
                    sites::resolve(y, s, &projects, tld, http, https, &|p: &Path| p.is_dir());
                sites::mark_ignored(&mut resolution.sites, &ignored);
                // A services.toml that does not parse is `config_error`'s to report: reading it as
                // empty would call every `[services]` entry a missing instance.
                let services = services.as_ref().ok().map(|s| (s, engines.as_ref()));
                let mail = emailulator.as_ref();
                crate::project::fill_needs(&mut resolution.sites, &projects, y, services, mail, brew, paths);
                warnings.extend(resolution.warnings);
                Some((warnings, resolution.sites))
            }
            _ => None,
        };
        View {
            config_error,
            default_php: yard.as_ref().ok().and_then(|y| y.default_php.clone()),
            tld,
            registry: registry.ok(),
            sites,
            yard: yard.ok(),
            projects,
            services: services.ok(),
            hashes: Hashes::load(&paths.hashes()),
            emailulator,
            engines,
            runtimes,
            defaults_written: vec![],
        }
    }

    /// The hint for a check skipped because the config does not parse.
    fn config_hint(&self) -> String {
        self.config_error
            .as_ref()
            .and_then(|e| e.hint.clone())
            .unwrap_or_else(|| "fix the file the config check names".into())
    }
}

pub async fn run(input: DoctorInput<'_>) -> DoctorReport {
    let paths = input.paths;
    let brew = input.brew;
    let mut view = match input.state.and_then(View::from_state) {
        Some(view) => view,
        None => View::from_files(paths, brew, input.home).await,
    };
    // yardd's last failure covers more than a parse error: nginx rejecting the config, say.
    if let Some(e) = input.state.and_then(|s| s.last_error.clone()) {
        view.config_error = Some(e);
    }
    let exists = |p: &Path| p.exists();
    let mut checks = vec![];

    let brew_bin = brew.prefix.join("bin/brew");
    checks.push(if exists(&brew_bin) {
        ok("brew", format!("Homebrew is at {}", brew.prefix.display()))
    } else {
        fail(
            "brew",
            format!("Homebrew is not installed ({} is missing)", brew_bin.display()),
            r#"/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)""#,
        )
    });
    for (name, bin) in [("nginx", brew.nginx_bin()), ("dnsmasq", brew.dnsmasq_bin())] {
        let id = format!("formula.{name}");
        checks.push(match brew.require_formula(name, &bin, &exists) {
            Ok(()) => ok(&id, format!("{name} is at {}", bin.display())),
            Err(e) => from_error(&id, &e),
        });
    }
    let installed_php = crate::php_builds::installed(paths, brew);
    checks.push(match (&view.default_php, installed_php.last()) {
        (Some(v), _) => match crate::php_builds::prefix(paths, brew, v) {
            Ok(opt) => ok("formula.php", format!("PHP {v}, the default, is at {}", opt.display())),
            Err(e) => from_error("formula.php", &e),
        },
        // yardd writes a default once a PHP is installed (explicit-defaults spec §2.2).
        (None, Some(newest)) if view.yard.is_some() => warn(
            "formula.php",
            "no default PHP is written in yard.toml",
            format!("yard php default {newest}"),
        ),
        // yard.toml does not parse, so its default is not known; `config` says so.
        (None, Some(newest)) => ok("formula.php", format!("PHP {newest} is installed")),
        (None, None) => match crate::php_builds::prefix(paths, brew, &PhpVersion::FIRST_DEFAULT.into()) {
            Ok(_) => ok("formula.php", "PHP is installed"),
            Err(e) => from_error("formula.php", &e),
        },
    });
    checks.extend(stale_brew_inis(brew, &installed_php));
    checks.extend(php_build_checks(paths, brew, input.home));

    checks.push(match &view.config_error {
        None => ok("config", "yard.toml, sites.toml and ports.toml parse"),
        Some(e) => from_error("config", e),
    });

    checks.push(if input.daemon_running {
        ok("daemon", "yardd is running")
    } else {
        fail("daemon", "yardd is not running", "yard start")
    });

    checks.push(helper_check(input.helper.status().await));

    let helper_root = input.helper.other_root();
    checks.push(resolver(
        &view,
        input.resolver_dir,
        input.daemon_running,
        input.paths.root(),
        helper_root.as_deref(),
    ));

    match &view.registry {
        Some(registry) => {
            let running = portscan::own_units(&input.units);
            let registry = registry.clone();
            let services = view.services.clone().unwrap_or_default();
            let infos = tokio::task::spawn_blocking(move || portscan::infos(&registry, &services, &running))
                .await
                .unwrap_or_default();
            checks.extend(ports(&infos));
        }
        None => checks.push(warn("ports", "not checked while ports.toml does not parse", view.config_hint())),
    }

    checks.push(match &view.hashes {
        Ok(hashes) => generated(paths, hashes),
        Err(e) => from_error("generated", e),
    });

    checks.push(match &view.sites {
        Some((warnings, _)) if !warnings.is_empty() => warn(
            "sites",
            warnings.join("; "),
            "rename or unlink what the warnings name; yard sites shows what is served",
        ),
        Some((_, sites)) => ok("sites", format!("{} sites resolve", sites.len())),
        None => warn("sites", "not checked while the configuration does not parse", view.config_hint()),
    });

    let secured = view.sites.as_ref().is_some_and(|(_, sites)| sites.iter().any(|s| s.secure));
    checks.push(ca(paths, secured, input.security).await);
    checks.extend(php_ca(paths, &installed_php));
    checks.extend(runtime_recipe_checks(&view.runtimes));

    if let Some((_, sites)) = &view.sites {
        checks.extend(sites.iter().filter_map(|site| php_constraint(site, &installed_php)));
        for site in sites {
            checks.extend(project_checks(site, view.yard.as_ref(), &view.projects));
        }
        checks.extend(managed_checks(paths, sites));
        let mut sites = sites.clone();
        let registry = view.runtimes.clone();
        crate::runtimes::fill_sites(&mut sites, paths, &registry, brew);
        let on_brew = on_brew_composer(&sites, paths, brew, &registry);
        let pins = pin_checks(paths, brew, &registry, view.yard.as_ref());
        // A site that needs its own pin is named once, by its pin check.
        // With yard.toml unreadable nothing is known to be unnamed, and a default reads as named.
        let unnamed =
            view.yard.as_ref().map(|y| crate::defaults::unnamed(paths, &registry, y)).unwrap_or_default();
        let runtime = runtime_checks(&sites, &on_brew, &unnamed).into_iter().filter(|c| {
            !pins.iter().any(|(site, key, _)| {
                c.id == format!("runtime-missing:{site}:{key}")
                    || c.id == format!("runtime-spec:{site}:{key}")
                    || c.id == format!("{key}-php:{site}")
            })
        });
        checks.extend(runtime);
        checks.extend(pins.into_iter().map(|(_, _, check)| check));
        if let Some(yard) = &view.yard {
            checks.extend(not_exact_checks(paths, &registry, yard));
        }
        checks.extend(insecure_checks(paths, &registry));
        // What yardd wrote since it started, so a filled-in default is never a surprise.
        checks.extend(view.defaults_written.iter().map(|w| {
            let id = match &w.site {
                None => format!("runtime-default-written:{}", w.key),
                Some(site) => format!("runtime-pin-written:{}:{site}", w.key),
            };
            ok(&id, w.describe())
        }));
        let default = view.yard.as_ref().and_then(|y| y.default_node.clone());
        checks.extend(node_checks(
            &sites,
            default.as_ref(),
            &crate::node::installed(paths),
            &crate::node::lts(paths),
        ));
        checks.extend(composer_brew(paths, brew, &on_brew));
    } else {
        checks.extend(composer_brew(paths, brew, &[]));
    }
    let sites = view.sites.as_ref().map_or(&[][..], |(_, sites)| sites.as_slice());
    if let Some(services) = &view.services {
        checks.extend(old_php_mysql_login(sites, &view.projects, services));
    }
    let trust = ask_trust(brew).await;
    if let Some(services) = &view.services {
        let ask = ServiceView {
            paths,
            brew,
            services,
            trust: &trust,
            units: &input.units,
            daemon_running: input.daemon_running,
            sleeping: &input.sleeping,
            engines: &view.engines,
        };
        checks.extend(service_checks(&ask, sites, &view.projects).await);
    }
    checks.extend(emailulator_checks(&view, input.home));
    checks.extend(tunnel_checks(&input, view.yard.as_ref(), sites).await);
    checks.extend(share_checks(&share_facts(&input), OffsetDateTime::now_utc()));
    checks.extend(
        sources_checks(paths, brew, &trust, view.yard.as_ref(), view.services.as_ref(), &input.client_env)
            .await,
    );
    checks.extend(units(&input.units, input.daemon_running));
    DoctorReport { checks }
}

/// What the share checks read.
pub struct ShareFacts {
    /// Each share's state, from yardd or `state/shares.json`.
    pub shares: Vec<ShareInfo>,
    /// The sites `sites.toml` shares.
    pub configured: BTreeSet<String>,
    pub tailnet_present: bool,
    /// Where each unit's log is (`Paths::logs_dir`).
    pub logs_dir: PathBuf,
}

fn share_facts(input: &DoctorInput<'_>) -> ShareFacts {
    let sites_cfg = match input.state.and_then(|s| s.snapshot.as_ref()) {
        Some(snap) => Some(snap.sites_cfg.clone()),
        None => load_sites(input.paths).ok(),
    };
    let configured: BTreeSet<String> = sites_cfg
        .iter()
        .flat_map(|cfg| cfg.sites.iter())
        .filter(|(_, e)| e.share.is_some())
        .map(|(site, _)| site.clone())
        .collect();
    let shares = if input.daemon_running {
        input.shares.clone()
    } else {
        // yardd is down: what it last heard, for the shares still configured.
        crate::share::state::read(input.paths)
            .into_iter()
            .filter(|(site, _)| configured.contains(site))
            .map(|(site, saved)| ShareInfo {
                unit: crate::share::unit_name(&site),
                site,
                device: saved.device,
                url: None,
                dns_name: saved.dns_name,
                state: saved.state,
                login_url: None,
                key_expiry: saved.key_expiry,
                port: 0,
                wg_port: 0,
                last_error: None,
            })
            .collect()
    };
    ShareFacts {
        shares,
        configured,
        tailnet_present: crate::share::tailnet_present(input.tailnet),
        logs_dir: input.paths.logs_dir(),
    }
}

/// How close a node key's expiry must be to warn (sharing spec §8).
const KEY_EXPIRY_WARN: time::Duration = time::Duration::days(14);

/// Shares (sharing spec §8): `yard-tailnet` is there, and each share says what it waits for: a
/// sign-in, the admin's approval, a node key about to expire. A device Tailscale named other
/// than asked is said in its ok message. Nothing is said unless a share is configured or runs.
/// Its words are a share's: on the tailnet, never public.
pub fn share_checks(facts: &ShareFacts, now: OffsetDateTime) -> Vec<Check> {
    if facts.configured.is_empty() && facts.shares.is_empty() {
        return vec![];
    }
    let mut checks = vec![if facts.tailnet_present {
        ok("share-binary", "yard-tailnet is installed")
    } else {
        from_error("share-binary", &crate::share::tailnet_missing(None))
    }];
    for s in &facts.shares {
        let id = format!("share:{}", s.site);
        let site = &s.site;
        let device = &s.device;
        let log = facts.logs_dir.join(format!("{}.log", s.unit));
        checks.push(match s.state {
            ShareState::Running => {
                let at = s.url.clone().unwrap_or_else(|| "its tailnet name".into());
                let named = s.dns_name.as_deref().and_then(|d| d.split('.').next()).filter(|d| d != device);
                let expiry = s
                    .key_expiry
                    .as_deref()
                    .and_then(|e| OffsetDateTime::parse(e, &time::format_description::well_known::Rfc3339).ok());
                match expiry.filter(|e| *e - now < KEY_EXPIRY_WARN) {
                    Some(e) => warn(
                        &id,
                        if e <= now {
                            format!("{device}'s key expired on {}; it needs signing in again", e.date())
                        } else {
                            format!("{device}'s key expires on {}; it will need signing in again", e.date())
                        },
                        format!("sign {device} in again when yard shares shows a link, or turn off key expiry for it under Machines in the Tailscale admin console"),
                    ),
                    None => ok(
                        &id,
                        match named {
                            Some(real) => format!(
                                "on your tailnet only at {at} (Tailscale named the device {real}, since {device} was taken)"
                            ),
                            None => format!("on your tailnet only at {at}"),
                        },
                    ),
                }
            }
            ShareState::NeedsLogin => warn(
                &id,
                format!("{device} waits to be signed in to your tailnet"),
                format!("yard share {site}"),
            ),
            ShareState::NeedsApproval => warn(
                &id,
                format!("{device} is signed in and waits for approval"),
                format!("approve {device} under Machines in the Tailscale admin console"),
            ),
            ShareState::Starting => warn(&id, format!("{device} is starting"), format!("tail -n 50 {}", log.display())),
            ShareState::Failed | ShareState::Other => fail(
                &id,
                s.last_error.clone().unwrap_or_else(|| format!("{} is not running", s.unit)),
                format!("tail -n 50 {}", log.display()),
            ),
            ShareState::Stopped => ok(&id, format!("stopped; {device} stays signed in and yard share {site} starts it")),
        });
    }
    checks
}

/// Tunnels (tunnels spec §13): cloudflared, each domain's login, each tunnel's state, a named
/// tunnel's credentials, a tunnel Yard made that no site uses, the DNS records Yard left and a
/// tunnelled site's Vite `hot` file. Nothing is said unless a tunnel is configured or running,
/// or `state/tunnels.json` records something. A left record that no longer resolves is dropped
/// from that file by the running yardd only; the CLI's doctor never writes it.
async fn tunnel_checks(input: &DoctorInput<'_>, yard: Option<&YardConfig>, sites: &[SiteInfo]) -> Vec<Check> {
    let paths = input.paths;
    let sites_cfg = match input.state.and_then(|s| s.snapshot.as_ref()) {
        Some(snap) => Some(snap.sites_cfg.clone()),
        None => load_sites(paths).ok(),
    };
    let named: BTreeMap<String, String> = sites_cfg
        .iter()
        .flat_map(|cfg| cfg.sites.iter())
        .filter_map(|(site, entry)| entry.tunnel.as_ref().map(|t| (site.clone(), t.host.get_ref().clone())))
        .collect();
    // A broken file is said, not read as no tunnels: tunnel jobs refuse it too.
    let (facts, broken) = match Facts::load(&paths.tunnels_state()) {
        Ok(facts) => (facts, None),
        Err(e) => (Facts::default(), Some(e)),
    };
    if broken.is_none()
        && named.is_empty()
        && input.tunnels.is_empty()
        && facts.named.is_empty()
        && facts.dns_left.is_empty()
    {
        return vec![];
    }
    let mut checks = vec![];
    if let Some(e) = broken {
        checks.push(fail(
            "tunnel-state",
            e.message,
            format!("fix the JSON in {}", paths.tunnels_state().display()),
        ));
    }
    checks.push(if input.brew.cloudflared_bin().exists() {
        ok("cloudflared", "cloudflared is installed")
    } else {
        fail(
            "cloudflared",
            "cloudflared is not installed",
            format!("brew install {}", tunnel::cloudflared::FORMULA),
        )
    });
    for domain in yard.map_or(&[][..], |y| y.tunnel_domains.as_slice()) {
        if !cert_path(input.home, domain).exists() {
            let e = tunnel::cloudflared::not_logged_in(domain);
            checks.push(warn("tunnel-login", e.message, e.hint.unwrap_or_default()));
        }
    }
    for t in &input.tunnels {
        let id = format!("tunnel:{}", t.site);
        let at = t.url.as_deref().unwrap_or("no URL yet");
        match t.state {
            TunnelState::Ready => checks.push(ok(&id, format!("public at {at}"))),
            TunnelState::Connecting => {
                let log = paths.log(&t.unit);
                checks.push(warn(&id, "connecting to Cloudflare", format!("tail -n 50 {}", log.display())))
            }
            TunnelState::Failed | TunnelState::Backoff => checks.push(fail(
                &id,
                t.last_error.clone().unwrap_or_else(|| format!("{} is not running", t.unit)),
                format!("yard restart {}", t.unit),
            )),
            TunnelState::Stopped | TunnelState::Other => {}
        }
    }
    for (site, host) in &named {
        if let Some(f) = facts.named.get(site).filter(|f| !f.credentials.exists()) {
            checks.push(from_error(
                &format!("tunnel-credentials:{site}"),
                &tunnel::credentials_missing(site, host, f),
            ));
        }
    }
    for (site, f) in &facts.named {
        if f.created_by_yard && !named.contains_key(site) {
            checks.push(warn(
                &format!("tunnel-leftover:{}", f.name),
                format!("the Cloudflare tunnel {} that Yard made for {site} is no longer used", f.name),
                format!("yard untunnel {site}"),
            ));
        }
    }
    checks.extend(left_records(input, &facts).await);
    let tunnelled: BTreeSet<&str> =
        input.tunnels.iter().map(|t| t.site.as_str()).chain(named.keys().map(String::as_str)).collect();
    for site in sites.iter().filter(|s| tunnelled.contains(&s.name.as_str())) {
        let SiteKind::Php { path, docroot, .. } = &site.kind else { continue };
        let hot = Path::new(path).join(docroot).join("hot");
        if hot.is_file() {
            checks.push(warn(
                &format!("tunnel-hot:{}", site.name),
                "Vite's dev server is running, so visitors get pages that load assets from this Mac",
                format!("stop npm run dev, or delete {}", hot.display()),
            ));
        }
    }
    checks
}

/// A warning per `dns_left` record that still resolves or could not be asked. With yardd running,
/// the records that no longer resolve are dropped from the facts file, read again just before
/// it is written so a tunnel job's change in between is kept.
async fn left_records(input: &DoctorInput<'_>, facts: &Facts) -> Vec<Check> {
    let resolve = input.resolve_host;
    let hosts: Vec<String> = facts.dns_left.iter().map(|l| l.host.clone()).collect();
    let answers =
        tokio::task::spawn_blocking(move || hosts.into_iter().map(|h| (resolve(&h), h)).collect::<Vec<_>>())
            .await
            .unwrap_or_default();
    let gone: Vec<&str> =
        answers.iter().filter(|(a, _)| *a == Some(false)).map(|(_, h)| h.as_str()).collect();
    if input.state.is_some() && !gone.is_empty() {
        let file = input.paths.tunnels_state();
        if let Ok(mut now) = Facts::load(&file) {
            now.dns_left.retain(|l| !gone.contains(&l.host.as_str()));
            if let Err(e) = now.save(&file) {
                tracing::warn!("cannot drop gone DNS records: {}", crate::describe(&e));
            }
        }
    }
    facts
        .dns_left
        .iter()
        .filter(|l| !gone.contains(&l.host.as_str()))
        .map(|l| {
            warn(
                &format!("tunnel-dns:{}", l.host),
                format!("the DNS record {} → {} is still there", l.host, l.target),
                format!("delete the CNAME {} in the Cloudflare dashboard", l.host),
            )
        })
        .collect()
}

/// Who catches mail (M4d spec §11): `emailulator`, with `emailulator-version`,
/// `emailulator-status` and `mail-host` warnings. Nothing is said unless a `.yard` asks for
/// emailulator or its LaunchAgent is installed: `[emailulator]` in `services.toml` alone stays
/// after `emailulator service uninstall`, which no Yard command undoes.
fn emailulator_checks(view: &View, home: &Path) -> Vec<Check> {
    let recorded = view.services.as_ref().and_then(|s| s.emailulator.as_ref());
    let listed = view.projects.values().any(|loaded| loaded.ok().is_some_and(|file| file.emailulator));
    let agent = view.emailulator.as_ref().and_then(|p| p.agent.as_ref()).filter(|a| a.installed);
    if !listed && agent.is_none() {
        return vec![];
    }
    let Some(probe) = &view.emailulator else {
        let path = recorded.and_then(|e| e.path.as_deref());
        return locate(path, home, &is_exec).err().map(|e| from_error(EMAILULATOR, &e)).into_iter().collect();
    };
    let mut checks = vec![];
    let old = probe.version.filter(|v| *v < MIN_VERSION);
    if let Some((major, minor, patch)) = old {
        let (a, b, c) = MIN_VERSION;
        checks.push(warn(
            "emailulator-version",
            format!("emailulator {major}.{minor}.{patch} is older than {a}.{b}.{c}"),
            "emailulator self-update",
        ));
    }
    if let Some(why) = &probe.status_error {
        let message = format!("could not ask emailulator: {why}");
        checks.push(warn("emailulator-status", message, "emailulator service status"));
        if probe.agent.is_none() {
            // Nothing known of its agent: that warning is all there is to say, not that the
            // agent is missing.
            return checks;
        }
    }
    let mail_site = view.sites.as_ref().is_some_and(|(_, sites)| !serves_mail(sites));
    // A site's .yard asking for it makes a broken emailulator Yard's failure; the agent alone,
    // with nothing in Yard using it, is a warning.
    let broken = |message: &str, hint: &str| match listed {
        true => fail(EMAILULATOR, message, hint),
        false => warn(EMAILULATOR, message, hint),
    };
    checks.push(match serving_agent(Some(probe)) {
        Some(agent) if agent.answering => {
            let who = match agent.pid {
                Some(pid) => format!("LaunchAgent {} (pid {pid})", agent.label),
                None => format!("LaunchAgent {}", agent.label),
            };
            let ui =
                mail_url(view).filter(|_| !mail_site).unwrap_or_else(|| format!("http://{}", agent.http));
            ok(EMAILULATOR, format!("mail is caught by {who}: SMTP {}, web UI {ui}", agent.smtp))
        }
        Some(_) => broken("emailulator is not answering", "emailulator service status"),
        None if old.is_none() && agent.is_none() => {
            broken("emailulator's LaunchAgent is not installed", next_step(Some(probe)))
        }
        None => broken("emailulator is not answering", next_step(Some(probe))),
    });
    if mail_site && serving_agent(Some(probe)).is_some() {
        let tld = view.tld.as_deref().unwrap_or("yard");
        checks.push(warn(
            "mail-host",
            format!("the site {MAIL_HOST_LABEL} is served at {MAIL_HOST_LABEL}.{tld}, so emailulator's web UI is not"),
            format!("yard unlink {MAIL_HOST_LABEL}"),
        ));
    }
    checks
}

/// `mail.<tld>` with nginx's port, as `services.list` gives it.
fn mail_url(view: &View) -> Option<String> {
    let (tld, registry) = (view.tld.as_deref()?, view.registry.as_ref()?);
    let port_of = |unit: &str, usual: u16| registry.entries.get(unit).map_or(usual, |e| e.port);
    let http = port_of(NGINX_HTTP, registry.profile.http_port());
    let https = port_of(NGINX_HTTPS, registry.profile.https_port());
    let secure = view.yard.as_ref().is_some_and(|y| y.secure_by_default);
    Some(services::host_url(MAIL_HOST_LABEL, tld, secure, http, https))
}

/// A site's Node that cannot run: `node-spec:<site>` for a pin that cannot be read,
/// `node:<site>` for a spec nothing installed meets, and `node-default` once when the
/// default is not installed and a site runs it. Sites without Node get nothing, and
/// nothing reports Ok, so a machine without Node sees the same report as before.
fn node_checks(
    sites: &[SiteInfo],
    default: Option<&NodeSpec>,
    installed: &[NodeVersion],
    lts: &LtsMap,
) -> Vec<Check> {
    let mut checks = vec![];
    let mut on_default = vec![];
    for site in sites {
        let Some(node) = &site.node else { continue };
        if let Some(e) = &node.error {
            let hint = e.hint.clone().unwrap_or_else(|| "yard info shows the site's Node".into());
            checks.push(warn(&format!("node-spec:{}", site.name), e.message.clone(), hint));
            continue;
        }
        if node.source == SettingSource::Default {
            on_default.push(site.name.as_str());
        }
        let Some(spec) = &node.spec else { continue };
        if node.version.is_none() {
            let from = match (&node.file, node.source) {
                (Some(file), _) => file.clone(),
                (None, SettingSource::Default) => "the default".to_string(),
                (None, _) => "yard node use".to_string(),
            };
            checks.push(warn(
                &format!("node:{}", site.name),
                format!("{} needs Node {spec} ({from}), which is not installed", site.name),
                install_hint(&spec),
            ));
        }
    }
    if let Some(default) = default
        && !on_default.is_empty()
        && pick(default, installed, lts).is_none()
    {
        checks.push(warn(
            "node-default",
            format!("the default Node ({default}) is not installed, and {} use it", on_default.join(", ")),
            install_hint(default),
        ));
    }
    checks
}

/// The sites whose Composer is missing and which the shim runs on brew's composer instead
/// (runtimes spec §9.3).
fn on_brew_composer(
    sites: &[SiteInfo],
    paths: &Paths,
    brew: &Brew,
    registry: &yard_core::runtimes::Runtimes,
) -> Vec<String> {
    let Some(recipe) = registry.get("composer").map(|r| r.recipe()) else { return vec![] };
    sites
        .iter()
        .filter(|site| {
            site.runtimes.iter().any(|rt| rt.key == "composer" && rt.version.is_none() && rt.error.is_none())
        })
        .filter(|site| match &site.kind {
            SiteKind::Php { php, .. } => php.parse().is_ok_and(|v| {
                crate::runtimes::brew_composer_runs(
                    paths,
                    brew,
                    recipe,
                    &crate::runtimes::php_full(paths, brew, &v),
                )
            }),
            _ => false,
        })
        .map(|site| site.name.clone())
        .collect()
}

/// Each site's recipe runtimes (runtimes spec §14): one not installed, a pin that cannot be
/// used, a version too new for the site's PHP, and a `[runtimes]` key no runtime defines. A
/// Composer brew's runs (`on_brew`) is not missing: `composer-brew` names those sites.
/// A site whose PHP cannot run the Composer default and that Yard cannot pin itself (a
/// committed `.yard`, or nothing fitting installed): `composer-pin:<site>`, with the line
/// to add or the install (explicit-defaults spec §2.1). Answers `(site, key, check)`.
fn pin_checks(
    paths: &Paths,
    brew: &Brew,
    runtimes: &yard_core::runtimes::Runtimes,
    yard: Option<&YardConfig>,
) -> Vec<(String, String, Check)> {
    let Some(yard) = yard else { return vec![] };
    let mut out = vec![];
    for rt in runtimes.iter().filter(|r| r.kind() == RuntimeKind::Recipe && !r.recipe().requires.is_empty()) {
        let recipe = rt.recipe();
        let default = yard.runtime_defaults.get(&recipe.key);
        for unfit in crate::defaults::unfit(paths, brew, recipe, default) {
            let message = match default {
                Some(d) => format!(
                    "{}'s PHP cannot run {} {d}, the default, and the site has no {} pin of its own",
                    unfit.site, recipe.name, recipe.name
                ),
                None => format!("{}'s PHP needs a {} pin of its own", unfit.site, recipe.name),
            };
            let check = warn(&format!("{}-pin:{}", recipe.key, unfit.site), message, unfit.hint);
            out.push((unfit.site, recipe.key.clone(), check));
        }
    }
    out
}

/// A default in `yard.toml` that is not one version (a hand edit): it is read as the prefix
/// it is, and this names the version it runs now (explicit-defaults spec §2.4).
fn not_exact_checks(
    paths: &Paths,
    runtimes: &yard_core::runtimes::Runtimes,
    yard: &YardConfig,
) -> Vec<Check> {
    let mut checks = vec![];
    if let Some(spec) = &yard.default_node
        && !matches!(spec, NodeSpec::Exact(_))
    {
        let line = format!("default_node = \"{spec}\"");
        checks.push(match pick(spec, &crate::node::installed(paths), &crate::node::lts(paths)) {
            Some(v) => warn(
                "runtime-default-not-exact:node",
                format!("{line} in yard.toml is not one version; it runs Node {v} now"),
                format!("yard node default {v}"),
            ),
            None => warn(
                "runtime-default-not-exact:node",
                format!("{line} in yard.toml is not one version, and no installed Node matches it"),
                install_hint(spec),
            ),
        });
    }
    for (key, spec) in &yard.runtime_defaults {
        if spec.is_exact() {
            continue;
        }
        let Some(rt) = runtimes.get(key) else { continue };
        let line = format!("[runtimes.{key}] default = \"{spec}\"");
        let id = format!("runtime-default-not-exact:{key}");
        let versions = crate::runtimes::versions(paths, rt.recipe());
        checks.push(match yard_core::runtimes::version::pick(spec, &versions) {
            Some(v) => warn(
                &id,
                format!("{line} in yard.toml is not one version; it runs {} {v} now", rt.display()),
                format!("yard runtime default {key} {v}"),
            ),
            None => warn(
                &id,
                format!(
                    "{line} in yard.toml is not one version, and no installed {} matches it",
                    rt.display()
                ),
                format!("yard runtime install {key} {spec}"),
            ),
        });
    }
    checks
}

/// `<key>-insecure:<version>` for each installed version a recipe's `[[insecure]]` range covers:
/// one installed before its advisory keeps running, since refusing it would stop every project
/// on it, so doctor names it and the way off it (runtimes spec §21).
/// `runtime:<key>` (runtimes spec §5.3, §14): a recipe file in `~/.yard/runtimes` that did not
/// load fails, naming its file and line; one whose runtime runs on its last good version, or on
/// the carried recipe it shadowed, warns.
fn runtime_recipe_checks(runtimes: &yard_core::runtimes::Runtimes) -> Vec<Check> {
    let mut checks = vec![];
    for e in runtimes.errors() {
        let key = e.file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let y = e.to_yard_error();
        checks.push(fail(&format!("runtime:{key}"), y.message, y.hint.unwrap_or_default()));
    }
    for rt in runtimes.iter() {
        if let Some(e) = runtimes.stale(rt.key()) {
            let y = e.to_yard_error();
            let message = format!("{} (the {} runtime runs on its last good version)", y.message, rt.key());
            checks.push(warn(&format!("runtime:{}", rt.key()), message, y.hint.unwrap_or_default()));
        }
    }
    checks
}

fn insecure_checks(paths: &Paths, runtimes: &yard_core::runtimes::Runtimes) -> Vec<Check> {
    let mut checks = vec![];
    for rt in runtimes.iter() {
        let recipe = rt.recipe();
        for v in crate::runtimes::versions(paths, recipe) {
            let Some(flaw) = recipe.insecure_for(&v) else { continue };
            checks.push(warn(
                &format!("{}-insecure:{v}", recipe.key),
                format!(
                    "{} {v} is installed and has a known security flaw ({}); {} {} and later are fixed",
                    recipe.name, flaw.advisory, recipe.name, flaw.below
                ),
                format!(
                    "yard runtime install {key} {}, move what runs {v} onto it, then yard runtime uninstall {key} {v}",
                    flaw.below,
                    key = recipe.key
                ),
            ));
        }
    }
    checks
}

/// `unnamed` is [`crate::defaults::unnamed`]: a site falling back to a default `yard.toml` does
/// not name is offered a version, not running "the default".
fn runtime_checks(
    sites: &[SiteInfo],
    on_brew: &[String],
    unnamed: &BTreeMap<String, Option<RuntimeVersion>>,
) -> Vec<Check> {
    let mut checks = vec![];
    for site in sites {
        for rt in &site.runtimes {
            if rt.key == "composer" && on_brew.contains(&site.name) {
                continue;
            }
            let at = format!("{}:{}", site.name, rt.key);
            match (&rt.error, &rt.spec, &rt.version) {
                (Some(e), ..) if e.code == yard_proto::ErrorCode::RuntimeUnknown => {
                    let hint = e.hint.clone().unwrap_or_default();
                    checks.push(warn(
                        &format!("runtime-unknown:{at}"),
                        format!("{}: {}", site.name, e.message),
                        hint,
                    ));
                }
                (Some(e), ..) if e.data.as_ref().is_some_and(|d| d.get("needs_php").is_some()) => {
                    let hint = e.hint.clone().unwrap_or_default();
                    checks.push(warn(
                        &format!("{}-php:{}", rt.key, site.name),
                        format!("{}: {}", site.name, e.message),
                        hint,
                    ));
                }
                (Some(e), ..) => {
                    let hint = e.hint.clone().unwrap_or_else(|| "yard info shows the site's runtimes".into());
                    checks.push(warn(&format!("runtime-spec:{at}"), e.message.clone(), hint));
                }
                (None, Some(spec), None) if rt.file.is_none() && rt.source == SettingSource::Default => {
                    let (message, hint) = match unnamed.get(&rt.key) {
                        // Installed: yardd writes it at its next reconcile, or this does now.
                        Some(Some(v)) => (
                            format!(
                                "{} needs {} {spec}, and yard.toml names no {} default yet",
                                site.name, rt.name, rt.name
                            ),
                            format!("yard runtime default {} {v}", rt.key),
                        ),
                        Some(None) => (
                            format!("{} needs {} {spec}, which is not installed", site.name, rt.name),
                            format!("yard runtime install {} {spec}", rt.key),
                        ),
                        None => (
                            format!(
                                "{} needs {} {spec} (the default), which is not installed",
                                site.name, rt.name
                            ),
                            format!("yard runtime install {} {spec}", rt.key),
                        ),
                    };
                    checks.push(warn(&format!("runtime-missing:{at}"), message, hint));
                }
                (None, Some(spec), None) => {
                    let from = rt.file.clone().unwrap_or_else(|| "yard runtime use".to_string());
                    checks.push(warn(
                        &format!("runtime-missing:{at}"),
                        format!("{} needs {} {spec} ({from}), which is not installed", site.name, rt.name),
                        format!("yard runtime install {} {spec}", rt.key),
                    ));
                }
                _ => {}
            }
        }
    }
    checks
}

/// Brew's `composer`, which the shim falls back to for one release while Yard has none, and
/// the sites (`on_brew`) it runs for.
fn composer_brew(paths: &Paths, brew: &Brew, on_brew: &[String]) -> Option<Check> {
    if crate::runtimes::brew_composer(brew).is_none()
        || yard_core::runtimes::Runtimes::carried()
            .get("composer")
            .is_some_and(|rt| !crate::runtimes::installed(paths, rt.recipe()).is_empty())
    {
        return None;
    }
    let sites = match on_brew {
        [] => String::new(),
        [one] => format!(" (site {one})"),
        many => format!(" (sites {})", many.join(", ")),
    };
    Some(Check {
        id: "composer-brew".into(),
        status: CheckStatus::Ok,
        message: format!(
            "composer runs brew's Composer{sites} until Yard installs its own; Yard picks one per project"
        ),
        hint: Some("yard runtime install composer".into()),
    })
}

const FIREFOX: &str = "/Applications/Firefox.app";

/// Whether browsers trust the CA secured sites use. Asks `security` only once a CA
/// exists, so a machine with no secured site never runs it.
async fn ca(paths: &Paths, secured: bool, security: &Path) -> Check {
    let cert = paths.ca_cert();
    let trusted = if cert.exists() { tls::trusted(security, &cert).await } else { Some(false) };
    let Some(trusted) = trusted else {
        return warn(
            "ca",
            format!(
                "cannot tell whether the Yard CA is trusted: security did not answer within {} s",
                tls::SECURITY_TIMEOUT.as_secs()
            ),
            "yard doctor",
        );
    };
    if trusted {
        let mut message = format!(
            "the Yard CA is trusted in your login keychain; for Node: NODE_EXTRA_CA_CERTS={}",
            cert.display()
        );
        if Path::new(FIREFOX).exists() {
            message.push_str("; Firefox: set security.enterprise_roots.enabled to true in about:config");
        }
        return ok("ca", message);
    }
    if secured {
        warn("ca", "browsers will warn on https sites: the Yard CA is not trusted", "yard trust")
    } else {
        ok("ca", "no site uses HTTPS")
    }
}

/// `php-ca` once a Yard CA exists: whether each installed PHP that Yard has configured verifies
/// against a bundle holding it, through the `openssl.cafile` and `curl.cainfo` it really uses
/// (Yard's `php.ini`, then its `conf.d` in load order, so a user's or a mirrored brew ini that
/// names another file wins). One ok for all, or `php-ca:<v>` warnings.
fn php_ca(paths: &Paths, installed: &[PhpBuild]) -> Vec<Check> {
    let Ok(ca) = std::fs::read_to_string(paths.ca_cert()) else { return vec![] };
    let ca = ca.trim();
    let mut warnings = vec![];
    let mut verified = vec![];
    for v in installed {
        let Ok(ini) = std::fs::read_to_string(paths.php_ini(v)) else { continue };
        let mut files = vec![("php.ini".to_string(), ini)];
        let mut conf_d = crate::reconcile::ini_files(&paths.php_conf_d(v));
        conf_d.sort();
        files.extend(conf_d);
        let mut wrong = vec![];
        for key in ["openssl.cafile", "curl.cainfo"] {
            match yard_core::ini::effective(&files, key) {
                None => wrong.push(format!("nothing sets {key}")),
                Some((file, value)) => {
                    let holds = std::fs::read_to_string(&value).is_ok_and(|t| t.contains(ca));
                    if !holds {
                        wrong.push(format!("{key} in {file} names {value}, which does not hold the Yard CA"));
                    }
                }
            }
        }
        if wrong.is_empty() {
            verified.push(v.clone());
            continue;
        }
        let yards = wrong.iter().all(|w| w.starts_with("nothing") || w.contains(" in php.ini "));
        let hint = if yards {
            "yard stop && yard start".to_string()
        } else {
            format!(
                "add the Yard CA to that bundle, or remove the line from {}",
                paths.php_conf_d(v).display()
            )
        };
        warnings.push(warn(
            &format!("php-ca:{v}"),
            format!("PHP {v} cannot verify https sites' certificates: {}", wrong.join("; ")),
            hint,
        ));
    }
    if !warnings.is_empty() || verified.is_empty() {
        return warnings;
    }
    let bundle = match verified.as_slice() {
        [one] => paths.php_ca_bundle(one),
        _ => paths.root().join("php/<version>/ca-bundle.pem"),
    };
    vec![ok(
        "php-ca",
        format!(
            "PHP {} {} the Yard CA for https calls ({})",
            list(&verified),
            if verified.len() == 1 { "trusts" } else { "trust" },
            bundle.display()
        ),
    )]
}

fn list(versions: &[PhpBuild]) -> String {
    versions.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
}

/// The largest `composer.json` doctor reads.
const COMPOSER_JSON_MAX: u64 = 1 << 20;

/// A project's `composer.json` if it is a regular file of sane size.
fn read_composer_json(file: &Path) -> Option<String> {
    crate::project::read_small(file, COMPOSER_JSON_MAX)
}

/// A warning when a site's `composer.json` `require.php` rules out the version it runs
/// (spec §4.5: advisory only). Nothing for a constraint Yard cannot read.
fn php_constraint(site: &SiteInfo, installed: &[PhpBuild]) -> Option<Check> {
    let SiteKind::Php { path, php, .. } = &site.kind else { return None };
    let text = read_composer_json(&Path::new(path).join("composer.json"))?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let wanted = json.get("require")?.get("php")?.as_str()?;
    let runs: PhpBuild = php.parse().ok()?;
    if satisfies(wanted, runs.version)? {
        return None;
    }
    let hint = match best_version(wanted, installed) {
        Some((v, true)) => format!("yard isolate {v} --site {}", site.name),
        Some((v, false)) => format!("yard php install {v}"),
        None => format!("no PHP Yard supports (7.0–8.5) satisfies {wanted}; change composer.json"),
    };
    let id = format!("php-constraint:{}", site.name);
    Some(warn(&id, format!("{} wants php {wanted} (composer.json) but runs {runs}", site.name), hint))
}

/// `php-build:<build>` for each PHP build file (runtimes spec §10.3): fails for one that does
/// not load or whose prefix failed yardd's check, naming the file to edit, and is ok naming the
/// version and prefix, noting when Yard has no brew build of that line to compare it with.
/// `php-formula-gone:<build>` (§10.5) warns when an installed keg's formula has left
/// shivammathur's tap, read from the tap's files as the trust gate reads them; with the tap
/// missing it says nothing. Yard does nothing on its own about either.
fn php_build_checks(paths: &Paths, brew: &Brew, home: &Path) -> Vec<Check> {
    let mut checks = vec![];
    let (files, errors) = yard_core::php_builds::load_build_files(paths, home);
    for e in errors {
        let file = e.data.as_ref().and_then(|d| d["file"].as_str().map(str::to_string)).unwrap_or_default();
        let stem = Path::new(&file).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        checks.push(fail(&format!("php-build:{stem}"), e.message.clone(), format!("edit {file}")));
    }
    let state = yard_core::php_builds::read_state(paths);
    for build in files {
        let name = build.name.to_string();
        let id = format!("php-build:{name}");
        let file = paths.php_build_files_dir().join(format!("{name}.toml"));
        checks.push(match state.get(&name) {
            None => warn(&id, format!("{name} has not been checked yet"), "yard start: yardd checks it as it starts"),
            Some(c) if c.error.is_some() => {
                fail(&id, format!("{name}: {}", c.error.as_deref().unwrap_or_default()), format!("edit {}", file.display()))
            }
            Some(c) if yard_core::php_builds::mtime(&c.prefix.join("bin/php")) != Some(c.mtime) => warn(
                &id,
                format!("{name}'s bin/php changed since yardd checked it"),
                "yardd checks it again within 30 s",
            ),
            Some(c) => {
                let full = c.full.as_deref().unwrap_or("?");
                let mut message = format!("{name} runs PHP {full} from {}", c.prefix.display());
                if !yard_core::php::SUPPORTED.contains(&build.name.version) {
                    let line = build.name.version;
                    message.push_str(&format!(
                        "; Yard has no brew build of {line} to compare it with, so it checks only what is here"
                    ));
                }
                ok(&id, message)
            }
        });
    }
    let tap = brew.prefix.join("Library/Taps/shivammathur/homebrew-php");
    if tap.is_dir() {
        let exists = |p: &Path| p.exists();
        let read_link = |p: &Path| std::fs::read_link(p).ok();
        for b in brew.installed_php_builds(&exists, &read_link) {
            let formula = format!("php@{b}");
            if tap.join(format!("Formula/{formula}.rb")).exists()
                || tap.join(format!("Aliases/{formula}")).exists()
            {
                continue;
            }
            checks.push(warn(
                &format!("php-formula-gone:{b}"),
                format!(
                    "brew's shivammathur/php no longer has {formula}; its keg stays, but brew's library upgrades can break it"
                ),
                format!("build it yourself and add ~/.yard/runtimes/php/{}-<label>.toml", b.version),
            ));
        }
    }
    checks
}

/// `brew-ini:<v>/<file>` warns about an ini in brew's conf.d that loads a `.so` by a path that
/// is gone: `brew uninstall` of an extension leaves its ini, and brew keeps a user's edited
/// ini, writing its current one beside it as `<file>.default`. Yard skips such a file, but
/// brew's own `php` warns about it on every run, and nothing else ever removes it.
fn stale_brew_inis(brew: &Brew, installed: &[PhpBuild]) -> Vec<Check> {
    let exists = |p: &Path| p.exists();
    let mut checks = vec![];
    for v in installed {
        let dir = brew.php_conf_d(v);
        for (name, text) in crate::reconcile::ini_files(&dir) {
            let Some((module, gone)) =
                ini_loads(&text).find(|(_, value)| value.starts_with('/') && !exists(Path::new(value)))
            else {
                continue;
            };
            let file = dir.join(&name);
            let current = dir.join(format!("{name}.default"));
            let replaced = std::fs::read_to_string(&current)
                .is_ok_and(|t| ini_loads(&t).any(|(m, _)| m == module) && !is_stale(&t, &exists));
            let (message, hint) = if replaced {
                (
                    format!(
                        "PHP {v}'s {name} loads {gone}, which is gone, so {module} does not load; \
                         brew's current ini is {name}.default beside it"
                    ),
                    format!("mv {} {}", current.display(), file.display()),
                )
            } else {
                (
                    format!(
                        "PHP {v}'s {name} loads {gone}, which is gone (brew uninstall leaves the ini); \
                         brew's own php warns about it on every run"
                    ),
                    format!("rm {}", file.display()),
                )
            };
            checks.push(warn(&format!("brew-ini:{v}/{name}"), message, hint));
        }
    }
    checks
}

/// `project-file:<site>` for a site served from a `.yard`: fails while the file does not
/// parse or asks for what is not installed, warns when it lists an extension switched off
/// in `yard.toml`. `yard-php-ignored:<site>` warns that a `.yard-php` beside it is unused.
fn project_checks(site: &SiteInfo, yard: Option<&YardConfig>, projects: &Projects) -> Vec<Check> {
    let (Some(file), SiteKind::Php { path, php, .. }) = (&site.project_file, &site.kind) else {
        return vec![];
    };
    let id = format!("project-file:{}", site.name);
    let off: Vec<&str> = match (projects.get(&site.name).and_then(Loaded::ok), yard, php.parse::<PhpBuild>())
    {
        (Some(project), Some(yard), Ok(v)) => project
            .extensions
            .iter()
            .filter(|e| {
                yard.extensions
                    .get(&v)
                    .and_then(|exts| exts.iter().find(|(k, _)| k.eq_ignore_ascii_case(&e.module)))
                    .is_some_and(|(_, entry)| !entry.enabled)
            })
            .map(|e| e.module.as_str())
            .collect(),
        _ => vec![],
    };
    let mut checks = vec![if let Some(e) = &site.project_error {
        from_error(&id, e)
    } else if !site.needs.is_empty() {
        let message = format!("{} needs {}", site.name, Need::describe_all(&site.needs));
        fail(&id, message, format!("cd {path} && yard init"))
    } else if let Some(first) = off.first() {
        let message = format!("{} lists {}, which is off for PHP {php}", site.name, off.join(", "));
        warn(&id, message, format!("yard ext enable {first} --php {php}"))
    } else {
        ok(&id, format!("{} is served as {file} says", site.name))
    }];
    let yard_php = Path::new(path).join(".yard-php");
    if yard_php.exists() {
        checks.push(warn(
            &format!("yard-php-ignored:{}", site.name),
            format!("{} has a .yard, so {} is ignored", site.name, yard_php.display()),
            format!("delete {}", yard_php.display()),
        ));
    }
    checks
}

/// The managed `.yard` files that are not used (managed-file spec §6):
/// `managed-file-ignored:<site>` warns of one a committed `.yard` hides,
/// `managed-file-mismatch:<name>` of one written for another directory, and
/// `managed-file-orphan:<name>`, information only, of one no linked project can use.
fn managed_checks(paths: &Paths, sites: &[SiteInfo]) -> Vec<Check> {
    let mut checks = vec![];
    for site in sites {
        let (Some(ignored), SiteKind::Php { path, .. }) = (&site.ignored_managed_file, &site.kind) else {
            continue;
        };
        let file = &ignored.file;
        checks.push(match ignored.because {
            IgnoredBecause::Committed => warn(
                &format!("managed-file-ignored:{}", site.name),
                format!("{} has a committed .yard, so {file} is ignored", site.name),
                format!("rm {file}"),
            ),
            IgnoredBecause::OtherProject => warn(
                &format!("managed-file-mismatch:{}", site.name),
                format!("{file} is for {}, not {path}", ignored.project.as_deref().unwrap_or("no project")),
                format!("cd {path} && yard init --replace"),
            ),
            // yardd sets `because` itself; `Other` exists only for a client.
            IgnoredBecause::Other => continue,
        });
    }
    let linked = |name: &str| sites.iter().any(|s| s.name == name && matches!(s.kind, SiteKind::Php { .. }));
    let Ok(dirs) = std::fs::read_dir(paths.managed_sites_dir()) else { return checks };
    let mut orphans: Vec<String> = dirs
        .flatten()
        .filter_map(|d| d.file_name().into_string().ok())
        .filter(|name| !linked(name) && paths.managed_project_file(name).symlink_metadata().is_ok())
        .collect();
    orphans.sort();
    for name in orphans {
        let file = paths.managed_project_file(&name);
        // `yard link` links the directory it runs in: the one the file was written for.
        let project = crate::project::read_project_file(&file)
            .and_then(Result::ok)
            .and_then(|text| yard_core::project::parse_managed(&text, &file).ok()?.1);
        let hint = match project {
            Some(dir) => format!("cd {} && yard link {name}", dir.display()),
            None => format!("yard link {name}"),
        };
        checks.push(Check {
            id: format!("managed-file-orphan:{name}"),
            status: CheckStatus::Ok,
            message: format!("{} belongs to no linked site", file.display()),
            hint: Some(hint),
        });
    }
    checks
}

// ---- Service instances (spec M4b §10) ----

/// What the service checks read.
struct ServiceView<'a> {
    paths: &'a Paths,
    brew: &'a Brew,
    services: &'a ServicesConfig,
    trust: &'a Trust,
    units: &'a [UnitInfo],
    daemon_running: bool,
    sleeping: &'a BTreeMap<String, OffsetDateTime>,
    engines: &'a yard_core::services::Engines,
}

/// One group per instance (`service:<i>`, `service-data:<i>`, `service-line:<i>`), one
/// `service-need:<site>` for each site whose `.yard` asks for an instance that is not
/// running, and `service-deprecated:<i>` from one `brew info` for every instance's formula.
/// A check with nothing to say is left out, as `php-constraint` is.
async fn service_checks(view: &ServiceView<'_>, sites: &[SiteInfo], projects: &Projects) -> Vec<Check> {
    let mut checks = vec![];
    for (instance, entry) in &view.services.services {
        checks.extend(instance_state(view, instance, entry));
        let Some(engine) = view.engines.get(entry.engine.as_str()) else { continue };
        checks.extend(instance_data(view.paths, instance, entry, engine.as_ref()));
        checks.extend(instance_line(view.brew, instance, entry, engine.as_ref()));
    }
    for site in sites {
        checks.extend(site_needs(view, site, projects));
    }
    checks.extend(recipe_checks(view));
    checks.extend(deprecated(view.brew, view.services, view.trust).await);
    checks
}

/// The recipe checks (recipes spec §12): `engine:<key>` for a recipe file that did not load (a
/// warning while its engine runs on its last good version), `engine-program:<i>` for an instance
/// whose download, npm or path program is gone, `engine-version:<i>` for one that runs another
/// version than its recipe pins, `service-exposed:<i>` for a running recipe instance listening
/// beyond loopback, and `programs-unused` for install roots nothing names.
fn recipe_checks(view: &ServiceView<'_>) -> Vec<Check> {
    let mut checks = vec![];
    for e in view.engines.errors() {
        let key = e.file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let y = e.to_yard_error();
        checks.push(fail(&format!("engine:{key}"), y.message, y.hint.unwrap_or_default()));
    }
    for key in view.engines.keys() {
        if let Some(e) = view.engines.stale(&key) {
            let y = e.to_yard_error();
            let message = format!("{} (the {key} engine runs on its last good version)", y.message);
            checks.push(warn(&format!("engine:{key}"), message, y.hint.unwrap_or_default()));
        }
    }
    let registry = yard_core::ports::Registry::load(view.paths).ok();
    for (instance, entry) in &view.services.services {
        let Some(engine) = view.engines.get(entry.engine.as_str()) else { continue };
        let brewed = matches!(engine.source(), SourceSpec::Brew { .. } | SourceSpec::BrewLines(_));
        if !brewed
            && let Err(e) = services::runnable(view.brew, view.paths, view.engines, instance, entry, &[])
            && e.code == yard_proto::ErrorCode::EngineNotInstalled
        {
            checks.push(fail(&format!("engine-program:{instance}"), e.message, e.hint.unwrap_or_default()));
        }
        if let SourceSpec::Download { version, .. } | SourceSpec::Npm { version, .. } = engine.source()
            && let Some(runs) = entry.version.as_deref()
            && runs != version
        {
            let mut check = ok(
                &format!("engine-version:{instance}"),
                format!("{instance} runs {} {runs}; its recipe pins {version}", engine.display()),
            );
            check.hint = Some(format!("yard engines install {}", engine.key()));
            checks.push(check);
        }
        let running = view.daemon_running
            && view.units.iter().any(|u| u.name == *instance && u.state == UnitState::Running);
        if running && engine.origin() != yard_core::services::engines::Origin::BuiltIn {
            let names = services::port_entries(engine.as_ref(), instance);
            let ports: Vec<u16> = names
                .iter()
                .filter_map(|(n, ..)| registry.as_ref()?.entries.get(n).map(|e| e.port))
                .collect();
            let exposed: Vec<String> = ports
                .into_iter()
                .flat_map(holder::listen_addrs)
                .filter(|a| !holder::is_loopback(a))
                .collect();
            if !exposed.is_empty() {
                checks.push(warn(
                    &format!("service-exposed:{instance}"),
                    format!("{instance} listens on {}, beyond this Mac's loopback", exposed.join(", ")),
                    format!("bind it to 127.0.0.1 in the {} recipe's run.command", engine.key()),
                ));
            }
        }
    }
    let unused = crate::programs::unused(view.paths, view.services, view.engines);
    if !unused.is_empty() {
        let size: u64 = unused.iter().map(|d| dir_size(d)).sum();
        let programs = view.paths.programs_dir();
        let names: Vec<String> =
            unused.iter().map(|d| d.strip_prefix(&programs).unwrap_or(d).display().to_string()).collect();
        let mut check = ok(
            "programs-unused",
            format!(
                "{} in {} that nothing uses: {}",
                yard_core::present::bytes_text(size),
                programs.display(),
                names.join(", ")
            ),
        );
        check.hint = Some("yard engines install <key> or yard service remove sweeps them".into());
        checks.push(check);
    }
    checks
}

/// The bytes of every file under `dir`.
fn dir_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            _ => e.metadata().map(|m| m.len()).unwrap_or(0),
        })
        .sum()
}

/// Whether the instance runs, from yardd's units. Without yardd only what the file says
/// is known: that the user stopped it.
fn instance_state(view: &ServiceView<'_>, instance: &str, entry: &ServiceEntry) -> Option<Check> {
    let id = format!("service:{instance}");
    if entry.stopped {
        return Some(ok(&id, format!("{instance} is stopped; you stopped it")));
    }
    // Knowable without yardd, and the reason reconcile leaves an instance out.
    if let Err(missing) = services::runnable(view.brew, view.paths, view.engines, instance, entry, &[]) {
        let hint = missing.hint.unwrap_or_default();
        return Some(warn(&id, format!("{instance} cannot run: {}", missing.message), hint));
    }
    if !view.daemon_running {
        return None;
    }
    if let Some(since) = view.sleeping.get(instance) {
        return Some(ok(
            &id,
            format!("{instance} is sleeping since {}; it wakes on use", local_time(*since)),
        ));
    }
    let unit = view.units.iter().find(|u| u.name == instance);
    Some(match unit.map(|u| &u.state) {
        Some(UnitState::Running) => ok(&id, format!("{instance} is running")),
        Some(UnitState::Starting) => ok(&id, format!("{instance} is starting")),
        Some(UnitState::Backoff { .. }) => warn(
            &id,
            format!("{instance} stopped and yardd is about to start it again"),
            format!("yard service logs {instance}"),
        ),
        Some(UnitState::Failed { last_lines }) => {
            let unit = unit?;
            fail(&id, failure(unit, last_lines), format!("yard service restart {instance}"))
        }
        // The supervisor never reports `Other`; it exists only for a client.
        Some(UnitState::Stopped | UnitState::Other) => {
            warn(&id, format!("{instance} is not running"), format!("yard service restart {instance}"))
        }
        None => warn(
            &id,
            format!("yardd runs no {instance}: reconcile left it out"),
            "yard ports check shows a port it could not have",
        ),
    })
}

/// `14:02` in the machine's time zone. The `time` crate refuses the local offset in a
/// process with threads, so this asks libc, whose `localtime_r` is safe in one.
fn local_time(time: OffsetDateTime) -> String {
    let secs: libc::time_t = time.unix_timestamp();
    // SAFETY: `tm` is plain data that `localtime_r` fills; both pointers are valid.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return format!("{:02}:{:02} UTC", time.hour(), time.minute());
    }
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// `services/<i>/data/` for the database engines, whose init makes it. Yard never
/// re-initializes data on its own. Any other engine's directory is made by reconcile and may be
/// empty, or the engine makes its own, so none is checked.
fn instance_data(
    paths: &Paths,
    instance: &str,
    entry: &ServiceEntry,
    engine: &dyn ServiceEngine,
) -> Option<Check> {
    engine.databases()?;
    let id = format!("service-data:{instance}");
    let data = paths.service_data(instance);
    let problem = match std::fs::read_dir(&data) {
        Ok(mut files) => files.next().is_none().then(|| format!("{} is empty", data.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(format!("{} is missing", data.display())),
        Err(e) => Some(format!("cannot read {}: {e}", data.display())),
    };
    Some(match problem {
        None => ok(&id, format!("{instance} has its data")),
        Some(problem) => {
            let add = Need::Service { engine: entry.engine.to_string(), version: entry.version.clone() };
            fail(
                &id,
                format!("{instance} has no data: {problem}, and Yard never re-initializes it on its own"),
                format!("yard service remove {instance} && {}", add.command()),
            )
        }
    })
}

/// An instance on the plain formula (`mysql-9.7` on `mysql`) whose keg has moved to a
/// newer line than its name says (spec §5): `brew upgrade mysql` did it, and the engine
/// upgrades the instance's data in place.
fn instance_line(
    brew: &Brew,
    instance: &str,
    entry: &ServiceEntry,
    engine: &dyn ServiceEngine,
) -> Option<Check> {
    let lines = engine.lines()?;
    let formula = entry.formula.as_deref()?;
    if formula != lines.base_formula {
        return None;
    }
    let line = entry.version.as_deref()?;
    let keg = std::fs::read_link(brew.prefix.join("opt").join(formula)).ok()?;
    let now = plain_line(engine, &keg.file_name()?.to_string_lossy())?;
    if now == line {
        return None;
    }
    let hint = format!("yard service add {} --version {}", engine.key(), lines.default_line);
    Some(warn(
        &format!("service-line:{instance}"),
        format!(
            "{instance} now runs {} {now}: brew upgrade moved {formula} past {line}, and {} upgrades an instance's data in place and cannot go back",
            engine.display(),
            engine.display(),
        ),
        hint,
    ))
}

/// The `.yard` `[services]` entries of a site, whose instance is stopped, failed or not
/// added. A missing instance already fails the site's `project-file` check; this says
/// which one and how to add it.
fn site_needs(view: &ServiceView<'_>, site: &SiteInfo, projects: &Projects) -> Vec<Check> {
    let Some(project) = projects.get(&site.name).and_then(Loaded::ok) else { return vec![] };
    let id = format!("service-need:{}", site.name);
    let mut checks = vec![];
    for (engine, want) in &project.services {
        if view.engines.get(engine.as_str()).is_none() {
            checks.push(warn(
                &id,
                format!(
                    "{}'s .yard asks for the {engine} service, which this Mac has no recipe for",
                    site.name
                ),
                format!("add ~/.yard/engines/{engine}.toml"),
            ));
            continue;
        }
        let (instance, entry) = match want {
            ServiceWant::Line(line) => {
                let name = instance_name(engine.as_str(), Some(line));
                let entry = view.services.services.get(&name);
                (name, entry)
            }
            ServiceWant::Default => match services::default_instance(view.services, engine) {
                Some(name) => (name.to_string(), view.services.services.get(name)),
                None => (instance_name(engine.as_str(), None), None),
            },
        };
        let asks = format!("{}'s .yard asks for {instance}", site.name);
        let failed = view.daemon_running
            && view.units.iter().any(|u| u.name == instance && matches!(u.state, UnitState::Failed { .. }));
        match entry {
            None => {
                let version = match want {
                    ServiceWant::Line(line) => Some(line.clone()),
                    ServiceWant::Default => None,
                };
                let add = Need::Service { engine: engine.to_string(), version };
                checks.push(warn(&id, format!("{asks}, which is not added"), add.command()));
            }
            Some(entry) if entry.stopped => checks.push(warn(
                &id,
                format!("{asks}, which is stopped"),
                format!("yard service start {instance}"),
            )),
            Some(_) if failed => checks.push(warn(
                &id,
                format!("{asks}, which has failed"),
                format!("yard service restart {instance}"),
            )),
            Some(_) => {}
        }
    }
    checks
}

/// `php-mysql-login:<site>`: PHP 7.0 to 7.3's mysqlnd logs in only with
/// `mysql_native_password`, which Yard turns on for MySQL 8 and MySQL 9 no longer has, so such
/// a site whose `.yard` asks for a MySQL 9 instance cannot connect (M4b spec §16).
fn old_php_mysql_login(sites: &[SiteInfo], projects: &Projects, services: &ServicesConfig) -> Vec<Check> {
    sites
        .iter()
        .filter_map(|site| {
            let SiteKind::Php { php, .. } = &site.kind else { return None };
            let version = php.parse::<PhpVersion>().ok()?;
            if version >= (PhpVersion { major: 7, minor: 4 }) {
                return None;
            }
            let project = projects.get(&site.name).and_then(Loaded::ok)?;
            // MySQL's by definition: the login is MySQL's (M4b spec §16).
            let mysql = EngineKey::new("mysql").ok()?;
            let instance = match project.services.get(&mysql)? {
                ServiceWant::Line(line) => instance_name(mysql.as_str(), Some(line)),
                ServiceWant::Default => services::default_instance(services, &mysql)?.to_string(),
            };
            if old_php_can_log_in(&instance) {
                return None;
            }
            let file = site.project_file.as_deref().unwrap_or(".yard");
            Some(warn(
                &format!("php-mysql-login:{}", site.name),
                format!(
                    "{} runs PHP {php}, which logs in to MySQL only with mysql_native_password, \
                     and {instance} has none (MySQL 9 removed it)",
                    site.name
                ),
                format!("use mysql = \"8.4\" in {file}"),
            ))
        })
        .collect()
}

/// `service-deprecated:<i>` for each instance whose formula brew has deprecated or
/// disabled, from one `brew info --json=v2` for the formulae it would answer for (`askable`).
/// A brew that cannot answer is a warning, never an error.
async fn deprecated(brew: &Brew, services: &ServicesConfig, trust: &Trust) -> Vec<Check> {
    let mut formulae: Vec<&str> = vec![];
    for formula in services.services.values().filter_map(|e| e.formula.as_deref()) {
        if !formulae.contains(&formula) && askable(brew, trust, formula) {
            formulae.push(formula);
        }
    }
    // With no brew the `brew` check already fails; a formula brew would refuse is left out.
    if formulae.is_empty() || !brew.brew_bin().exists() {
        return vec![];
    }
    let mut args = vec!["info", "--json=v2"];
    args.extend(&formulae);
    let cannot = |why: String| {
        vec![warn(
            "service-deprecated",
            format!("cannot ask brew whether the service formulae are deprecated: {why}"),
            format!("brew info {}", formulae.join(" ")),
        )]
    };
    let answer = match tokio::time::timeout(BREW_TIMEOUT, sources::brew_stdout(brew, &args)).await {
        Err(_) => return cannot(format!("brew did not answer within {} s", BREW_TIMEOUT.as_secs())),
        Ok(Err(e)) => return cannot(e.message),
        Ok(Ok(answer)) => answer,
    };
    let (true, out, _) = answer else {
        let tail = answer.2.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it printed nothing");
        return cannot(tail.trim().to_string());
    };
    let Ok(described) = brew_info::parse(&out) else { return cannot("its answer did not parse".into()) };
    let describes = |f: &brew_info::Formula, name: &str| {
        f.full_name == name || f.name == name || f.aliases.iter().any(|a| a == name)
    };
    // brew sets a deprecation date ahead of time and only marks the formula deprecated once it
    // passes; until then brew itself says nothing, and neither does doctor.
    let warned: Vec<(&String, &ServiceEntry, String)> = services
        .services
        .iter()
        .filter_map(|(instance, entry)| {
            let formula = entry.formula.as_deref()?;
            let f = described.iter().find(|f| describes(f, formula))?;
            let what = if f.disabled {
                match &f.disable_date {
                    Some(date) => format!("which brew has disabled (since {date})"),
                    None => "which brew has disabled".to_string(),
                }
            } else if f.deprecated {
                match &f.disable_date {
                    Some(date) => format!("which brew has deprecated and disables on {date}"),
                    None => "which brew has deprecated, with no date set to disable it".to_string(),
                }
            } else {
                return None;
            };
            Some((instance, entry, what))
        })
        .collect();
    let specs: BTreeMap<&str, &LineSpec> = warned
        .iter()
        .filter_map(|(_, entry, _)| Some((entry.engine.as_str(), versioned_lines(entry.engine.as_str())?)))
        .collect();
    let current = current_lines(brew, &specs.values().copied().collect::<Vec<_>>()).await;
    warned
        .into_iter()
        .map(|(instance, entry, what)| {
            let formula = entry.formula.as_deref().unwrap_or_default();
            let hint = versioned_lines(entry.engine.as_str())
                .and_then(|spec| replacement_line(entry, spec, &current, &describes))
                .map(|line| format!("yard service add {} --version {line}", entry.engine))
                .unwrap_or_else(|| format!("brew info {formula}"));
            warn(
                &format!("service-deprecated:{instance}"),
                format!("{instance} runs {formula}, {what}"),
                hint,
            )
        })
        .collect()
}

/// `brew info` for each engine's default line and plain formula (`mysql@8.4`, `mysql`), the
/// lines a deprecated instance's hint can point at. A second call, so a brew that no longer
/// has one of them costs only the hint: any failure is no answer.
async fn current_lines(brew: &Brew, specs: &[&LineSpec]) -> Vec<brew_info::Formula> {
    let mut names: Vec<String> = vec![];
    for spec in specs {
        names.push(format!("{}@{}", spec.base_formula, spec.default_line));
        names.push(spec.base_formula.to_string());
    }
    if names.is_empty() {
        return vec![];
    }
    let mut args = vec!["info", "--json=v2"];
    args.extend(names.iter().map(String::as_str));
    match tokio::time::timeout(BREW_TIMEOUT, sources::brew_stdout(brew, &args)).await {
        Ok(Ok((true, out, _))) => brew_info::parse(&out).unwrap_or_default(),
        _ => vec![],
    }
}

/// The line a deprecated instance moves to: the engine's default line, else the line brew's
/// plain formula is on, whichever brew has current and the instance is not already on.
fn replacement_line(
    entry: &ServiceEntry,
    spec: &LineSpec,
    current: &[brew_info::Formula],
    describes: &dyn Fn(&brew_info::Formula, &str) -> bool,
) -> Option<String> {
    let formula = entry.formula.as_deref().unwrap_or_default();
    let usable = |f: &brew_info::Formula| !f.deprecated && !f.disabled && !describes(f, formula);
    let name = format!("{}@{}", spec.base_formula, spec.default_line);
    let default =
        current.iter().find(|f| describes(f, &name) && usable(f)).map(|_| spec.default_line.to_string());
    default.or_else(|| {
        let plain = current.iter().find(|f| describes(f, spec.base_formula) && usable(f))?;
        spec.plain_line(&plain.version)
    })
}

// ---- Brew sources (spec M4b §8) ----

/// What brew said about trust, asked once per doctor run and shared by the checks.
enum Trust {
    /// There is no brew to ask.
    NoBrew,
    Read(TrustRead),
    /// Why brew could not be asked.
    Unreadable(String),
}

async fn ask_trust(brew: &Brew) -> Trust {
    if !brew.brew_bin().exists() {
        return Trust::NoBrew;
    }
    match tokio::time::timeout(BREW_TIMEOUT, sources::read_trust_state(brew)).await {
        Ok(Ok(read)) => Trust::Read(read),
        Ok(Err(e)) => Trust::Unreadable(e.message),
        Err(_) => Trust::Unreadable(format!("brew did not answer within {} s", BREW_TIMEOUT.as_secs())),
    }
}

/// Whether `brew info` may name `formula`. Brew 6 refuses the whole call when any formula is
/// from a tap it does not trust, and `info <tap>/<formula>` may tap the tap, which a
/// read-only doctor must not do. So a formula is named only when it is homebrew/core's, or its
/// tap is already tapped and brew would load it (it is trusted, or brew predates trust).
/// When trust could not be read only homebrew/core's are named.
fn askable(brew: &Brew, trust: &Trust, formula: &str) -> bool {
    if tap_of(formula).is_none() {
        return true;
    }
    let loads = match trust {
        Trust::Read(TrustRead::Store(store)) => store.trusts(formula),
        Trust::Read(TrustRead::Predates { .. }) => true,
        Trust::NoBrew | Trust::Unreadable(_) => false,
    };
    let tapped = tap_dir(formula).is_some_and(|dir| brew.prefix.join("Library/Taps").join(dir).is_dir());
    loads && tapped
}

/// `sources:brew` (brew older than 6.0, with no tap trust), `sources:trust` (an installed
/// formula from a Yard tap that brew does not trust) and `sources:env` (settings of the
/// CLI's shell that brew reads and yardd's environment lacks). Brew is only ever asked
/// questions: doctor never installs, trusts or runs `brew services`.
async fn sources_checks(
    paths: &Paths,
    brew: &Brew,
    trust: &Trust,
    yard: Option<&YardConfig>,
    services: Option<&ServicesConfig>,
    client_env: &BTreeMap<String, String>,
) -> Vec<Check> {
    let mut checks = vec![];
    match trust {
        Trust::NoBrew => {}
        Trust::Read(TrustRead::Predates { major }) => checks.push(warn(
            "sources:brew",
            format!("Homebrew {major} predates tap trust (6.0), so Yard cannot gate installs from third-party taps"),
            "brew update",
        )),
        Trust::Read(TrustRead::Store(store)) => {
            // Without a readable yard.toml the extensions brew installed are not known: the
            // config check says so.
            if let Some(yard) = yard {
                for formula in sources::installed(paths, brew, yard, services).await {
                    if !store.trusts(&formula) {
                        checks.push(warn(
                            "sources:trust",
                            format!(
                                "{formula} is installed but brew does not trust it, so brew will refuse to install, upgrade or remove it"
                            ),
                            format!("yard source trust {formula}"),
                        ));
                    }
                }
            }
        }
        Trust::Unreadable(why) => checks.push(cannot_ask_trust(why)),
    }
    let own = |key: &str| std::env::var(key).ok();
    let differing = env_differences(client_env, &own);
    if !differing.is_empty() {
        checks.push(warn(
            "sources:env",
            format!(
                "your shell sets {}, which yardd's environment lacks or sets differently, so the brew Yard runs does not see it",
                differing.join(", ")
            ),
            "put it in ~/.homebrew/brew.env",
        ));
    }
    checks
}

fn cannot_ask_trust(why: &str) -> Check {
    warn("sources:trust", format!("cannot ask brew what it trusts: {why}"), "brew trust --json=v1 shows why")
}

/// The brew settings in `client_env` (`XDG_CONFIG_HOME`, which moves brew's trust file, and
/// the `HOMEBREW_FORBIDDEN_*` policies) that `own` does not have, or has differently.
/// Names only: a value is never printed.
fn env_differences<'a>(
    client_env: &'a BTreeMap<String, String>,
    own: &dyn Fn(&str) -> Option<String>,
) -> Vec<&'a str> {
    client_env
        .iter()
        .filter(|(key, _)| *key == "XDG_CONFIG_HOME" || key.starts_with("HOMEBREW_FORBIDDEN_"))
        .filter(|(key, value)| own(key).as_deref() != Some(value.as_str()))
        .map(|(key, _)| key.as_str())
        .collect()
}

/// 1 when any check failed; warnings alone still exit 0.
pub fn exit_code(report: &DoctorReport) -> i32 {
    i32::from(report.checks.iter().any(|c| c.status == CheckStatus::Fail))
}

fn resolver(view: &View, dir: &Path, daemon_running: bool, root: &Path, helper_root: Option<&Path>) -> Check {
    let Some(tld) = &view.tld else {
        return warn("resolver", "not checked while the configuration does not parse", view.config_hint());
    };
    // A scratch root: the resolver is the helper's root's, and this yardd leaves it alone.
    if let Some(theirs) = helper_root {
        return warn(
            "resolver",
            format!(
                "the helper serves {}, so .{tld} names on this Mac resolve through that root's dnsmasq, not this one's; install the helper for this root only if this root should own the Mac's resolver",
                theirs.display()
            ),
            format!("sudo yard --root {} helper install", root.display()),
        );
    }
    let dns = view.registry.as_ref().and_then(|r| r.entries.get(DNSMASQ)).map_or(DNSMASQ_PORT, |e| e.port);
    let file = dir.join(tld);
    // yardd installs the resolver on start, and again after a restart.
    let reinstall = if daemon_running { "yard stop && yard start" } else { "yard start" };
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return fail(
                "resolver",
                format!("{} is missing, so .{tld} names do not resolve", file.display()),
                reinstall,
            );
        }
        Err(e) => {
            return fail(
                "resolver",
                format!("cannot read {}: {e}", file.display()),
                format!("ls -l {}", file.display()),
            );
        }
    };
    if text.lines().next() != Some(RESOLVER_MARKER) {
        return fail(
            "resolver",
            format!("{} belongs to another tool, so .{tld} names do not reach Yard", file.display()),
            format!(
                "set `tld` in yard.toml to another name, or remove {} if nothing uses it",
                file.display()
            ),
        );
    }
    let port = text.lines().find_map(|l| l.strip_prefix("port ")).and_then(|p| p.trim().parse::<u16>().ok());
    if port != Some(dns) {
        let found = port.map_or("no port".to_string(), |p| format!("port {p}"));
        return warn(
            "resolver",
            format!("{} sends .{tld} to {found}, but dnsmasq listens on {dns}", file.display()),
            reinstall,
        );
    }
    ok("resolver", format!("{} sends .{tld} to dnsmasq on 127.0.0.1:{dns}", file.display()))
}

/// A Fail per held pinned or preferred port, a Warn per external port nothing listens on.
/// An `auto` port that is taken moves on the next reconcile, so it is not reported.
fn ports(infos: &[PortInfo]) -> Vec<Check> {
    let mut checks = vec![];
    for info in infos {
        let unit = &info.unit;
        let port = info.port;
        match (info.status, info.mode) {
            (PortStatus::InUse, PortMode::Pinned | PortMode::Preferred) => {
                let mode = yard_core::ports::mode_str(info.mode);
                let holder = holder::label(info.holder.as_ref());
                let stop = match &info.holder {
                    Some(h) => stop_command(h, port),
                    None => format!("sudo lsof -nP -iTCP:{port} -sTCP:LISTEN names it"),
                };
                checks.push(fail(
                    "ports",
                    format!("port {port} ({unit}, {mode}) is held by {holder}"),
                    format!("{stop}, or move {unit} with yard ports set {unit} <port>"),
                ));
            }
            (PortStatus::ExternalNotListening, _) => {
                let name = unit.strip_prefix("proxy:").unwrap_or(unit);
                checks.push(warn(
                    "ports",
                    format!("nothing listens on port {port}, which {unit} proxies to"),
                    format!("start the app on port {port}, or yard unproxy {name}"),
                ));
            }
            _ => {}
        }
    }
    if checks.is_empty() {
        checks.push(ok("ports", format!("{} registered ports are free or Yard's", infos.len())));
    }
    checks
}

fn stop_command(h: &Holder, port: u16) -> String {
    match h.kind {
        HolderKind::Herd => "herd stop".into(),
        HolderKind::BrewServices => "brew services stop <formula> (brew services list names it)".into(),
        HolderKind::Docker => format!("docker ps --filter publish={port} names the container to stop"),
        HolderKind::Dbngin => "quit DBngin, or stop the server it runs on that port".into(),
        HolderKind::PostgresApp => "quit Postgres.app, or stop its server".into(),
        HolderKind::Yard => format!("stop the Yard that runs pid {}", h.pid),
        HolderKind::Unknown | HolderKind::Other => format!("kill {}", h.pid),
    }
}

/// Generated files whose content no longer matches the hash Yard stored when it wrote them.
fn generated(paths: &Paths, hashes: &Hashes) -> Check {
    let edited: Vec<&PathBuf> = hashes
        .0
        .iter()
        .filter(|(path, stored)| {
            std::fs::read_to_string(path).is_ok_and(|text| sha256_hex(&text) != **stored)
        })
        .map(|(path, _)| path)
        .collect();
    if edited.is_empty() {
        return ok("generated", format!("{} generated files are as Yard wrote them", hashes.0.len()));
    }
    let list: Vec<String> = edited
        .iter()
        .map(|path| match overrides_for(paths, path) {
            Some(o) => format!("{} (edit {} instead)", path.display(), o.display()),
            None => path.display().to_string(),
        })
        .collect();
    let files: Vec<String> = edited.iter().map(|p| format!("{:?}", p.display().to_string())).collect();
    warn(
        "generated",
        format!("edited by hand, so Yard no longer updates them: {}", list.join("; ")),
        format!("move your changes into the file named after each, then rm {}", files.join(" ")),
    )
}

/// What a failed unit's check says: why it stopped and its last lines.
fn failure(u: &UnitInfo, last_lines: &[String]) -> String {
    let tail = &last_lines[last_lines.len().saturating_sub(UNIT_LINES)..];
    let error = u.last_error.as_deref().unwrap_or("it stopped restarting");
    format!("{} failed: {error}\n{}", u.name, tail.join("\n"))
}

fn units(units: &[UnitInfo], daemon_running: bool) -> Vec<Check> {
    if daemon_running && units.is_empty() {
        return vec![fail(
            "units",
            "yardd runs no units, so no site is served",
            "fix what the config check names; yardd retries on the next change",
        )];
    }
    let mut checks: Vec<Check> = units
        .iter()
        .filter_map(|u| {
            let UnitState::Failed { last_lines } = &u.state else { return None };
            Some(fail("units", failure(u, last_lines), format!("yard restart {}", u.name)))
        })
        .collect();
    if checks.is_empty() {
        checks.push(ok("units", "no unit has failed"));
    }
    checks
}

/// The helper is judged by its revision, not its version: every release bumps the version, and
/// only a changed helper needs `sudo yard helper install` (M7 spec §8.2).
fn helper_check(status: Result<HelperStatus, YardError>) -> Check {
    match status {
        Ok(s) if s.revision == HELPER_REVISION => {
            ok("helper", format!("the helper {} (revision {}) is running", s.version, s.revision))
        }
        Ok(s) => warn(
            "helper",
            format!("the helper is revision {}, but yard needs revision {HELPER_REVISION}", s.revision),
            "sudo yard helper install",
        ),
        Err(e) => {
            let hint = e.hint.clone().unwrap_or_else(|| "sudo yard helper install".into());
            fail("helper", e.message, hint)
        }
    }
}

fn ok(id: &str, message: impl Into<String>) -> Check {
    Check { id: id.into(), status: CheckStatus::Ok, message: message.into(), hint: None }
}

fn warn(id: &str, message: impl Into<String>, hint: impl Into<String>) -> Check {
    Check { id: id.into(), status: CheckStatus::Warn, message: message.into(), hint: Some(hint.into()) }
}

fn fail(id: &str, message: impl Into<String>, hint: impl Into<String>) -> Check {
    Check { id: id.into(), status: CheckStatus::Fail, message: message.into(), hint: Some(hint.into()) }
}

fn from_error(id: &str, e: &YardError) -> Check {
    let hint = e.hint.clone().unwrap_or_else(|| "yard doctor --json shows the details".into());
    fail(id, e.message.clone(), hint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::VERSION;

    #[test]
    fn a_helper_of_another_version_but_this_revision_is_ok() {
        let c = helper_check(Ok(HelperStatus { version: "0.0.9".into(), revision: HELPER_REVISION }));
        assert_eq!(c.status, CheckStatus::Ok, "{c:?}");
        assert!(c.message.contains("0.0.9"), "{c:?}");
    }

    #[test]
    fn a_helper_of_another_revision_asks_for_install() {
        let r = HELPER_REVISION + 1;
        let c = helper_check(Ok(HelperStatus { version: VERSION.into(), revision: r }));
        assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
        assert_eq!(c.hint.as_deref(), Some("sudo yard helper install"));
        assert_eq!(
            c.message,
            format!("the helper is revision {r}, but yard needs revision {HELPER_REVISION}")
        );
    }

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn only_the_brew_settings_that_differ_are_named() {
        let own = |key: &str| match key {
            "XDG_CONFIG_HOME" => Some("/same".to_string()),
            "HOMEBREW_FORBIDDEN_FORMULAE" => Some("yardd's own".to_string()),
            _ => None,
        };
        let client = env(&[
            ("XDG_CONFIG_HOME", "/same"),
            ("HOMEBREW_FORBIDDEN_FORMULAE", "the shell's"),
            ("HOMEBREW_FORBIDDEN_CASKS", "x"),
            ("HOMEBREW_NO_AUTO_UPDATE", "1"),
            ("PATH", "/shell"),
        ]);
        // The same value is nothing to say; only the two policies differ, and the rest is
        // not a setting doctor compares at all.
        assert_eq!(
            env_differences(&client, &own),
            ["HOMEBREW_FORBIDDEN_CASKS", "HOMEBREW_FORBIDDEN_FORMULAE"]
        );
        assert!(env_differences(&env(&[("XDG_CONFIG_HOME", "/same")]), &own).is_empty());
        assert!(env_differences(&BTreeMap::new(), &own).is_empty());
    }

    /// A brew prefix whose PHP `v` conf.d holds `files`, as `(name, text)`.
    fn brew_with(v: PhpVersion, files: &[(&str, &str)]) -> (tempfile::TempDir, Brew) {
        let dir = tempfile::tempdir().unwrap();
        let brew = Brew::new(dir.path());
        let conf_d = brew.php_conf_d(&v.into());
        std::fs::create_dir_all(&conf_d).unwrap();
        for (name, text) in files {
            std::fs::write(conf_d.join(name), text).unwrap();
        }
        (dir, brew)
    }

    #[test]
    fn an_ini_left_by_brew_uninstall_is_a_warning_to_remove_it() {
        let v = PhpVersion { major: 8, minor: 4 };
        let (_dir, brew) = brew_with(
            v,
            &[
                ("20-xdebug.ini", "[xdebug]\nzend_extension=\"/gone/xdebug@8.4/xdebug.so\"\n"),
                ("ext-opcache.ini", "zend_extension=\"opcache.so\"\n"),
            ],
        );
        let checks = stale_brew_inis(&brew, &[v.into()]);
        let file = brew.php_conf_d(&v.into()).join("20-xdebug.ini");
        assert_eq!(checks.len(), 1, "a bare name is PHP's to find: {checks:?}");
        assert_eq!(checks[0].id, "brew-ini:8.4/20-xdebug.ini");
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].message.contains("/gone/xdebug@8.4/xdebug.so"), "{}", checks[0].message);
        assert_eq!(checks[0].hint.as_deref(), Some(format!("rm {}", file.display()).as_str()));
    }

    #[test]
    fn a_stale_ini_beside_brews_current_one_is_replaced_by_it() {
        let v = PhpVersion { major: 7, minor: 4 };
        let (dir, brew) = brew_with(v, &[]);
        let so = dir.path().join("opt/phpredis@7.4/redis.so");
        std::fs::create_dir_all(so.parent().unwrap()).unwrap();
        std::fs::write(&so, "").unwrap();
        let conf_d = brew.php_conf_d(&v.into());
        std::fs::write(conf_d.join("20-redis.ini"), "extension=\"/gone/redis@7.4/redis.so\"\n").unwrap();
        std::fs::write(conf_d.join("20-redis.ini.default"), format!("extension=\"{}\"\n", so.display()))
            .unwrap();
        let checks = stale_brew_inis(&brew, &[v.into()]);
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert!(checks[0].message.contains("redis does not load"), "{}", checks[0].message);
        let file = conf_d.join("20-redis.ini");
        assert_eq!(
            checks[0].hint.as_deref(),
            Some(format!("mv {}.default {}", file.display(), file.display()).as_str())
        );
    }

    #[test]
    fn nothing_is_said_when_every_ini_loads() {
        let v = PhpVersion { major: 8, minor: 4 };
        let (_dir, brew) = brew_with(v, &[("ext-intl.ini", "extension=\"intl.so\"\n")]);
        assert!(stale_brew_inis(&brew, &[v.into()]).is_empty());
        assert!(
            stale_brew_inis(&brew, &[PhpVersion { major: 7, minor: 0 }.into()]).is_empty(),
            "no conf.d, nothing to say"
        );
    }
}
