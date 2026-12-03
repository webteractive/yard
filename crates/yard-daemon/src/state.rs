//! What the daemon last applied, and what went wrong since.

use crate::emailulator::Probe;
use crate::supervisor::UnitSpec;
use crate::tunnel::Planned;
use std::collections::BTreeMap;
use yard_core::Paths;
use yard_core::brew::Brew;
use yard_core::config::{ServicesConfig, SitesConfig, YardConfig};
use yard_core::generated::Hashes;
use yard_core::ports::Registry;
use yard_core::project::{IgnoredFiles, Projects};
use yard_core::services::Engines;
use yard_core::sites::Resolution;
use yard_proto::YardError;

/// The last configuration that reconciled cleanly.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub yard: YardConfig,
    pub sites_cfg: SitesConfig,
    /// The service instances `services.toml` lists.
    pub services: ServicesConfig,
    /// The `.yard` each linked site is served from, as last read.
    pub projects: Projects,
    /// The managed `.yard` files that exist but are not used, by site.
    pub ignored_managed: IgnoredFiles,
    pub registry: Registry,
    /// The engines this reconcile ran with: the built-ins, the carried recipes and the user's
    /// (recipes spec §7). Every reader of the snapshot sees the same set.
    pub engines: std::sync::Arc<Engines>,
    /// The runtimes this reconcile ran with: the carried recipes and the user's (runtimes spec
    /// §5.3). Every reader of the snapshot sees the same set.
    pub runtimes: std::sync::Arc<yard_core::runtimes::Runtimes>,
    pub tld: String,
    pub resolution: Resolution,
    /// The instances in `services` that are not stopped but have no unit, and why: their keg
    /// or binary is missing (`FORMULA_MISSING`, hint `brew install|reinstall <formula>`), or
    /// their port could not be had. `services.list` shows them as failed with that reason, and
    /// `services.start` and `restart` refuse with it.
    pub left_out: BTreeMap<String, YardError>,
    /// What emailulator said at this reconcile; `None` when Yard found no binary (M4d).
    pub emailulator: Option<Probe>,
    /// The tunnels this reconcile ran, by site (M5).
    pub tunnels: BTreeMap<String, Planned>,
    /// The shares this reconcile settled, stopped ones included, by site.
    pub shares: BTreeMap<String, crate::share::Planned>,
    /// What PHP's CA bundle was made from; `None` when there was none to make.
    pub php_ca: Option<crate::php_ca::Sources>,
}

#[derive(Clone)]
pub struct State {
    pub paths: Paths,
    pub brew: Brew,
    pub snapshot: Option<Snapshot>,
    /// Why the last reconcile failed (a TOML that does not parse, nginx rejecting the
    /// config, …), until one succeeds. The snapshot keeps serving meanwhile.
    pub last_error: Option<YardError>,
    /// The resolver file the helper last wrote, as `(tld, port)`.
    pub applied_resolver: Option<(String, u16)>,
    pub hashes: Hashes,
    /// A certificate was issued that the running nginx has not loaded yet, kept across
    /// a reconcile that failed before it could reload.
    pub nginx_reload_pending: bool,
    /// The last time emailulator was asked, whether or not that reconcile succeeded: its
    /// agent is kept when a later answer cannot be read.
    pub emailulator: Option<Probe>,
    /// The units the last reconcile to reach the supervisor asked for, and the unit each
    /// asleep instance would run: a wake starts from these while a TOML does not parse.
    pub applied: Vec<UnitSpec>,
    pub slept: BTreeMap<String, UnitSpec>,
    /// The user's recipes, with each one's last good version (recipes spec §7).
    pub recipes: crate::engines::RecipeLoader,
    /// The recipe files changed at the last reconcile: `engines_changed` follows `reconciled`.
    pub engines_changed: bool,
    /// The user's runtime recipes, with each one's last good version (runtimes spec §5.3).
    pub runtime_recipes: crate::runtimes::RuntimeLoader,
    /// The runtime recipe files changed at the last reconcile: `runtimes_changed` follows
    /// `reconciled`.
    pub runtimes_changed: bool,
    /// What the defaults check wrote since yardd started, oldest first (explicit-defaults
    /// spec §2.2), for doctor's `runtime-default-written` lines.
    pub defaults_written: Vec<crate::defaults::Written>,
    /// What was installed when the defaults were last filled in; the periodic scan reconciles
    /// when it differs. `None` before the first reconcile.
    pub installs_seen: Option<crate::defaults::Installed>,
}

impl State {
    pub fn new(paths: Paths, brew: Brew) -> Result<Self, YardError> {
        let hashes = Hashes::load(&paths.hashes())?;
        Ok(Self {
            paths,
            brew,
            snapshot: None,
            last_error: None,
            applied_resolver: None,
            hashes,
            nginx_reload_pending: false,
            emailulator: None,
            applied: vec![],
            slept: BTreeMap::new(),
            recipes: crate::engines::RecipeLoader::default(),
            engines_changed: false,
            runtime_recipes: crate::runtimes::RuntimeLoader::default(),
            runtimes_changed: false,
            defaults_written: vec![],
            installs_seen: None,
        })
    }
}
