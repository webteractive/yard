//! Shares in yardd (sharing spec §6): which shares a reconcile runs, their two ports, the
//! `share-<site>` unit running `yard-tailnet`, what each reported, and the processes a killed
//! yardd left. Nothing here touches a tunnel: a share and a tunnel only share patterns.

pub mod keychain;
pub mod monitor;
pub mod state;

use crate::describe;
use crate::probe::Proto;
use crate::supervisor::{Health, Reload, UnitSpec};
use keychain::NodeStore;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use yard_core::Paths;
use yard_core::config::SitesConfig;
use yard_core::ports::Registry;
use yard_core::share::control::{NodeState, NodeStatus};
use yard_core::share::{UNIT_PREFIX, listener_entry, unit, valid_login_url};
use yard_proto::{ErrorCode, PortMode, ShareInfo, ShareState, SiteInfo, UnitInfo, UnitState, YardError};

/// How long a share's unit may take to answer on its control socket.
pub const START_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an orphaned `yard-tailnet` gets after SIGTERM.
const ORPHAN_GRACE: Duration = Duration::from_secs(5);

const LISTENER_PREFIX: &str = "nginx-share-";

/// A share a reconcile settled: its device, whether `--keep-device` stopped it, nginx's
/// loopback listener and the device's WireGuard port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub device: String,
    pub stopped: bool,
    pub port: u16,
    pub wg_port: u16,
}

/// What a running share last said, and why asking it failed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Live {
    pub status: Option<NodeStatus>,
    pub error: Option<String>,
}

/// Share state that is not in a file. yardd's `Context` and the monitor share one.
#[derive(Debug, Default)]
pub struct Runtime {
    pub live: Mutex<BTreeMap<String, Live>>,
    /// The unit pid each share's node was started in with `init`, so a process gets it once.
    pub inited: Mutex<BTreeMap<String, u32>>,
    /// Read by the monitor while it asks shares, and written by `shares.remove`, so a question
    /// asked before a share was removed cannot save its node state after the Keychain item is
    /// deleted.
    pub busy: Arc<tokio::sync::RwLock<()>>,
}

impl Runtime {
    pub fn live(&self, site: &str) -> Option<Live> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner).get(site).cloned()
    }

    /// Forgets what `site`'s share said, once it is gone.
    pub fn forget(&self, site: &str) {
        self.live.lock().unwrap_or_else(PoisonError::into_inner).remove(site);
        self.inited.lock().unwrap_or_else(PoisonError::into_inner).remove(site);
    }
}

/// `share-<site>`.
pub fn unit_name(site: &str) -> String {
    unit(site)
}

/// `TAILNET_MISSING`: the `yard-tailnet` binary is not where yardd runs it from.
pub fn tailnet_missing(path: Option<&Path>) -> YardError {
    let where_ = path.map_or_else(|| "beside yardd".to_string(), |p| format!("at {}", p.display()));
    YardError::new(ErrorCode::TailnetMissing, format!("yard-tailnet is not installed {where_}"))
        .with_hint("reinstall Yard (brew reinstall --cask yard), or build it with cargo build --release")
}

/// Whether `tailnet` names a `yard-tailnet` that exists.
pub fn tailnet_present(tailnet: Option<&Path>) -> bool {
    tailnet.is_some_and(Path::exists)
}

/// The shares this reconcile settles, with their ports in `registry` (both `auto`): one for
/// each site that resolved and has a `[share]`, stopped ones included, since a kept device
/// keeps its ports. While `yard-tailnet` is missing each share is a warning and settles
/// nothing. The entries of every share not settled are dropped; a tunnel's never are.
#[allow(clippy::too_many_arguments)]
pub fn settle_ports(
    sites_cfg: &SitesConfig,
    sites: &[SiteInfo],
    tailnet: Option<&Path>,
    registry: &mut Registry,
    is_free_tcp: &dyn Fn(u16) -> bool,
    is_free_udp: &dyn Fn(u16) -> bool,
    warnings: &mut Vec<String>,
) -> BTreeMap<String, Planned> {
    let present = tailnet_present(tailnet);
    let mut planned = BTreeMap::new();
    for site in sites {
        let name = site.name.as_str();
        let Some(entry) = sites_cfg.sites.get(name).and_then(|e| e.share.as_ref()) else { continue };
        if !present {
            warnings.push(format!("{}: {}", unit(name), describe(&tailnet_missing(tailnet))));
            continue;
        }
        let ports = registry
            .ensure(&listener_entry(name), PortMode::Auto, None, is_free_tcp)
            .and_then(|p| Ok((p, registry.ensure(&unit(name), PortMode::Auto, None, is_free_udp)?)));
        match ports {
            Ok((port, wg_port)) => {
                planned.insert(
                    name.to_string(),
                    Planned { device: entry.device().to_string(), stopped: entry.stopped, port, wg_port },
                );
            }
            Err(e) => warnings.push(format!("{}: {}", unit(name), describe(&e))),
        }
    }
    registry.entries.retain(|entry, _| {
        let site = entry.strip_prefix(LISTENER_PREFIX).or_else(|| entry.strip_prefix(UNIT_PREFIX));
        site.is_none_or(|site| planned.contains_key(site))
    });
    planned
}

/// The unit of each share that is not stopped. A new device name changes its arguments, and a
/// changed spec restarts it.
pub fn units(paths: &Paths, tailnet: &Path, shares: &BTreeMap<String, Planned>) -> Vec<UnitSpec> {
    shares
        .iter()
        .filter(|(_, s)| !s.stopped)
        .map(|(site, s)| {
            let name = unit(site);
            UnitSpec {
                pid_file: Some(paths.run_dir().join(format!("{name}.pid"))),
                program: tailnet.to_path_buf(),
                args: [
                    "--site".into(),
                    site.into(),
                    "--device".into(),
                    s.device.clone().into(),
                    "--origin".into(),
                    s.port.to_string().into(),
                    "--udp-port".into(),
                    s.wg_port.to_string().into(),
                    "--dir".into(),
                    paths.tailnet_dir(site).into_os_string(),
                    "--control".into(),
                    paths.share_socket(site).into_os_string(),
                ]
                .into(),
                // Nothing is uploaded to Tailscale's log service.
                env: vec![("TS_NO_LOGS_NO_SUPPORT".into(), "1".into())],
                // yard-tailnet opens no local TCP port; its control socket is its health.
                health: Health::Unix(paths.share_socket(site)),
                ports: vec![(s.wg_port, Proto::Udp)],
                reload: Reload::Restart,
                stop: libc::SIGTERM,
                inherit: vec![],
                stop_timeout: None,
                start_timeout: Some(START_TIMEOUT),
                name,
            }
        })
        .collect()
}

/// How a share looks from outside. A share marked stopped is `stopped`; a running unit is what
/// its node last said (`starting` until it says, and before its unit exists); a unit that
/// failed or backs off is `failed`. The
/// URL is the device's real DNS name once it runs, and a sign-in link shows only while it
/// needs login and only when it is Tailscale's.
pub fn info(site: &str, planned: &Planned, unit_info: Option<&UnitInfo>, live: Option<&Live>) -> ShareInfo {
    let status = live.and_then(|l| l.status.as_ref());
    let (state, reason) = if planned.stopped {
        (ShareState::Stopped, None)
    } else {
        match unit_info.map(|u| &u.state) {
            Some(UnitState::Running | UnitState::Starting) => match status.map(|s| &s.state) {
                Some(NodeState::NeedsLogin) => (ShareState::NeedsLogin, None),
                Some(NodeState::NeedsApproval) => (ShareState::NeedsApproval, None),
                Some(NodeState::Running) => (ShareState::Running, None),
                Some(NodeState::Failed { reason }) => (ShareState::Failed, Some(reason.clone())),
                Some(NodeState::Starting) | None => (ShareState::Starting, None),
            },
            Some(UnitState::Backoff { .. } | UnitState::Failed { .. }) => (ShareState::Failed, None),
            // A share not marked stopped has a unit on its way: the supervisor has not
            // registered it yet, right after the reconcile that planned it.
            Some(UnitState::Stopped | UnitState::Other) | None => (ShareState::Starting, None),
        }
    };
    let dns_name = status.and_then(|s| s.dns_name.clone());
    let url = dns_name.as_ref().filter(|_| state == ShareState::Running).map(|d| format!("https://{d}/"));
    let login_url = status
        .and_then(|s| s.login_url.clone())
        .filter(|u| state == ShareState::NeedsLogin && valid_login_url(u));
    let last_error = reason
        .or_else(|| live.and_then(|l| l.error.clone()))
        .or_else(|| unit_info.and_then(|u| u.last_error.clone()));
    ShareInfo {
        site: site.to_string(),
        device: planned.device.clone(),
        url,
        dns_name,
        state,
        login_url,
        key_expiry: status.and_then(|s| s.key_expiry.clone()),
        unit: unit(site),
        port: planned.port,
        wg_port: planned.wg_port,
        last_error,
    }
}

/// Stops every `yard-tailnet` a killed yardd left running, from its `run/share-<site>.pid`,
/// before the first reconcile. Each is first asked for node state it reported that the killed
/// yardd never saved, which is saved, so the device keeps its sign-in. Returns each unit
/// stopped and its pid.
pub async fn stop_orphans(
    paths: &Paths,
    tailnet: Option<&Path>,
    store: &std::sync::Arc<dyn NodeStore>,
) -> Vec<(String, u32)> {
    let Some(program) = tailnet else { return vec![] };
    let Ok(entries) = std::fs::read_dir(paths.run_dir()) else { return vec![] };
    let mut stopped = vec![];
    for entry in entries.flatten() {
        let file = entry.path();
        let Some(name) = file.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".pid"))
        else {
            continue;
        };
        let Some(site) = name.strip_prefix(UNIT_PREFIX) else { continue };
        if yard_core::sites::is_site_name(site) {
            let (paths, store, site) = (paths.clone(), store.clone(), site.to_string());
            let saved =
                tokio::task::spawn_blocking(move || monitor::exchange(&paths, &*store, &site, false)).await;
            match saved {
                Ok(Err(e)) => tracing::debug!("{name}: asking the orphan for its state: {e}"),
                Ok(Ok(answer)) => {
                    if let Some(e) = answer.save_error {
                        tracing::warn!("{name}: the orphan's node state was not saved: {e}");
                    }
                }
                Err(_) => {}
            }
        }
        if let Some(pid) = crate::orphans::stop(&file, program, ORPHAN_GRACE, libc::SIGTERM).await {
            stopped.push((name.to_string(), pid));
        }
    }
    stopped
}
