//! Daemon method names and their parameter/result shapes (spec §6.2).

use crate::{DbAction, ImportKind, Profile, Topic};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const HELLO: &str = "hello";
pub const STATUS: &str = "status";
pub const DOCTOR: &str = "doctor";
pub const SITES_LIST: &str = "sites.list";
pub const SITES_LINK: &str = "sites.link";
pub const SITES_UNLINK: &str = "sites.unlink";
pub const SITES_PROXY: &str = "sites.proxy";
pub const SITES_UNPROXY: &str = "sites.unproxy";
pub const SITES_DOCROOT: &str = "sites.docroot";
pub const SITES_ISOLATE: &str = "sites.isolate";
pub const SITES_INIT: &str = "sites.init";
pub const SITES_SECURE: &str = "sites.secure";
pub const SITES_UNSECURE: &str = "sites.unsecure";
pub const SITES_INFO: &str = "sites.info";
pub const CA_INFO: &str = "ca.info";
pub const PORTS_LIST: &str = "ports.list";
pub const PORTS_CHECK: &str = "ports.check";
pub const PORTS_SET: &str = "ports.set";
pub const PORTS_PIN: &str = "ports.pin";
pub const PORTS_UNPIN: &str = "ports.unpin";
pub const PORTS_RANGE: &str = "ports.range";
pub const PORTS_PROFILE: &str = "ports.profile";
pub const UNITS_RESTART: &str = "units.restart";
pub const PHP_LIST: &str = "php.list";
pub const PHP_INSTALL: &str = "php.install";
pub const PHP_UNINSTALL: &str = "php.uninstall";
pub const PHP_DEFAULT: &str = "php.default";
pub const PHP_CONFIG_GET: &str = "php.config.get";
pub const PHP_CONFIG_SET: &str = "php.config.set";
pub const PHP_CONFIG_UNSET: &str = "php.config.unset";
pub const EXT_ADD: &str = "ext.add";
pub const EXT_LIST: &str = "ext.list";
pub const EXT_ENABLE: &str = "ext.enable";
pub const EXT_DISABLE: &str = "ext.disable";
pub const EXT_REMOVE: &str = "ext.remove";
pub const XDEBUG_SET: &str = "xdebug.set";
pub const SERVICES_LIST: &str = "services.list";
pub const SERVICES_ADD: &str = "services.add";
pub const SERVICES_REMOVE: &str = "services.remove";
pub const SERVICES_START: &str = "services.start";
pub const SERVICES_STOP: &str = "services.stop";
pub const SERVICES_RESTART: &str = "services.restart";
pub const SERVICES_LOGS: &str = "services.logs";
pub const SERVICES_PORT: &str = "services.port";
pub const SERVICES_SLEEP_SET: &str = "services.sleep.set";
pub const ENV_PRINT: &str = "env.print";
pub const SOURCES_LIST: &str = "sources.list";
pub const SOURCES_TRUST: &str = "sources.trust";
pub const SOURCES_UNTRUST: &str = "sources.untrust";
pub const NODE_LIST: &str = "node.list";
pub const NODE_INSTALL: &str = "node.install";
pub const NODE_UNINSTALL: &str = "node.uninstall";
pub const NODE_DEFAULT: &str = "node.default";
pub const NODE_USE: &str = "node.use";
pub const NODE_UNUSE: &str = "node.unuse";
pub const RUNTIMES_LIST: &str = "runtimes.list";
pub const RUNTIME_LIST: &str = "runtime.list";
pub const RUNTIME_INSTALL: &str = "runtime.install";
pub const RUNTIME_UNINSTALL: &str = "runtime.uninstall";
pub const RUNTIME_DEFAULT: &str = "runtime.default";
pub const RUNTIME_USE: &str = "runtime.use";
pub const RUNTIME_UNUSE: &str = "runtime.unuse";
pub const TUNNELS_LIST: &str = "tunnels.list";
pub const TUNNELS_DOMAINS: &str = "tunnels.domains";
pub const TUNNELS_DOMAIN_ADD: &str = "tunnels.domain_add";
pub const TUNNELS_DOMAIN_REMOVE: &str = "tunnels.domain_remove";
pub const TUNNELS_ADD: &str = "tunnels.add";
pub const TUNNELS_REMOVE: &str = "tunnels.remove";
pub const SHARES_LIST: &str = "shares.list";
pub const SHARES_ADD: &str = "shares.add";
pub const SHARES_REMOVE: &str = "shares.remove";
pub const DB_LIST: &str = "db.list";
pub const DB_CREATE: &str = "db.create";
pub const DB_CONNECT: &str = "db.connect";
pub const DB_COMMAND: &str = "db.command";
pub const ENGINES_LIST: &str = "engines.list";
pub const ENGINES_INSTALL: &str = "engines.install";
pub const JOBS_CANCEL: &str = "jobs.cancel";
pub const SUBSCRIBE: &str = "subscribe";

/// Every method's name, in the order this file declares them (`hello` and `subscribe` included).
pub const ALL: &[&str] = &[
    HELLO,
    STATUS,
    DOCTOR,
    SITES_LIST,
    SITES_LINK,
    SITES_UNLINK,
    SITES_PROXY,
    SITES_UNPROXY,
    SITES_DOCROOT,
    SITES_ISOLATE,
    SITES_INIT,
    SITES_SECURE,
    SITES_UNSECURE,
    SITES_INFO,
    CA_INFO,
    PORTS_LIST,
    PORTS_CHECK,
    PORTS_SET,
    PORTS_PIN,
    PORTS_UNPIN,
    PORTS_RANGE,
    PORTS_PROFILE,
    UNITS_RESTART,
    PHP_LIST,
    PHP_INSTALL,
    PHP_UNINSTALL,
    PHP_DEFAULT,
    PHP_CONFIG_GET,
    PHP_CONFIG_SET,
    PHP_CONFIG_UNSET,
    EXT_ADD,
    EXT_LIST,
    EXT_ENABLE,
    EXT_DISABLE,
    EXT_REMOVE,
    XDEBUG_SET,
    SERVICES_LIST,
    SERVICES_ADD,
    SERVICES_REMOVE,
    SERVICES_START,
    SERVICES_STOP,
    SERVICES_RESTART,
    SERVICES_LOGS,
    SERVICES_PORT,
    SERVICES_SLEEP_SET,
    ENV_PRINT,
    SOURCES_LIST,
    SOURCES_TRUST,
    SOURCES_UNTRUST,
    NODE_LIST,
    NODE_INSTALL,
    NODE_UNINSTALL,
    NODE_DEFAULT,
    NODE_USE,
    NODE_UNUSE,
    RUNTIMES_LIST,
    RUNTIME_LIST,
    RUNTIME_INSTALL,
    RUNTIME_UNINSTALL,
    RUNTIME_DEFAULT,
    RUNTIME_USE,
    RUNTIME_UNUSE,
    TUNNELS_LIST,
    TUNNELS_DOMAINS,
    TUNNELS_DOMAIN_ADD,
    TUNNELS_DOMAIN_REMOVE,
    TUNNELS_ADD,
    TUNNELS_REMOVE,
    SHARES_LIST,
    SHARES_ADD,
    SHARES_REMOVE,
    DB_LIST,
    DB_CREATE,
    DB_CONNECT,
    DB_COMMAND,
    ENGINES_LIST,
    ENGINES_INSTALL,
    JOBS_CANCEL,
    SUBSCRIBE,
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelloParams {
    pub protocol: String,
    pub client: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelloResult {
    pub protocol: String,
    pub daemon_version: String,
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkParams {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NameParams {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProxyParams {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocrootParams {
    pub site: String,
    /// `None` clears the override and returns to detection.
    #[serde(default)]
    pub path: Option<String>,
}

/// `doctor`. `client_env` is what the CLI's shell sets that brew reads (`XDG_CONFIG_HOME`
/// and every `HOMEBREW_FORBIDDEN_*`), so the daemon can say where its own environment
/// differs. Older clients send no params at all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorParams {
    #[serde(default)]
    pub client_env: BTreeMap<String, String>,
}

/// `sites.init`: write the site's `.yard`, the managed one in Yard's data root or with
/// `local` the one in `path` (unless one is there and `force` is unset; a `.yard` in `path`
/// always wins and is applied), move the site's settings into it and link it. `name`
/// defaults to the existing link, else the directory's name. A name another directory
/// serves, or whose managed `.yard` was written for another directory, is
/// `SITE_NAME_TAKEN` unless `replace` is set, which moves that site here and keeps how it
/// serves (and keeps the other managed file as `.yard-backup`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InitParams {
    pub path: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub replace: bool,
    /// Write `.yard` into the project instead of the managed one in Yard's data root.
    #[serde(default)]
    pub local: bool,
}

/// `sites.secure`, `sites.unsecure` and `node.unuse`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SiteParams {
    pub site: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IsolateParams {
    pub site: String,
    /// `None` unisolates: the site runs the default version again.
    #[serde(default)]
    pub php: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortSetParams {
    pub unit: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnitParams {
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RangeParams {
    pub range: String,
}

/// `php.list` (protocol 2.11); `null` is the defaults.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PhpListParams {
    /// Also list every supported version that is not installed, with `installed: false`.
    #[serde(default)]
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileParams {
    /// Read strictly: `Profile::Other` is for a client reading a newer yardd, not an input.
    #[serde(deserialize_with = "crate::strict::profile")]
    pub profile: Profile,
}

/// `php.install`, `php.uninstall` and `php.default`: a version such as `"7.1"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhpParams {
    pub php: String,
}

/// `php.config.get|set|unset` on `99-overrides.ini`. `php` defaults to the default
/// version; `value` is for `set` only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhpConfigParams {
    #[serde(default)]
    pub php: Option<String>,
    pub key: String,
    #[serde(default)]
    pub value: Option<String>,
}

/// `node.list`: `available` also asks nodejs.org (through fnm) for the newest release of
/// each line, or of `major` only. `null` params are the defaults.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NodeListParams {
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub major: Option<u32>,
}

/// `node.install`: a `spec` (`22`, `16.14.0`, `lts/iron`), or the absolute `path` of a
/// directory whose pin is installed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeInstallParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// `node.uninstall`: an installed version such as `"16.14.0"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeVersionParams {
    pub version: String,
}

/// `node.default`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeSpecParams {
    pub spec: String,
}

/// `node.use`; `node.unuse` takes [`SiteParams`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeUseParams {
    pub site: String,
    pub spec: String,
}

/// `runtime.list`: a runtime's key (`composer`, `php`, `node`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeKeyParams {
    pub key: String,
}

/// `runtime.install`: a `spec` (`2`, `2.2`, `2.2.32`), or the absolute `path` of a directory
/// whose pin is installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInstallParams {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// `runtime.uninstall`: an installed version such as `"2.2.32"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeVersionParams {
    pub key: String,
    pub version: String,
}

/// `runtime.default`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSpecParams {
    pub key: String,
    pub spec: String,
}

/// `runtime.use`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeUseParams {
    pub key: String,
    pub site: String,
    pub spec: String,
}

/// `runtime.unuse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSiteParams {
    pub key: String,
    pub site: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubscribeParams {
    pub topics: Vec<Topic>,
}

/// `tunnels.add`: a quick tunnel without `host`, a named one with it. `provider` defaults to
/// cloudflared; `tunnel` adopts an existing Cloudflare tunnel by name or id; `overwrite_dns`
/// replaces a DNS record already there (`route dns -f`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelAddParams {
    pub site: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub tunnel: Option<String>,
    #[serde(default)]
    pub overwrite_dns: bool,
}

/// `tunnels.remove`. `keep_tunnel` keeps a Cloudflare tunnel Yard created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelRemoveParams {
    pub site: String,
    #[serde(default)]
    pub keep_tunnel: bool,
}

/// `shares.add`: share `site` on the tailnet. `name` is the device name's prefix, used only
/// when the share's device is made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareAddParams {
    pub site: String,
    #[serde(default)]
    pub name: Option<String>,
}

/// `shares.remove`. `keep_device` keeps the device signed in and its name, marked stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareRemoveParams {
    pub site: String,
    #[serde(default)]
    pub keep_device: bool,
}

/// `tunnels.domain_add`: sign in to Cloudflare for `domain` (the zone to pick).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelDomainAddParams {
    #[serde(default)]
    pub provider: Option<String>,
    pub domain: String,
}

/// `tunnels.domain_remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelDomainParams {
    pub domain: String,
}

/// Which instance a `db.*` call means (db spec §5): `service` names it; else the project
/// at `site`, or the linked site containing `path`; else the machine's only one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DbTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// Limits the choice to one engine's instances (`yard mysql`, protocol 2.13); `service`
    /// must then be one of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
}

/// `engines.install` (a job): installs the program the engine's recipe pins and moves its
/// instance onto it (recipes spec §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineInstallParams {
    pub key: String,
}

/// `db.list`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DbListParams {
    #[serde(flatten)]
    pub target: DbTarget,
}

/// `db.create`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DbCreateParams {
    #[serde(flatten)]
    pub target: DbTarget,
    pub name: String,
}

/// `db.connect`: with `wake`, the one picked instance, once it is up.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DbConnectParams {
    #[serde(flatten)]
    pub target: DbTarget,
    #[serde(default)]
    pub wake: bool,
}

/// `db.command`: the command a client runs for `yard db shell|dump|import` (db spec §11).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DbCommandParams {
    #[serde(flatten)]
    pub target: DbTarget,
    pub action: DbAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What the user passed after `--`, verbatim.
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub compress: bool,
    #[serde(default)]
    pub into_existing: bool,
    #[serde(default)]
    pub keep_owners: bool,
    /// What the client read from the import file's first bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_kind: Option<ImportKind>,
    /// The directory of a directory-format import, which `pg_restore` takes as a path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn all_lists_every_method_const() {
        let consts: Vec<&str> = include_str!("methods.rs")
            .lines()
            .filter_map(|l| l.trim().strip_prefix("pub const ").filter(|r| r.contains(": &str = \"")))
            .map(|r| r.split('"').nth(1).unwrap())
            .collect();
        assert_eq!(ALL, consts.as_slice());
    }

    #[test]
    fn ports_profile_refuses_an_unknown_profile() {
        assert!(serde_json::from_value::<ProfileParams>(json!({"profile":"turbo"})).is_err());
        let p: ProfileParams = serde_json::from_value(json!({"profile":"default"})).unwrap();
        assert_eq!(p.profile, Profile::Privileged);
    }

    #[test]
    fn tunnel_method_names() {
        assert_eq!(
            [
                TUNNELS_LIST,
                TUNNELS_DOMAINS,
                TUNNELS_DOMAIN_ADD,
                TUNNELS_DOMAIN_REMOVE,
                TUNNELS_ADD,
                TUNNELS_REMOVE
            ],
            [
                "tunnels.list",
                "tunnels.domains",
                "tunnels.domain_add",
                "tunnels.domain_remove",
                "tunnels.add",
                "tunnels.remove"
            ]
        );
        let p: TunnelAddParams = serde_json::from_value(json!({"site": "blog"})).unwrap();
        assert_eq!((p.host, p.overwrite_dns), (None, false));
    }

    #[test]
    fn method_names_match_spec() {
        assert_eq!(SITES_LINK, "sites.link");
        assert_eq!(UNITS_RESTART, "units.restart");
        assert_eq!(PORTS_PROFILE, "ports.profile");
        assert_eq!((SITES_SECURE, SITES_UNSECURE, CA_INFO), ("sites.secure", "sites.unsecure", "ca.info"));
        assert_eq!(SITES_INIT, "sites.init");
        assert_eq!(
            [SERVICES_LIST, SERVICES_ADD, SERVICES_REMOVE, SERVICES_START],
            ["services.list", "services.add", "services.remove", "services.start"]
        );
        assert_eq!(
            [SERVICES_STOP, SERVICES_RESTART, SERVICES_LOGS, SERVICES_PORT],
            ["services.stop", "services.restart", "services.logs", "services.port"]
        );
        assert_eq!((ENV_PRINT, SITES_INFO), ("env.print", "sites.info"));
        assert_eq!(
            [SOURCES_LIST, SOURCES_TRUST, SOURCES_UNTRUST],
            ["sources.list", "sources.trust", "sources.untrust"]
        );
    }

    #[test]
    fn sleep_method_name() {
        assert_eq!(SERVICES_SLEEP_SET, "services.sleep.set");
        let p: ServiceSleepParams = serde_json::from_value(json!({"name":"redis","after":"15m"})).unwrap();
        assert_eq!((p.name.as_str(), p.after.as_str()), ("redis", "15m"));
    }

    #[test]
    fn node_method_names() {
        assert_eq!(
            [NODE_LIST, NODE_INSTALL, NODE_UNINSTALL, NODE_DEFAULT, NODE_USE, NODE_UNUSE],
            ["node.list", "node.install", "node.uninstall", "node.default", "node.use", "node.unuse"]
        );
    }

    #[test]
    fn runtime_method_names() {
        assert_eq!(
            [
                RUNTIMES_LIST,
                RUNTIME_LIST,
                RUNTIME_INSTALL,
                RUNTIME_UNINSTALL,
                RUNTIME_DEFAULT,
                RUNTIME_USE,
                RUNTIME_UNUSE
            ],
            [
                "runtimes.list",
                "runtime.list",
                "runtime.install",
                "runtime.uninstall",
                "runtime.default",
                "runtime.use",
                "runtime.unuse"
            ]
        );
    }

    #[test]
    fn runtime_install_params_accept_a_path() {
        let p: RuntimeInstallParams =
            serde_json::from_value(json!({"key":"composer","path":"/code/shop"})).unwrap();
        assert_eq!((p.key.as_str(), p.spec, p.path.as_deref()), ("composer", None, Some("/code/shop")));
    }

    #[test]
    fn node_list_params_accept_null() {
        let p: NodeListParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!((p.available, p.major), (false, None));
        let p: NodeListParams = serde_json::from_value(json!({"available":true,"major":16})).unwrap();
        assert_eq!((p.available, p.major), (true, Some(16)));
        assert_eq!(serde_json::from_value::<Option<NodeListParams>>(json!(null)).unwrap(), None);
        let p: NodeInstallParams = serde_json::from_value(json!({"path":"/code/maker"})).unwrap();
        assert_eq!((p.spec, p.path.as_deref()), (None, Some("/code/maker")));
    }

    #[test]
    fn doctor_params_without_client_env_parse() {
        let p: DoctorParams = serde_json::from_value(json!({})).unwrap();
        assert!(p.client_env.is_empty());
        let p: DoctorParams = serde_json::from_value(json!({"client_env":{"XDG_CONFIG_HOME":"/x"}})).unwrap();
        assert_eq!(p.client_env["XDG_CONFIG_HOME"], "/x");
    }

    #[test]
    fn service_params_default_their_options() {
        let p: ServiceAddParams = serde_json::from_value(json!({"engine":"redis"})).unwrap();
        assert_eq!((p.engine.as_str(), p.version, p.port), ("redis", None, None));
        let p: ServiceRemoveParams = serde_json::from_value(json!({"name":"redis"})).unwrap();
        assert!(!p.keep_data);
        let p: ServiceLogsParams = serde_json::from_value(json!({"name":"redis"})).unwrap();
        assert_eq!(p.lines, None);
        let p: EnvParams = serde_json::from_value(json!({"path":"/code/blog"})).unwrap();
        assert_eq!((p.path.as_deref(), p.site, p.service), (Some("/code/blog"), None, None));
        let p: EnvParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!((p.path, p.site, p.service), (None, None, None));
        let p: SiteDetailParams = serde_json::from_value(json!({"site":"blog"})).unwrap();
        assert_eq!((p.path, p.site.as_deref()), (None, Some("blog")));
        let p: SourceParams = serde_json::from_value(json!({"target":"minio"})).unwrap();
        assert!(!p.tap);
        let p: ServicePortParams = serde_json::from_value(json!({"name":"redis","port":6380})).unwrap();
        assert_eq!(p.port, 6380);
        let p: ServiceParams = serde_json::from_value(json!({"name":"redis"})).unwrap();
        assert_eq!(p.name, "redis");
    }

    #[test]
    fn init_params_default_force_false() {
        let p: InitParams = serde_json::from_value(json!({"path": "/code/blog"})).unwrap();
        assert_eq!((p.name, p.force, p.replace), (None, false, false));
    }

    #[test]
    fn docroot_params_allow_missing_path() {
        let p: DocrootParams = serde_json::from_value(json!({"site": "blog"})).unwrap();
        assert_eq!(p.path, None);
    }
}

/// `ext.add`: a name (brew formula or pecl package) or the path of a `.so`; the version
/// defaults to the global default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtAddParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php: Option<String>,
}

/// `ext.list`; the version defaults to the global default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php: Option<String>,
}

/// `ext.enable`, `ext.disable` and `ext.remove`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php: Option<String>,
}

/// `xdebug.set`: `ext.enable` or `ext.disable` of xdebug.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XdebugParams {
    pub on: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php: Option<String>,
}

/// `jobs.cancel`: the id a job method answered with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobParams {
    pub job_id: String,
}

/// `services.add`: `version` is a line such as `8.4` (the engine's default when unset) and
/// `port` pins the instance's port (the usual one, or the next free one, when unset). For
/// emailulator, `port` is its SMTP port and `path` the binary the CLI found on the user's PATH
/// (protocol 2.9).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceAddParams {
    pub engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// `services.start|stop|restart`: an instance name such as `mysql-8.4`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceParams {
    pub name: String,
}

/// `services.remove`: `keep_data` leaves the instance's data directory in place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceRemoveParams {
    pub name: String,
    #[serde(default)]
    pub keep_data: bool,
}

/// `services.port`: move an instance to another port.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServicePortParams {
    pub name: String,
    pub port: u16,
}

/// `services.sleep.set`: how long an instance may go unused before it sleeps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceSleepParams {
    pub name: String,
    /// A duration (`15m`), `off`, or `default` to follow `yard.toml`.
    pub after: String,
}

/// `services.logs`: the last `lines` lines (100 when unset, and never more than 10000).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceLogsParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
}

/// `env.print`: `service` names one instance; else `site`, else the site whose path
/// contains `path`; else every instance.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnvParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
}

/// `sites.info`: a site by name, or by a `path` inside it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SiteDetailParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
}

/// `sources.trust|untrust`: a formula (`minio`) or, with `tap`, a whole tap (`minio/stable`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceParams {
    pub target: String,
    #[serde(default)]
    pub tap: bool,
}

#[cfg(test)]
mod db_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn protocol_is_2_18() {
        assert_eq!(crate::PROTOCOL_VERSION, "2.18");
    }

    #[test]
    fn share_methods_are_listed() {
        assert_eq!([SHARES_LIST, SHARES_ADD, SHARES_REMOVE], ["shares.list", "shares.add", "shares.remove"]);
        for name in ["shares.list", "shares.add", "shares.remove"] {
            assert_eq!(ALL.iter().filter(|m| **m == name).count(), 1, "{name}");
        }
        let p: ShareRemoveParams = serde_json::from_value(json!({"site": "blog"})).unwrap();
        assert!(!p.keep_device);
        let p: ShareAddParams = serde_json::from_value(json!({"site": "blog"})).unwrap();
        assert_eq!(p.name, None);
    }

    #[test]
    fn engines_methods_are_listed() {
        for name in ["engines.list", "engines.install"] {
            assert_eq!(ALL.iter().filter(|m| **m == name).count(), 1, "{name}");
        }
        let p: EngineInstallParams = serde_json::from_value(json!({"key": "typesense"})).unwrap();
        assert_eq!(p.key, "typesense");
    }

    #[test]
    fn db_target_carries_engine() {
        let p: DbListParams = serde_json::from_value(json!({"engine": "mysql"})).unwrap();
        assert_eq!(p.target.engine.as_deref(), Some("mysql"));
        let none: DbListParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(none.target.engine, None);
        assert_eq!(serde_json::to_value(&none).unwrap(), json!({}));
    }

    #[test]
    fn db_methods_are_listed() {
        for name in ["db.list", "db.create", "db.connect", "db.command"] {
            assert_eq!(ALL.iter().filter(|m| **m == name).count(), 1, "{name}");
        }
        assert_eq!(
            [DB_LIST, DB_CREATE, DB_CONNECT, DB_COMMAND],
            ["db.list", "db.create", "db.connect", "db.command"]
        );
    }

    #[test]
    fn db_command_params_round_trip() {
        let v = json!({"action":"import","name":"shop","args":["--force"],"into_existing":true,"import_kind":"plain","service":"mysql-8.4"});
        let p: DbCommandParams = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(p.target.service.as_deref(), Some("mysql-8.4"));
        assert_eq!(p.action, DbAction::Import);
        assert_eq!(p.import_kind, Some(ImportKind::Plain));
        assert!(!p.compress && !p.keep_owners && p.into_existing);
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            json!({"service":"mysql-8.4","action":"import","name":"shop","args":["--force"],"compress":false,"into_existing":true,"keep_owners":false,"import_kind":"plain"})
        );
    }

    #[test]
    fn connect_params_default_wake_false() {
        let p: DbConnectParams = serde_json::from_value(json!({})).unwrap();
        assert!(!p.wake);
        assert_eq!(p.target, DbTarget::default());
    }
}
