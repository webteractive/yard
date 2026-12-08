//! Doctor against a temp data root, a fake brew and an in-process helper.

mod support;

use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use support::daemon::prepared;
use support::{Fixture, fast, free_port, held_listener, ports_toml, spawn_helper, wait_until};
use tempfile::TempDir;
use yard_core::brew::Brew;
use yard_core::generated::{Hashes, sha256_hex};
use yard_core::render::resolver::resolver_file;
use yard_daemon::doctor::{self, DoctorInput};
use yard_daemon::events::EventBus;
use yard_daemon::helper_client::HelperClient;
use yard_daemon::privileged::PrivilegedSockets;
use yard_daemon::reconcile::Reconciler;
use yard_daemon::supervisor::Supervisor;
use yard_daemon::tls;
use yard_proto::{Check, CheckStatus, DoctorReport, UnitInfo, UnitState};

const IDS: [&str; 13] = [
    "brew",
    "formula.nginx",
    "formula.dnsmasq",
    "formula.php",
    "config",
    "daemon",
    "helper",
    "resolver",
    "ports",
    "generated",
    "sites",
    "ca",
    "units",
];

struct Env {
    fx: Fixture,
    resolver: TempDir,
    helper: HelperClient,
    dns: u16,
}

async fn env() -> Env {
    let fx = Fixture::new();
    let resolver = tempfile::tempdir().unwrap();
    let helper = spawn_helper(&fx, resolver.path(), &[]).await;
    let dns = free_port();
    std::fs::write(fx.paths.ports_toml(), ports_toml(free_port(), free_port(), dns)).unwrap();
    Env { fx, resolver, helper, dns }
}

impl Env {
    fn brew(&self) -> Brew {
        Brew::new(self.fx.brew.path())
    }

    /// The CLI's view when yardd is down: no state, no units.
    async fn offline(&self, helper: &HelperClient) -> DoctorReport {
        let brew = self.brew();
        doctor::run(DoctorInput {
            paths: &self.fx.paths,
            brew: &brew,
            helper,
            state: None,
            units: vec![],
            daemon_running: false,
            resolver_dir: self.resolver.path(),
            security: &self.fx.security,
            client_env: Default::default(),
            sleeping: Default::default(),
            home: &self.fx.paths.root().join("home"),
            tunnels: vec![],
            resolve_host: |_| None,
            shares: vec![],
            tailnet: None,
        })
        .await
    }

    /// `blog`, linked to a temp directory and secured, as `yard secure` leaves it.
    fn secured_site(&self) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let toml = format!("[sites.blog]\npath = {:?}\nsecure = true\n", dir.path().display().to_string());
        std::fs::write(self.fx.paths.sites_toml(), toml).unwrap();
        dir
    }

    fn write_resolver(&self, text: &str) {
        std::fs::write(self.resolver.path().join("yard"), text).unwrap();
    }
}

fn ids(report: &DoctorReport) -> Vec<&str> {
    report.checks.iter().map(|c| c.id.as_str()).collect()
}

fn only<'a>(report: &'a DoctorReport, id: &str) -> &'a Check {
    let found: Vec<&Check> = report.checks.iter().filter(|c| c.id == id).collect();
    assert_eq!(found.len(), 1, "one {id} check in {report:#?}");
    found[0]
}

/// The one `ports` check about `unit`. A port picked with `free_port` can be taken by another
/// process before doctor probes it (an outgoing connection's ephemeral port), which adds a
/// `ports` check of its own; a test about one unit's port looks only at that unit's.
fn ports_check<'a>(report: &'a DoctorReport, unit: &str) -> &'a Check {
    let found: Vec<&Check> = report
        .checks
        .iter()
        .filter(|c| c.id == "ports" && c.message.contains(&format!("({unit},")))
        .collect();
    assert_eq!(found.len(), 1, "one ports check for {unit} in {report:#?}");
    found[0]
}

fn check(id: &str, status: CheckStatus) -> Check {
    Check { id: id.into(), status, message: String::new(), hint: None }
}

#[tokio::test]
async fn all_ok_on_healthy_fixture() {
    let e = env().await;
    std::fs::write(e.fx.paths.yard_toml(), "default_php = \"8.4\"\n").unwrap();
    let bus = EventBus::new();
    let sup = Arc::new(Supervisor::new(
        fast(),
        e.fx.paths.logs_dir(),
        bus.clone(),
        Arc::new(PrivilegedSockets::new(e.helper.clone())),
    ));
    let rec = Reconciler::new(
        e.fx.paths.clone(),
        e.brew(),
        sup.clone(),
        e.helper.clone(),
        bus,
        e.resolver.path().to_path_buf(),
    )
    .unwrap();
    rec.reconcile().await.unwrap();
    let up = || {
        let units = sup.list();
        !units.is_empty() && units.iter().all(|u| u.state == UnitState::Running)
    };
    assert!(wait_until(up, Duration::from_secs(10)).await, "units run: {:?}", sup.list());

    let state = rec.state().await;
    let brew = e.brew();
    let report = doctor::run(DoctorInput {
        paths: &e.fx.paths,
        brew: &brew,
        helper: &e.helper,
        state: Some(&state),
        units: sup.list(),
        daemon_running: true,
        resolver_dir: e.resolver.path(),
        security: &e.fx.security,
        client_env: Default::default(),
        sleeping: Default::default(),
        home: &e.fx.paths.root().join("home"),
        tunnels: vec![],
        resolve_host: |_| None,
        shares: vec![],
        tailnet: None,
    })
    .await;
    sup.shutdown().await;

    assert_eq!(ids(&report), IDS);
    for c in &report.checks {
        assert_eq!(c.status, CheckStatus::Ok, "{c:?}");
    }
    assert_eq!(doctor::exit_code(&report), 0);
}

#[tokio::test]
async fn missing_formula_hint_names_brew_install() {
    let e = env().await;
    std::fs::remove_file(e.brew().dnsmasq_bin()).unwrap();

    let report = e.offline(&e.helper).await;

    let c = only(&report, "formula.dnsmasq");
    assert_eq!(c.status, CheckStatus::Fail);
    assert_eq!(c.hint.as_deref(), Some("brew install dnsmasq"));
    assert_eq!(only(&report, "formula.nginx").status, CheckStatus::Ok);
}

#[tokio::test]
async fn an_ini_brew_uninstall_left_behind_warns() {
    let e = env().await;
    let v = "8.4".parse().unwrap();
    let conf_d = e.brew().php_conf_d(&v);
    std::fs::create_dir_all(&conf_d).unwrap();
    std::fs::write(conf_d.join("20-xdebug.ini"), "zend_extension=\"/gone/xdebug.so\"\n").unwrap();

    let report = e.offline(&e.helper).await;

    let c = only(&report, "brew-ini:8.4/20-xdebug.ini");
    assert_eq!(c.status, CheckStatus::Warn);
    assert_eq!(c.hint.as_deref(), Some(format!("rm {}", conf_d.join("20-xdebug.ini").display()).as_str()));
}

#[tokio::test]
async fn foreign_resolver_fails() {
    let e = env().await;
    e.write_resolver("nameserver 10.0.0.1\n");

    let report = e.offline(&e.helper).await;

    let c = only(&report, "resolver");
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(c.message.contains("another tool"), "{c:?}");
    assert!(c.hint.as_deref().unwrap().contains("yard.toml"), "{c:?}");
}

#[tokio::test]
async fn resolver_on_wrong_port_warns() {
    let e = env().await;
    e.write_resolver(&resolver_file(e.dns + 1));

    let report = e.offline(&e.helper).await;

    let c = only(&report, "resolver");
    assert_eq!(c.status, CheckStatus::Warn);
    assert!(c.message.contains(&e.dns.to_string()), "{c:?}");
    assert!(c.hint.is_some());
}

/// On a scratch root the resolver points at the helper's root, which is no fault to restart away.
#[tokio::test]
async fn a_resolver_for_the_helpers_other_root_names_it() {
    let e = env().await;
    e.write_resolver(&resolver_file(e.dns + 1));
    let elsewhere = tempfile::tempdir().unwrap();
    let plist = e.fx.paths.root().join("helper.plist");
    let xml = yard_core::render::launchd::helper_plist(
        std::path::Path::new("/x/helper"),
        501,
        "me",
        elsewhere.path(),
        std::path::Path::new("/opt/homebrew"),
    );
    std::fs::write(&plist, xml).unwrap();
    let helper = e.helper.clone().serving(e.fx.paths.root(), &plist);

    let report = e.offline(&helper).await;

    let c = only(&report, "resolver");
    assert_eq!(c.status, CheckStatus::Warn);
    assert!(c.message.contains(&elsewhere.path().display().to_string()), "{c:?}");
    assert!(c.hint.as_deref().unwrap().contains("helper install"), "{c:?}");
}

#[tokio::test]
async fn port_held_by_listener_fails_with_holder() {
    let e = env().await;
    let listener = held_listener();
    let held = listener.local_addr().unwrap().port();
    std::fs::write(e.fx.paths.ports_toml(), ports_toml(held, free_port(), e.dns)).unwrap();

    let report = e.offline(&e.helper).await;

    let c = ports_check(&report, "nginx-http");
    assert_eq!(c.status, CheckStatus::Fail);
    for part in ["nginx-http", &held.to_string(), &format!("pid {}", std::process::id())] {
        assert!(c.message.contains(part), "{part} in {c:?}");
    }
    assert!(c.hint.as_deref().unwrap().contains("yard ports set nginx-http"), "{c:?}");
    drop(listener);
}

#[tokio::test]
async fn hand_edited_file_warns_with_override_path() {
    let e = env().await;
    let conf = e.fx.paths.nginx_site("blog");
    std::fs::write(&conf, "server { listen 1; }\n").unwrap();
    let mut hashes = Hashes::default();
    hashes.0.insert(conf.clone(), sha256_hex("what Yard wrote\n"));
    hashes.save(&e.fx.paths.hashes()).unwrap();

    let report = e.offline(&e.helper).await;

    let c = only(&report, "generated");
    assert_eq!(c.status, CheckStatus::Warn);
    assert!(c.message.contains(&conf.display().to_string()), "{c:?}");
    assert!(c.message.contains(&e.fx.paths.nginx_override("blog").display().to_string()), "{c:?}");
    assert!(c.hint.is_some());
}

#[tokio::test]
async fn failed_unit_reports_last_lines() {
    let e = env().await;
    let lines: Vec<String> = (1..=8).map(|n| format!("line {n}")).collect();
    let failed = UnitInfo {
        name: "dnsmasq".into(),
        state: UnitState::Failed { last_lines: lines },
        pid: None,
        restarts: 5,
        last_error: Some("exited with status 1".into()),
    };
    let brew = e.brew();

    let report = doctor::run(DoctorInput {
        paths: &e.fx.paths,
        brew: &brew,
        helper: &e.helper,
        state: None,
        units: vec![failed],
        daemon_running: true,
        resolver_dir: e.resolver.path(),
        security: &e.fx.security,
        client_env: Default::default(),
        sleeping: Default::default(),
        home: &e.fx.paths.root().join("home"),
        tunnels: vec![],
        resolve_host: |_| None,
        shares: vec![],
        tailnet: None,
    })
    .await;

    let c = only(&report, "units");
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(c.message.contains("dnsmasq") && c.message.contains("line 8"), "{c:?}");
    assert!(c.message.contains("line 4") && !c.message.contains("line 3"), "the last 5 lines: {c:?}");
    assert_eq!(c.hint.as_deref(), Some("yard restart dnsmasq"));
}

#[tokio::test]
async fn offline_mode_reports_daemon_not_running_and_still_runs_local_checks() {
    let e = env().await;
    std::fs::write(e.fx.paths.yard_toml(), "tld = [\n").unwrap();
    let gone = tempfile::tempdir().unwrap();
    let no_helper = HelperClient::new(gone.path().join("helper.sock"));

    let report = e.offline(&no_helper).await;

    assert_eq!(ids(&report), IDS);
    let daemon = only(&report, "daemon");
    assert_eq!((daemon.status, daemon.hint.as_deref()), (CheckStatus::Fail, Some("yard start")));
    let helper = only(&report, "helper");
    assert_eq!(
        (helper.status, helper.hint.as_deref()),
        (CheckStatus::Fail, Some("sudo yard helper install"))
    );
    let config = only(&report, "config");
    assert_eq!(config.status, CheckStatus::Fail);
    assert!(config.message.contains("yard.toml line "), "{config:?}");
    for local in ["brew", "formula.nginx", "formula.dnsmasq", "formula.php"] {
        assert_eq!(only(&report, local).status, CheckStatus::Ok, "{local}");
    }
    assert_eq!(doctor::exit_code(&report), 1);
}

#[test]
fn exit_code_ignores_warnings() {
    let warned =
        DoctorReport { checks: vec![check("brew", CheckStatus::Ok), check("sites", CheckStatus::Warn)] };
    assert_eq!(doctor::exit_code(&warned), 0);
    let failed =
        DoctorReport { checks: vec![check("sites", CheckStatus::Warn), check("daemon", CheckStatus::Fail)] };
    assert_eq!(doctor::exit_code(&failed), 1);
}

#[tokio::test]
async fn failed_reconcile_fails_config_and_units() {
    let e = env().await;
    let mut state = yard_daemon::state::State::new(e.fx.paths.clone(), e.brew()).unwrap();
    state.last_error = Some(
        yard_proto::YardError::new(
            yard_proto::ErrorCode::NginxConfigInvalid,
            "nginx rejected the new config",
        )
        .with_hint("fix the file named above"),
    );
    let brew = e.brew();

    let report = doctor::run(DoctorInput {
        paths: &e.fx.paths,
        brew: &brew,
        helper: &e.helper,
        state: Some(&state),
        units: vec![],
        daemon_running: true,
        resolver_dir: e.resolver.path(),
        security: &e.fx.security,
        client_env: Default::default(),
        sleeping: Default::default(),
        home: &e.fx.paths.root().join("home"),
        tunnels: vec![],
        resolve_host: |_| None,
        shares: vec![],
        tailnet: None,
    })
    .await;

    let config = only(&report, "config");
    assert_eq!(config.status, CheckStatus::Fail);
    assert!(config.message.contains("nginx rejected"), "{config:?}");
    let units = only(&report, "units");
    assert_eq!(units.status, CheckStatus::Fail, "yardd runs but serves nothing: {units:?}");
    assert!(units.hint.is_some());
}

impl Env {
    /// A linked site `blog` whose composer.json requires `php`.
    fn blog(&self, php: &str) -> TempDir {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join("public")).unwrap();
        let composer = serde_json::json!({"require": {"php": php}});
        std::fs::write(project.path().join("composer.json"), composer.to_string()).unwrap();
        let sites = format!("[sites.blog]\npath = {:?}\n", project.path().display().to_string());
        std::fs::write(self.fx.paths.sites_toml(), sites).unwrap();
        project
    }
}

#[tokio::test]
async fn composer_php_mismatch_warns_with_the_isolate_command() {
    let e = env().await;
    let _project = e.blog("^7.1");

    let report = e.offline(&e.helper).await;
    let c = only(&report, "php-constraint:blog");
    assert_eq!(c.status, CheckStatus::Warn);
    assert_eq!(c.message, "blog wants php ^7.1 (composer.json) but runs 8.4");
    assert_eq!(c.hint.as_deref(), Some("yard php install 7.1"), "none installed: the lowest that fits");

    e.fx.add_php("7.1");
    e.fx.add_php("7.4");
    let report = e.offline(&e.helper).await;
    assert_eq!(only(&report, "php-constraint:blog").hint.as_deref(), Some("yard isolate 7.4 --site blog"));
}

#[tokio::test]
async fn unparsable_constraint_gives_no_check() {
    let e = env().await;
    for php in ["dev-main", "^8.0"] {
        let _project = e.blog(php);
        let report = e.offline(&e.helper).await;
        assert!(!report.checks.iter().any(|c| c.id.starts_with("php-constraint")), "{php}: {report:#?}");
    }
}

#[tokio::test]
async fn a_composer_json_that_is_not_a_regular_file_is_skipped() {
    let e = env().await;
    let project = e.blog("^7.1");
    let composer = project.path().join("composer.json");
    std::fs::remove_file(&composer).unwrap();
    assert!(std::process::Command::new("/usr/bin/mkfifo").arg(&composer).status().unwrap().success());
    let report = tokio::time::timeout(Duration::from_secs(5), e.offline(&e.helper))
        .await
        .expect("doctor does not block on a fifo");
    assert!(!report.checks.iter().any(|c| c.id.starts_with("php-constraint")), "{report:#?}");
}

#[tokio::test]
async fn ca_check_ok_without_https() {
    let e = env().await;
    let report = e.offline(&e.helper).await;
    let c = only(&report, "ca");
    assert_eq!(c.status, CheckStatus::Ok, "{c:?}");
    assert_eq!(c.message, "no site uses HTTPS");
    assert!(!e.fx.security_dir().join("security.log").exists(), "security is not asked without a CA");
}

#[tokio::test]
async fn ca_check_warns_when_untrusted() {
    let e = env().await;
    let _project = e.secured_site();
    for made in [false, true] {
        if made {
            tls::ensure_ca(&e.fx.paths, "me", time::OffsetDateTime::now_utc()).unwrap();
        }
        let report = e.offline(&e.helper).await;
        let c = only(&report, "ca");
        assert_eq!(c.status, CheckStatus::Warn, "CA made: {made}, {c:?}");
        assert_eq!(c.message, "browsers will warn on https sites: the Yard CA is not trusted");
        assert_eq!(c.hint.as_deref(), Some("yard trust"));
    }
}

#[tokio::test]
async fn ca_check_names_node_extra_ca_certs_when_trusted() {
    let e = env().await;
    let _project = e.secured_site();
    tls::ensure_ca(&e.fx.paths, "me", time::OffsetDateTime::now_utc()).unwrap();
    std::fs::write(e.fx.security_dir().join("fake-trusted"), "").unwrap();

    let report = e.offline(&e.helper).await;
    let c = only(&report, "ca");
    assert_eq!(c.status, CheckStatus::Ok, "{c:?}");
    let ca = e.fx.paths.ca_cert();
    let expected = format!(
        "the Yard CA is trusted in your login keychain; for Node: NODE_EXTRA_CA_CERTS={}",
        ca.display()
    );
    assert!(c.message.starts_with(&expected), "{c:?}");
}

/// Yard's php.ini for the default PHP, naming `bundle` as reconcile would, and the bundle with
/// `extra` after the public roots.
fn php_with_bundle(paths: &yard_core::Paths, extra: &str) -> std::path::PathBuf {
    let v: yard_core::PhpBuild = yard_core::PhpVersion::FIRST_DEFAULT.into();
    let bundle = paths.php_ca_bundle(&v);
    std::fs::create_dir_all(paths.php_conf_d(&v)).unwrap();
    let file = bundle.display();
    std::fs::write(paths.php_ini(&v), format!("openssl.cafile = \"{file}\"\ncurl.cainfo = \"{file}\"\n"))
        .unwrap();
    std::fs::write(&bundle, format!("{}{extra}", support::PUBLIC_ROOTS)).unwrap();
    bundle
}

#[tokio::test]
async fn php_ca_check_passes_when_php_verifies_against_the_ca() {
    let e = env().await;
    tls::ensure_ca(&e.fx.paths, "me", time::OffsetDateTime::now_utc()).unwrap();
    let ca = std::fs::read_to_string(e.fx.paths.ca_cert()).unwrap();
    let bundle = php_with_bundle(&e.fx.paths, &ca);

    let report = e.offline(&e.helper).await;
    let c = only(&report, "php-ca");
    assert_eq!(c.status, CheckStatus::Ok, "{c:?}");
    assert!(c.message.contains(&bundle.display().to_string()), "{c:?}");
}

#[tokio::test]
async fn php_ca_check_names_the_ini_whose_bundle_lacks_the_ca() {
    let e = env().await;
    tls::ensure_ca(&e.fx.paths, "me", time::OffsetDateTime::now_utc()).unwrap();
    let ca = std::fs::read_to_string(e.fx.paths.ca_cert()).unwrap();
    php_with_bundle(&e.fx.paths, &ca);
    let v: yard_core::PhpBuild = yard_core::PhpVersion::FIRST_DEFAULT.into();
    let stale = e.fx.root.path().join("old-bundle.pem");
    std::fs::write(&stale, support::PUBLIC_ROOTS).unwrap();
    let ini = e.fx.paths.php_conf_d(&v).join("10-brew-zz-ca.ini");
    std::fs::write(&ini, format!("openssl.cafile = {}\n", stale.display())).unwrap();

    let report = e.offline(&e.helper).await;
    let c = only(&report, &format!("php-ca:{v}"));
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains("openssl.cafile") && c.message.contains("10-brew-zz-ca.ini"), "{c:?}");
    assert!(!c.message.contains("curl.cainfo"), "curl.cainfo is still Yard's: {c:?}");
}

#[tokio::test]
async fn php_ca_check_warns_when_nothing_names_a_bundle() {
    let e = env().await;
    tls::ensure_ca(&e.fx.paths, "me", time::OffsetDateTime::now_utc()).unwrap();
    let v: yard_core::PhpBuild = yard_core::PhpVersion::FIRST_DEFAULT.into();
    std::fs::create_dir_all(e.fx.paths.php_conf_d(&v)).unwrap();
    std::fs::write(e.fx.paths.php_ini(&v), "memory_limit = 512M\n").unwrap();

    let report = e.offline(&e.helper).await;
    let c = only(&report, &format!("php-ca:{v}"));
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.hint.as_deref(), Some("yard stop && yard start"), "{c:?}");
}

#[tokio::test]
async fn php_ca_check_is_absent_without_a_ca() {
    let e = env().await;
    php_with_bundle(&e.fx.paths, "");
    let report = e.offline(&e.helper).await;
    assert!(!report.checks.iter().any(|c| c.id.starts_with("php-ca")), "{:?}", report.checks);
}

#[tokio::test]
async fn ca_check_warns_when_security_does_not_answer() {
    let e = env().await;
    let _project = e.secured_site();
    tls::ensure_ca(&e.fx.paths, "me", time::OffsetDateTime::now_utc()).unwrap();
    std::fs::write(e.fx.security_dir().join("fake-hang"), "").unwrap();

    let started = std::time::Instant::now();
    let report = e.offline(&e.helper).await;
    assert!(started.elapsed() < Duration::from_secs(20), "doctor waited {:?}", started.elapsed());
    let c = only(&report, "ca");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains("security did not answer"), "{c:?}");
}

#[tokio::test]
async fn security_does_not_inherit_a_listener() {
    let e = env().await;
    tls::ensure_ca(&e.fx.paths, "me", time::OffsetDateTime::now_utc()).unwrap();
    std::fs::write(e.fx.security_dir().join("fake-hang"), "").unwrap();
    let (listener, port) = support::inheritable_listener();

    let (security, ca) = (e.fx.security.clone(), e.fx.paths.ca_cert());
    let check = tokio::spawn(async move { tls::trusted(&security, &ca).await });
    let log = e.fx.security_dir().join("security.log");
    let started = || std::fs::read_to_string(&log).is_ok_and(|l| l.contains("verify-cert"));
    assert!(wait_until(started, Duration::from_secs(5)).await, "security ran");
    drop(listener);
    // Another test's child spawned meanwhile can inherit the listener too, so only this
    // fixture's `security` holding it is a failure.
    let ours = std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
        && holders(port).iter().any(|args| args.starts_with(&e.fx.security.display().to_string()));
    check.abort();
    assert!(!ours, "security kept the listener on {port}");
}

/// The command line of each process listening on `port`.
fn holders(port: u16) -> Vec<String> {
    let out = std::process::Command::new("/usr/sbin/lsof")
        .args(["-t", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|pid| {
            let ps =
                std::process::Command::new("ps").args(["-o", "args=", "-p", pid.trim()]).output().ok()?;
            Some(String::from_utf8_lossy(&ps.stdout).trim().to_string())
        })
        .collect()
}

impl Env {
    /// A linked site `name` whose project holds `.yard` with `text`.
    fn yard_site(&self, name: &str, text: &str, dir: &tempfile::TempDir) -> std::path::PathBuf {
        let project = dir.path().join(name);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(".yard"), text).unwrap();
        let mut sites = std::fs::read_to_string(self.fx.paths.sites_toml()).unwrap_or_default();
        sites.push_str(&format!("[sites.{name}]\npath = {:?}\n", project.display().to_string()));
        std::fs::write(self.fx.paths.sites_toml(), sites).unwrap();
        project
    }
}

#[tokio::test]
async fn doctor_reports_project_files() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        e.fx.paths.yard_toml(),
        "[php.\"8.4\".extensions]\nxdebug = { source = \"pecl\", enabled = false }\n",
    )
    .unwrap();
    e.yard_site("met", "php = \"8.4\"\n", &dir);
    let needy = e.yard_site("needy", "php = \"7.3\"\n", &dir);
    let bad = e.yard_site("bad", "nodejs = \"20\"\n", &dir);
    let both = e.yard_site("both", "", &dir);
    std::fs::write(both.join(".yard-php"), "7.1\n").unwrap();
    e.yard_site("off", "extensions = [\"xdebug\"]\n", &dir);

    let report = e.offline(&e.helper).await;
    assert_eq!(only(&report, "project-file:met").status, CheckStatus::Ok);
    let c = only(&report, "project-file:needy");
    assert_eq!(c.status, CheckStatus::Fail, "{c:?}");
    assert_eq!(c.message, "needy needs PHP 7.3");
    assert_eq!(c.hint.as_deref(), Some(format!("cd {} && yard init", needy.display()).as_str()));
    let c = only(&report, "project-file:bad");
    assert_eq!(c.status, CheckStatus::Fail, "{c:?}");
    assert!(c.message.contains("node"), "{c:?}");
    assert_eq!(c.hint.as_deref(), Some(format!("edit {}", bad.join(".yard").display()).as_str()));
    let c = only(&report, "yard-php-ignored:both");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.hint.as_deref(), Some(format!("delete {}", both.join(".yard-php").display()).as_str()));
    let c = only(&report, "project-file:off");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.hint.as_deref(), Some("yard ext enable xdebug --php 8.4"));
    assert!(!report.checks.iter().any(|c| c.id == "yard-php-ignored:met"));
}

impl Env {
    /// Yard's managed `.yard` for `name`, with `text`; returns its path.
    fn managed(&self, name: &str, text: &str) -> std::path::PathBuf {
        let file = self.fx.paths.managed_project_file(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        file
    }

    /// A linked site `name` whose project has no `.yard`.
    fn plain_site(&self, name: &str, dir: &tempfile::TempDir) -> std::path::PathBuf {
        let project = self.yard_site(name, "", dir);
        std::fs::remove_file(project.join(".yard")).unwrap();
        project
    }
}

#[tokio::test]
async fn a_managed_file_hidden_by_a_committed_one_warns() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    let project = e.yard_site("control", "php = \"8.4\"\n", &dir);
    let file =
        e.managed("control", &format!("php = \"7.4\"\nproject = {:?}\n", project.display().to_string()));

    let report = e.offline(&e.helper).await;
    let c = only(&report, "managed-file-ignored:control");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.message, format!("control has a committed .yard, so {} is ignored", file.display()));
    assert_eq!(c.hint.as_deref(), Some(format!("rm {}", file.display()).as_str()));
    assert_eq!(only(&report, "project-file:control").status, CheckStatus::Ok);
}

#[tokio::test]
async fn a_managed_file_for_another_directory_warns() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    let app = e.plain_site("app", &dir);
    let file = e.managed("app", "php = \"7.4\"\nproject = \"/elsewhere/app\"\n");
    let shop = e.plain_site("shop", &dir);
    let unnamed = e.managed("shop", "php = \"7.4\"\n");

    let report = e.offline(&e.helper).await;
    let c = only(&report, "managed-file-mismatch:app");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.message, format!("{} is for /elsewhere/app, not {}", file.display(), app.display()));
    assert_eq!(c.hint.as_deref(), Some(format!("cd {} && yard init --replace", app.display()).as_str()));
    let c = only(&report, "managed-file-mismatch:shop");
    assert_eq!(c.message, format!("{} is for no project, not {}", unnamed.display(), shop.display()));
    not_present(&report, "managed-file-orphan");
}

#[tokio::test]
async fn a_managed_file_with_no_linked_site_is_reported_without_a_warning() {
    let e = env().await;
    let gone = e.managed("gone", "php = \"7.4\"\nproject = \"/code/gone\"\n");
    std::fs::write(e.fx.paths.sites_toml(), "[sites.api]\nproxy = \"http://127.0.0.1:3000\"\n").unwrap();
    let api = e.managed("api", "php = \"7.4\"\nproject = \"/code/api\"\n");
    std::fs::create_dir_all(e.fx.paths.managed_sites_dir().join("empty")).unwrap();
    let nameless = e.managed("nameless", "php = \"7.4\"\n");

    let report = e.offline(&e.helper).await;
    // The hint runs yard link where the file was written for, when it says.
    for (name, file, hint) in [
        ("gone", &gone, "cd /code/gone && yard link gone"),
        ("api", &api, "cd /code/api && yard link api"),
        ("nameless", &nameless, "yard link nameless"),
    ] {
        let c = only(&report, &format!("managed-file-orphan:{name}"));
        assert_eq!(c.status, CheckStatus::Ok, "{c:?}");
        assert_eq!(c.message, format!("{} belongs to no linked site", file.display()));
        assert_eq!(c.hint.as_deref(), Some(hint));
    }
    assert!(!report.checks.iter().any(|c| c.id == "managed-file-orphan:empty"));
    not_present(&report, "managed-file-mismatch");
}

#[tokio::test]
async fn an_unreadable_services_toml_makes_no_site_a_service_need() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.yard_site("blog", "[services]\nmysql = \"8.4\"\n", &dir);

    // Readable and empty, there is no instance, so the site needs one.
    let report = e.offline(&e.helper).await;
    let c = only(&report, "project-file:blog");
    assert_eq!(c.status, CheckStatus::Fail, "{c:?}");
    assert_eq!(c.message, "blog needs MySQL 8.4");

    // Unreadable, the instance may be in the file: that is the config check's to say.
    std::fs::write(e.fx.paths.services_toml(), "bogus = 1\n").unwrap();
    let report = e.offline(&e.helper).await;
    let c = only(&report, "project-file:blog");
    assert_eq!(c.status, CheckStatus::Ok, "{c:?}");
    assert_eq!(only(&report, "config").status, CheckStatus::Fail);
}

// ---- Service instances and brew sources (M4b spec §10) ----

fn unit(name: &str, state: UnitState) -> UnitInfo {
    UnitInfo { name: name.into(), state, pid: None, restarts: 0, last_error: None }
}

fn failed(name: &str) -> UnitInfo {
    let last_lines = (1..=8).map(|n| format!("line {n}")).collect();
    UnitInfo {
        last_error: Some("exited with status 1".into()),
        ..unit(name, UnitState::Failed { last_lines })
    }
}

fn running(name: &str) -> UnitInfo {
    unit(name, UnitState::Running)
}

impl Env {
    /// Doctor as yardd runs it, with its units and what the CLI's shell sets.
    async fn with(&self, units: Vec<UnitInfo>, client_env: &[(&str, &str)]) -> DoctorReport {
        let brew = self.brew();
        doctor::run(DoctorInput {
            paths: &self.fx.paths,
            brew: &brew,
            helper: &self.helper,
            state: None,
            units,
            daemon_running: true,
            resolver_dir: self.resolver.path(),
            security: &self.fx.security,
            client_env: client_env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            sleeping: Default::default(),
            home: &self.fx.paths.root().join("home"),
            tunnels: vec![],
            resolve_host: |_| None,
            shares: vec![],
            tailnet: None,
        })
        .await
    }

    /// An instance as `yard service add` leaves it: its keg and its `services.toml` entry.
    fn instance(&self, instance: &str, formula: &str, stopped: bool) {
        self.fx.add_formula(formula.rsplit('/').next().unwrap());
        self.fx.add_service(instance, formula, stopped);
    }

    /// A data directory the engine's init made.
    fn data(&self, instance: &str) {
        let data = self.fx.paths.service_data(instance);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("ibdata1"), "x").unwrap();
    }

    /// What the fake brew knows of formulae (`brew info --json=v2`'s `formulae`).
    fn formulae(&self, formulae: Value) {
        std::fs::write(self.fx.brew.path().join("fake-formulae.json"), formulae.to_string()).unwrap();
    }

    fn trust(&self, taps: &[&str], formulae: &[&str]) {
        let doc = json!({"taps": taps, "formulae": formulae, "casks": [], "commands": []});
        std::fs::write(self.fx.brew.path().join("fake-trust.json"), doc.to_string()).unwrap();
    }

    fn brew_log(&self) -> String {
        std::fs::read_to_string(self.fx.brew.path().join("fake-brew.log")).unwrap_or_default()
    }
}

fn formula(name: &str, version: &str) -> Value {
    json!({"name": name, "full_name": name, "tap": "homebrew/core", "versions": {"stable": version}})
}

fn not_present(report: &DoctorReport, prefix: &str) {
    assert!(!report.checks.iter().any(|c| c.id.starts_with(prefix)), "no {prefix}* check in {report:#?}");
}

#[tokio::test]
async fn a_failed_service_fails_with_its_last_lines_and_the_restart_hint() {
    let e = env().await;
    e.instance("mysql-8.4", "mysql@8.4", false);
    e.data("mysql-8.4");
    e.instance("redis", "redis", false);
    e.formulae(json!([formula("mysql@8.4", "8.4.13"), formula("redis", "8.0.1")]));

    let report = e.with(vec![failed("mysql-8.4"), running("redis")], &[]).await;

    let c = only(&report, "service:mysql-8.4");
    assert_eq!(c.status, CheckStatus::Fail, "{c:?}");
    assert!(c.message.contains("mysql-8.4 failed: exited with status 1"), "{c:?}");
    assert!(c.message.contains("line 8") && c.message.contains("line 4"), "{c:?}");
    assert!(!c.message.contains("line 3"), "the last 5 lines: {c:?}");
    assert_eq!(c.hint.as_deref(), Some("yard service restart mysql-8.4"));
    assert_eq!(only(&report, "service:redis").status, CheckStatus::Ok);
}

#[tokio::test]
async fn an_instance_without_its_keg_names_the_brew_command() {
    let e = env().await;
    e.fx.add_service("redis", "redis", false);
    e.formulae(json!([formula("redis", "8.0.1")]));

    // yardd runs no unit for it: reconcile left it out for the missing keg.
    let report = e.with(vec![], &[]).await;
    let c = only(&report, "service:redis");
    assert_ne!(c.status, CheckStatus::Ok, "{c:?}");
    let keg = e.fx.brew.path().join("opt/redis");
    assert!(c.message.contains(&keg.display().to_string()), "{c:?}");
    assert_eq!(c.hint.as_deref(), Some("brew install redis"), "{c:?}");
}

#[tokio::test]
async fn a_service_port_held_by_something_else_fails_the_port_check() {
    let e = env().await;
    e.instance("mysql-8.4", "mysql@8.4", false);
    e.data("mysql-8.4");
    let listener = held_listener();
    let held = listener.local_addr().unwrap().port();
    let mut ports = ports_toml(free_port(), free_port(), e.dns);
    ports.push_str(&format!("\"mysql-8.4\" = {{ port = {held}, mode = \"pinned\" }}\n"));
    std::fs::write(e.fx.paths.ports_toml(), ports).unwrap();

    let report = e.with(vec![], &[]).await;

    let c = ports_check(&report, "mysql-8.4");
    assert_eq!(c.status, CheckStatus::Fail, "{c:?}");
    assert!(c.message.contains("mysql-8.4") && c.message.contains(&held.to_string()), "{c:?}");
    assert!(c.message.contains(&format!("pid {}", std::process::id())), "{c:?}");
    assert!(c.hint.as_deref().unwrap().contains("yard ports set mysql-8.4"), "{c:?}");
    drop(listener);
}

#[tokio::test]
async fn a_database_with_no_data_fails_with_the_commands_to_start_over() {
    let e = env().await;
    e.instance("mysql-8.4", "mysql@8.4", false);
    e.instance("postgres-17", "postgresql@17", false);
    e.instance("redis", "redis", false);
    e.instance("minio", "minio/stable/minio", false);
    e.trust(&["shivammathur/php", "minio/stable"], &[]);

    // No `data/` at all.
    let report = e.offline(&e.helper).await;
    let c = only(&report, "service-data:mysql-8.4");
    assert_eq!(c.status, CheckStatus::Fail, "{c:?}");
    assert_eq!(
        c.hint.as_deref(),
        Some("yard service remove mysql-8.4 && yard service add mysql --version 8.4")
    );
    let c = only(&report, "service-data:postgres-17");
    assert_eq!(c.status, CheckStatus::Fail, "{c:?}");
    assert_eq!(
        c.hint.as_deref(),
        Some("yard service remove postgres-17 && yard service add postgres --version 17")
    );

    // An empty one is as bad; one that holds something is fine.
    std::fs::create_dir_all(e.fx.paths.service_data("mysql-8.4")).unwrap();
    e.data("postgres-17");
    let report = e.offline(&e.helper).await;
    assert_eq!(only(&report, "service-data:mysql-8.4").status, CheckStatus::Fail);
    assert_eq!(only(&report, "service-data:postgres-17").status, CheckStatus::Ok);

    // Redis's directory is made by reconcile and MinIO makes its own: neither is checked.
    for engine in ["redis", "minio"] {
        assert!(!report.checks.iter().any(|c| c.id == format!("service-data:{engine}")), "{engine}");
    }
}

#[tokio::test]
async fn a_site_asking_for_a_stopped_failed_or_missing_instance_warns() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.instance("mysql-8.4", "mysql@8.4", true);
    e.data("mysql-8.4");
    e.instance("redis", "redis", false);
    e.instance("postgres-17", "postgresql@17", false);
    e.data("postgres-17");
    e.formulae(json!([
        formula("mysql@8.4", "8.4.13"),
        formula("redis", "8.0.1"),
        formula("postgresql@17", "17.2")
    ]));
    e.yard_site("stopped", "[services]\nmysql = \"8.4\"\n", &dir);
    e.yard_site("broken", "[services]\nredis = true\n", &dir);
    e.yard_site("missing", "[services]\npostgres = \"16\"\n", &dir);
    e.yard_site("fine", "[services]\npostgres = \"17\"\n", &dir);

    let report = e.with(vec![failed("redis"), running("postgres-17")], &[]).await;

    let c = only(&report, "service-need:stopped");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.message, "stopped's .yard asks for mysql-8.4, which is stopped");
    assert_eq!(c.hint.as_deref(), Some("yard service start mysql-8.4"));
    let c = only(&report, "service-need:broken");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.message, "broken's .yard asks for redis, which has failed");
    assert_eq!(c.hint.as_deref(), Some("yard service restart redis"));
    let c = only(&report, "service-need:missing");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.message, "missing's .yard asks for postgres-16, which is not added");
    assert_eq!(c.hint.as_deref(), Some("yard service add postgres --version 16"));
    assert!(!report.checks.iter().any(|c| c.id == "service-need:fine"), "{report:#?}");

    // With no daemon only what the files say is known: the instance is stopped, not failed.
    let report = e.offline(&e.helper).await;
    assert_eq!(only(&report, "service-need:stopped").status, CheckStatus::Warn);
    assert!(!report.checks.iter().any(|c| c.id == "service-need:broken"), "{report:#?}");
}

#[tokio::test]
async fn a_plain_formula_instance_on_a_newer_line_than_its_name_warns() {
    let e = env().await;
    e.fx.add_service("mysql-9.7", "mysql", false);
    e.fx.add_service("mysql-8.4", "mysql@8.4", false);
    e.fx.add_formula("mysql@8.4");
    e.data("mysql-9.7");
    e.data("mysql-8.4");
    e.formulae(json!([formula("mysql", "26.10.0"), formula("mysql@8.4", "8.4.13")]));
    // `brew upgrade mysql` moved the plain formula's keg from 9.7 to 26.10.
    let keg = |version: &str| {
        let cellar = e.fx.brew.path().join("Cellar/mysql").join(version);
        std::fs::create_dir_all(cellar.join("bin")).unwrap();
        std::fs::write(cellar.join("bin/mysqld"), "").unwrap();
        let opt = e.fx.brew.path().join("opt/mysql");
        let _ = std::fs::remove_file(&opt);
        std::os::unix::fs::symlink(format!("../Cellar/mysql/{version}"), opt).unwrap();
    };
    keg("26.10.0_1");

    let report = e.with(vec![running("mysql-9.7"), running("mysql-8.4")], &[]).await;

    let c = only(&report, "service-line:mysql-9.7");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains("26.10") && c.message.contains("mysql-9.7"), "{c:?}");
    assert!(c.hint.as_deref().unwrap().contains("yard service add mysql --version 8.4"), "{c:?}");
    assert!(
        !report.checks.iter().any(|c| c.id == "service-line:mysql-8.4"),
        "a versioned formula never moves"
    );

    // The keg is still on the line its name says: nothing to say.
    keg("9.7.1");
    let report = e.with(vec![running("mysql-9.7"), running("mysql-8.4")], &[]).await;
    not_present(&report, "service-line");
}

#[tokio::test]
async fn a_deprecated_formula_warns_with_its_disable_date_from_one_brew_call() {
    let e = env().await;
    e.instance("mysql-8.0", "mysql@8.0", false);
    e.data("mysql-8.0");
    e.instance("redis", "redis", false);
    let old = json!({
        "name": "mysql@8.0", "full_name": "mysql@8.0", "tap": "homebrew/core", "versions": {"stable": "8.0.46"},
        "deprecated": true, "deprecation_date": "2026-04-30", "disabled": false, "disable_date": "2027-04-30"
    });
    e.formulae(json!([old, formula("redis", "8.0.1")]));

    let report = e.with(vec![running("mysql-8.0"), running("redis")], &[]).await;

    let c = only(&report, "service-deprecated:mysql-8.0");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains("mysql@8.0") && c.message.contains("2027-04-30"), "{c:?}");
    assert!(c.hint.is_some(), "{c:?}");
    assert!(!report.checks.iter().any(|c| c.id == "service-deprecated:redis"), "{report:#?}");
    let calls: Vec<String> =
        e.brew_log().lines().filter(|l| l.starts_with("info --json=v2")).map(String::from).collect();
    assert_eq!(
        calls,
        ["info --json=v2 mysql@8.0 redis", "info --json=v2 mysql@8.4 mysql"],
        "one call for every instance's formula, and one for the lines a deprecated one's hint can name"
    );
}

/// A homebrew/core formula as `brew info --json=v2` describes it, with its deprecation fields.
fn dated(name: &str, version: &str, deprecated: bool, deprecation_date: Option<&str>) -> Value {
    json!({
        "name": name, "full_name": name, "tap": "homebrew/core", "versions": {"stable": version},
        "deprecated": deprecated, "deprecation_date": deprecation_date, "disabled": false, "disable_date": null
    })
}

#[tokio::test]
async fn a_formula_brew_only_plans_to_deprecate_is_not_warned_about() {
    let e = env().await;
    e.instance("mysql-8.4", "mysql@8.4", false);
    e.data("mysql-8.4");
    e.instance("postgres-17", "postgresql@17", false);
    e.data("postgres-17");
    // As brew 7 describes them in 2026: dates set in the future, `deprecated` still false.
    let mut pg = dated("postgresql@17", "17.11", false, Some("2029-11-08"));
    pg["disable_date"] = json!("2030-11-08");
    e.formulae(json!([dated("mysql@8.4", "8.4.13", false, Some("2032-04-30")), pg]));

    let report = e.with(vec![running("mysql-8.4"), running("postgres-17")], &[]).await;

    not_present(&report, "service-deprecated");
}

#[tokio::test]
async fn a_deprecated_line_hints_the_default_line_when_brew_has_it_current() {
    let e = env().await;
    e.instance("mysql-8.0", "mysql@8.0", false);
    e.data("mysql-8.0");
    e.formulae(json!([
        dated("mysql@8.0", "8.0.46", true, Some("2026-04-30")),
        dated("mysql@8.4", "8.4.13", false, Some("2032-04-30")),
        dated("mysql", "26.10.0", false, None),
    ]));

    let report = e.with(vec![running("mysql-8.0")], &[]).await;

    let c = only(&report, "service-deprecated:mysql-8.0");
    assert_eq!(c.hint.as_deref(), Some("yard service add mysql --version 8.4"), "{c:?}");
}

#[tokio::test]
async fn a_deprecated_default_line_hints_the_current_release_never_itself() {
    let e = env().await;
    e.instance("mysql-8.4", "mysql@8.4", false);
    e.data("mysql-8.4");
    e.formulae(json!([
        dated("mysql@8.4", "8.4.13", true, Some("2026-01-01")),
        dated("mysql", "26.10.0", false, None)
    ]));

    let report = e.with(vec![running("mysql-8.4")], &[]).await;

    let c = only(&report, "service-deprecated:mysql-8.4");
    assert_eq!(c.hint.as_deref(), Some("yard service add mysql --version 26.10"), "{c:?}");
}

#[tokio::test]
async fn with_no_current_line_known_the_hint_is_brew_info() {
    let e = env().await;
    e.instance("mysql-8.0", "mysql@8.0", false);
    e.data("mysql-8.0");
    // brew knows neither mysql@8.4 nor mysql here, so asking about them fails.
    e.formulae(json!([dated("mysql@8.0", "8.0.46", true, Some("2026-04-30"))]));

    let report = e.with(vec![running("mysql-8.0")], &[]).await;

    let c = only(&report, "service-deprecated:mysql-8.0");
    assert_eq!(c.hint.as_deref(), Some("brew info mysql@8.0"), "{c:?}");
    assert!(!report.checks.iter().any(|c| c.id == "service-deprecated"), "no failure warn: {report:#?}");
}

#[tokio::test]
async fn brew_failing_to_describe_the_formulae_is_a_warning_not_an_error() {
    let e = env().await;
    e.instance("redis", "redis", false);
    // brew does not know redis here, so `info` fails as it does for an unknown formula.
    e.formulae(json!([]));

    let report = e.with(vec![running("redis")], &[]).await;

    let c = only(&report, "service-deprecated");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains("brew"), "{c:?}");
    let broken = |c: &Check| c.status == CheckStatus::Fail && c.id.starts_with("service");
    assert!(!report.checks.iter().any(broken), "never a doctor error: {report:#?}");
}

#[tokio::test]
async fn an_installed_formula_from_an_untrusted_tap_warns_with_the_trust_command() {
    let e = env().await;
    e.fx.add_php("7.1");
    e.instance("minio", "minio/stable/minio", false);
    // php@8.4 (the fixture's) and minio are untrusted; php@7.1 is trusted by itself.
    e.trust(&[], &["shivammathur/php/php@7.1"]);

    let report = e.offline(&e.helper).await;

    let trust: Vec<&Check> = report.checks.iter().filter(|c| c.id == "sources:trust").collect();
    let hints: Vec<&str> = trust.iter().filter_map(|c| c.hint.as_deref()).collect();
    assert_eq!(hints, ["yard source trust minio/stable/minio", "yard source trust shivammathur/php/php@8.4"]);
    assert!(trust.iter().all(|c| c.status == CheckStatus::Warn), "{trust:?}");
    let message = &trust[1].message;
    assert!(message.contains("shivammathur/php/php@8.4") && message.contains("trust"), "{message}");

    // Trusted, nothing is said.
    e.trust(&["shivammathur/php", "minio/stable"], &[]);
    let report = e.offline(&e.helper).await;
    not_present(&report, "sources:trust");
}

#[tokio::test]
async fn core_minio_is_never_reported_as_an_untrusted_tap_formula() {
    let e = env().await;
    let core = json!({
        "name": "minio", "full_name": "minio", "tap": "homebrew/core", "versions": {"stable": "2025.9.7"},
        "deprecated": true, "disable_date": "2027-02-17"
    });
    e.formulae(json!([core]));
    e.trust(&["shivammathur/php"], &[]);
    // homebrew/core's minio shares the keg `minio/stable/minio` would use.
    e.instance("minio", "minio", false);

    let report = e.with(vec![running("minio")], &[]).await;

    not_present(&report, "sources:trust");
    let c = only(&report, "service-deprecated:minio");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains("2027-02-17"), "{c:?}");
}

#[tokio::test]
async fn brew_older_than_six_warns_that_it_predates_tap_trust() {
    let e = env().await;
    std::fs::write(e.fx.brew.path().join("fake-brew-version"), "5.9.0\n").unwrap();
    e.trust(&[], &[]);

    let report = e.offline(&e.helper).await;

    let c = only(&report, "sources:brew");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains("Homebrew 5") && c.message.contains("6.0"), "{c:?}");
    assert!(c.hint.is_some());
    not_present(&report, "sources:trust");

    std::fs::write(e.fx.brew.path().join("fake-brew-version"), "6.0.0\n").unwrap();
    let report = e.offline(&e.helper).await;
    not_present(&report, "sources:brew");
}

#[tokio::test]
async fn a_shell_setting_brew_reads_that_yardd_lacks_warns_with_key_names_only() {
    let e = env().await;
    let id = std::process::id();
    let (xdg, forbidden) = (format!("/xdg-value-{id}"), format!("secret-value-{id}"));
    let env = [
        ("XDG_CONFIG_HOME", xdg.as_str()),
        ("HOMEBREW_FORBIDDEN_FORMULAE", forbidden.as_str()),
        ("HOMEBREW_GITHUB_API_TOKEN", "token-value"),
        ("PATH", "/shell/path"),
    ];

    let report = e.with(vec![], &env).await;

    let c = only(&report, "sources:env");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(
        c.message.contains("XDG_CONFIG_HOME") && c.message.contains("HOMEBREW_FORBIDDEN_FORMULAE"),
        "{c:?}"
    );
    for private in [&xdg, &forbidden, "token-value", "HOMEBREW_GITHUB_API_TOKEN", "PATH", "/shell/path"] {
        assert!(
            !c.message.contains(private) && !c.hint.as_deref().unwrap().contains(private),
            "{private}: {c:?}"
        );
    }
    assert_eq!(c.hint.as_deref(), Some("put it in ~/.homebrew/brew.env"));

    // Nothing the CLI sets that brew reads: nothing to say.
    let report = e.with(vec![], &[("PATH", "/shell/path")]).await;
    not_present(&report, "sources:env");
}

#[tokio::test]
async fn a_php_70_site_on_mysql_8_has_nothing_to_warn_about() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.fx.add_php("7.0");
    e.instance("mysql-8.4", "mysql@8.4", false);
    e.instance("mysql-9.7", "mysql@9.7", false);
    e.data("mysql-8.4");
    e.data("mysql-9.7");
    e.formulae(json!([formula("mysql@8.4", "8.4.13"), formula("mysql@9.7", "9.7.0")]));
    e.yard_site("legacy", "php = \"7.0\"\n[services]\nmysql = \"8.4\"\n", &dir);
    e.yard_site("newest", "php = \"7.0\"\n[services]\nmysql = \"9.7\"\n", &dir);

    let report = e.offline(&e.helper).await;

    // PHP 7.0 logs in to a MySQL 8 instance, which Yard sets up with mysql_native_password
    // and a collation 7.0 knows (seen on this machine on 2026-11-01); MySQL 9 is the
    // php-mysql-login check's, as for 7.1 to 7.3.
    not_present(&report, "php7.0-mysql");
    assert!(!report.checks.iter().any(|c| c.id == "php-mysql-login:legacy"));
    assert_eq!(only(&report, "php-mysql-login:newest").status, CheckStatus::Warn);
}

#[tokio::test]
async fn old_php_asking_for_mysql_9_warns_it_cannot_log_in() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.fx.add_php("7.3");
    e.instance("mysql-9.7", "mysql@9.7", false);
    e.instance("mysql-8.4", "mysql@8.4", false);
    e.data("mysql-9.7");
    e.data("mysql-8.4");
    e.formulae(json!([formula("mysql@9.7", "9.7.0"), formula("mysql@8.4", "8.4.13")]));
    e.yard_site("legacy", "php = \"7.3\"\n[services]\nmysql = \"9.7\"\n", &dir);
    e.yard_site("fine", "php = \"7.3\"\n[services]\nmysql = \"8.4\"\n", &dir);
    e.yard_site("modern", "php = \"8.4\"\n[services]\nmysql = \"9.7\"\n", &dir);

    let report = e.offline(&e.helper).await;

    let c = only(&report, "php-mysql-login:legacy");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains("PHP 7.3") && c.message.contains("mysql-9.7"), "{c:?}");
    assert!(c.message.contains("mysql_native_password"), "{c:?}");
    assert!(c.hint.as_deref().unwrap().contains("mysql = \"8.4\""), "{c:?}");
    for site in ["fine", "modern"] {
        let id = format!("php-mysql-login:{site}");
        assert!(!report.checks.iter().any(|c| c.id == id), "{id}");
    }
}

#[tokio::test]
async fn an_unreadable_services_toml_adds_no_service_checks() {
    let e = env().await;
    e.instance("redis", "redis", false);
    std::fs::write(e.fx.paths.services_toml(), "bogus = 1\n").unwrap();

    let report = e.with(vec![running("redis")], &[]).await;

    assert_eq!(only(&report, "config").status, CheckStatus::Fail);
    not_present(&report, "service");
    assert!(!e.brew_log().contains("info --json=v2"), "brew is not asked about instances nobody can list");
}

#[tokio::test]
async fn healthy_services_are_ok() {
    let (mysql, redis) = (free_port(), free_port());
    let pins = |unit: &str, port: u16| format!("\"{unit}\" = {{ port = {port}, mode = \"pinned\" }}\n");
    let d = prepared(&(pins("mysql-8.4", mysql) + &pins("redis", redis))).await;
    d.fx.add_formula("mysql@8.4");
    d.fx.add_formula("redis");
    d.fx.add_service("mysql-8.4", "mysql@8.4", false);
    d.fx.add_service("redis", "redis", false);
    let data = d.fx.paths.service_data("mysql-8.4");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("ibdata1"), "x").unwrap();
    let formulae = json!([formula("mysql@8.4", "8.4.13"), formula("redis", "8.0.1")]);
    std::fs::write(d.fx.brew.path().join("fake-formulae.json"), formulae.to_string()).unwrap();
    let project = d.project("blog");
    std::fs::write(project.join(".yard"), "[services]\nmysql = \"8.4\"\nredis = true\n").unwrap();
    let d = d.start().await;
    let mut c = d.client().await;
    let up = |units: &Value, name: &str| {
        units.as_array().unwrap().iter().any(|u| u["name"] == name && u["state"] == "running")
    };
    for _ in 0..200 {
        let status = c.call("status", Value::Null).await.unwrap();
        if up(&status["units"], "mysql-8.4") && up(&status["units"], "redis") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let report: DoctorReport = serde_json::from_value(c.call("doctor", Value::Null).await.unwrap()).unwrap();

    for id in ["service:mysql-8.4", "service:redis", "service-data:mysql-8.4"] {
        assert_eq!(only(&report, id).status, CheckStatus::Ok, "{id}: {report:#?}");
    }
    let problems: Vec<&Check> =
        report.checks.iter().filter(|c| c.id.starts_with("service") || c.id.starts_with("sources")).collect();
    assert!(problems.iter().all(|c| c.status == CheckStatus::Ok), "{problems:#?}");
    not_present(&report, "service-need");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn doctor_takes_null_absent_and_filled_in_params() {
    let d = prepared("").await.start().await;
    let mut c = d.client().await;
    let id = std::process::id();

    // Older clients send no params at all.
    for params in [Value::Null, json!({}), json!({"client_env": {}})] {
        let report: DoctorReport = serde_json::from_value(c.call("doctor", params).await.unwrap()).unwrap();
        assert_eq!(only(&report, "daemon").status, CheckStatus::Ok);
        not_present(&report, "sources:env");
    }
    let params = json!({"client_env": {"HOMEBREW_FORBIDDEN_FORMULAE": format!("rpc-value-{id}")}});
    let report: DoctorReport = serde_json::from_value(c.call("doctor", params).await.unwrap()).unwrap();
    let env = only(&report, "sources:env");
    assert_eq!(env.status, CheckStatus::Warn, "{env:?}");
    assert!(!env.message.contains(&format!("rpc-value-{id}")), "{env:?}");
    d.shutdown().await.unwrap();
}

fn minio_tap(deprecated_mysql: bool) -> Value {
    let mysql = json!({
        "name": "mysql@8.0", "full_name": "mysql@8.0", "tap": "homebrew/core", "versions": {"stable": "8.0.46"},
        "deprecated": deprecated_mysql, "disable_date": "2027-04-30"
    });
    let minio = json!({
        "name": "minio", "full_name": "minio/stable/minio", "tap": "minio/stable", "versions": {"stable": "2025.9.7"}
    });
    json!([mysql, formula("redis", "8.0.1"), minio])
}

fn info_calls(e: &Env) -> Vec<String> {
    e.brew_log().lines().filter(|l| l.starts_with("info --json=v2")).map(String::from).collect()
}

#[tokio::test]
async fn the_one_brew_info_call_leaves_out_formulae_brew_would_refuse() {
    let e = env().await;
    e.instance("mysql-8.0", "mysql@8.0", false);
    e.data("mysql-8.0");
    e.instance("redis", "redis", false);
    e.instance("minio", "minio/stable/minio", false);
    e.formulae(minio_tap(true));
    let units = || vec![running("mysql-8.0"), running("redis"), running("minio")];

    // minio/stable is not trusted: brew would refuse the whole call, so it is not asked for.
    e.trust(&["shivammathur/php"], &[]);
    let report = e.with(units(), &[]).await;
    let c = only(&report, "service-deprecated:mysql-8.0");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(!report.checks.iter().any(|c| c.id == "service-deprecated"), "no failure warn: {report:#?}");
    assert_eq!(info_calls(&e)[0], "info --json=v2 mysql@8.0 redis", "one call, naming no minio");
    assert_eq!(only(&report, "sources:trust").hint.as_deref(), Some("yard source trust minio/stable/minio"));

    // Trusted but not tapped: asking could make brew tap it, which a read-only doctor must not.
    std::fs::remove_file(e.fx.brew.path().join("fake-brew.log")).unwrap();
    e.trust(&["shivammathur/php", "minio/stable"], &[]);
    let report = e.with(units(), &[]).await;
    assert_eq!(info_calls(&e)[0], "info --json=v2 mysql@8.0 redis", "an untapped tap is not asked about");
    assert_eq!(only(&report, "service-deprecated:mysql-8.0").status, CheckStatus::Warn);

    // Trusted and tapped: asked about with the others, still one call.
    std::fs::remove_file(e.fx.brew.path().join("fake-brew.log")).unwrap();
    std::fs::create_dir_all(e.fx.brew.path().join("Library/Taps/minio/homebrew-stable")).unwrap();
    let report = e.with(units(), &[]).await;
    assert_eq!(info_calls(&e)[0], "info --json=v2 minio/stable/minio mysql@8.0 redis");
    assert_eq!(only(&report, "service-deprecated:mysql-8.0").status, CheckStatus::Warn);
    not_present(&report, "sources:trust");
}

#[tokio::test]
async fn trust_is_read_once_per_doctor_run() {
    let e = env().await;
    e.instance("redis", "redis", false);
    e.formulae(json!([formula("redis", "8.0.1")]));

    e.with(vec![running("redis")], &[]).await;

    let log = e.brew_log();
    let count = |call: &str| log.lines().filter(|l| *l == call).count();
    assert_eq!((count("--version"), count("trust --json=v1")), (1, 1), "{log}");
}

impl Env {
    /// A linked project holding `files` (name, text).
    fn node_site(&self, name: &str, files: &[(&str, &str)], dir: &tempfile::TempDir) -> std::path::PathBuf {
        let project = dir.path().join(name);
        std::fs::create_dir_all(&project).unwrap();
        for (file, text) in files {
            std::fs::write(project.join(file), text).unwrap();
        }
        let mut sites = std::fs::read_to_string(self.fx.paths.sites_toml()).unwrap_or_default();
        sites.push_str(&format!("[sites.{name}]\npath = {:?}\n", project.display().to_string()));
        std::fs::write(self.fx.paths.sites_toml(), sites).unwrap();
        project
    }
}

fn node_ids(report: &DoctorReport) -> Vec<&str> {
    report.checks.iter().map(|c| c.id.as_str()).filter(|id| id.starts_with("node")).collect()
}

#[tokio::test]
async fn a_node_site_missing_its_version_warns_with_the_install() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.node_site("maker", &[(".nvmrc", "16.14.0\n")], &dir);
    let report = e.offline(&e.helper).await;
    let c = only(&report, "node:maker");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(
        c.message.starts_with("maker needs Node 16.14.0 (") && c.message.ends_with("which is not installed"),
        "{c:?}"
    );
    assert_eq!(c.hint.as_deref(), Some("yard node install 16.14.0"));
    e.fx.add_node("16.14.0");
    assert!(node_ids(&e.offline(&e.helper).await).is_empty());
}

#[tokio::test]
async fn a_php_only_site_gets_no_node_check() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.node_site("plain", &[], &dir);
    assert!(node_ids(&e.offline(&e.helper).await).is_empty());
}

#[tokio::test]
async fn an_unusable_nvmrc_is_node_spec() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.node_site("maker", &[(".nvmrc", "latest\n")], &dir);
    let report = e.offline(&e.helper).await;
    let c = only(&report, "node-spec:maker");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains(".nvmrc") && c.message.contains("latest"), "{c:?}");
    assert!(c.hint.as_deref().unwrap_or_default().starts_with("put a version such as 22 in"), "{c:?}");
}

#[tokio::test]
async fn a_missing_default_used_by_a_site_warns_once() {
    let e = env().await;
    std::fs::write(e.fx.paths.yard_toml(), "default_node = \"22\"\n").unwrap();
    let dir = tempfile::tempdir().unwrap();
    e.node_site("one", &[("package.json", "{}")], &dir);
    e.node_site("two", &[("package.json", "{}")], &dir);
    let report = e.offline(&e.helper).await;
    let c = only(&report, "node-default");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.message, "the default Node (22) is not installed, and one, two use it");
    assert_eq!(c.hint.as_deref(), Some("yard node install 22"));
    assert_eq!(only(&report, "node:one").message, "one needs Node 22 (the default), which is not installed");
    only(&report, "node:two");
}

#[tokio::test]
async fn no_default_node_written_names_the_install() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.node_site("one", &[("package.json", "{}")], &dir);
    let report = e.offline(&e.helper).await;
    let c = only(&report, "node-spec:one");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.message, "no default Node is written in yard.toml");
    assert_eq!(c.hint.as_deref(), Some("yard node install 22"));
}

// ---- emailulator (M4d) ----

use support::agent_json;

fn emailulator_ids(report: &DoctorReport) -> Vec<&str> {
    ids(report).into_iter().filter(|id| id.starts_with("emailulator") || *id == "mail-host").collect()
}

async fn doctor_of(d: &support::daemon::Daemon) -> DoctorReport {
    let mut c = d.client().await;
    serde_json::from_value(c.call("doctor", Value::Null).await.unwrap()).unwrap()
}

/// A daemon whose home has the fake emailulator, its agent described by `agent` (the
/// `agent.json` text) when given. Returns the daemon and the agent's SMTP port.
async fn mail_daemon(agent: Option<fn(u16, u16) -> String>) -> (support::daemon::Daemon, u16) {
    let d = prepared("").await;
    let dir = d.fx.add_emailulator();
    let (smtp, http) = (free_port(), free_port());
    if let Some(agent) = agent {
        std::fs::write(dir.join("agent.json"), agent(smtp, http)).unwrap();
    }
    (d, smtp)
}

#[tokio::test]
async fn doctor_names_the_agent() {
    let (d, smtp) = mail_daemon(Some(|smtp, http| agent_json(0, smtp, http))).await;
    let d = d.start().await;
    let report = doctor_of(&d).await;
    let nginx = yard_core::ports::Registry::load(&d.fx.paths).unwrap().entries["nginx-http"].port;
    let check = only(&report, "emailulator");
    assert_eq!(check.status, CheckStatus::Ok, "{check:?}");
    assert_eq!(
        check.message,
        format!(
            "mail is caught by LaunchAgent com.webteractive.emailulator (pid 4242): SMTP 127.0.0.1:{smtp}, \
             web UI http://mail.yard:{nginx}"
        )
    );
    assert_eq!(emailulator_ids(&report), ["emailulator"]);
    d.shutdown().await.unwrap();
}

fn not_answering(smtp: u16, http: u16) -> String {
    agent_json(3, smtp, http).replace("\"answering\":true", "\"answering\":false")
}

#[tokio::test]
async fn doctor_fails_unanswering_emailulator() {
    let (d, _) = mail_daemon(Some(not_answering)).await;
    let shop = d.project("shop");
    std::fs::write(shop.join(".yard"), "[services]\nemailulator = true\n").unwrap();
    let d = d.start().await;
    let report = doctor_of(&d).await;
    let check = only(&report, "emailulator");
    assert_eq!(check.status, CheckStatus::Fail, "{check:?}");
    assert_eq!(check.message, "emailulator is not answering");
    assert_eq!(check.hint.as_deref(), Some("emailulator service status"));
    d.shutdown().await.unwrap();
}

/// Only the agent, with no .yard asking for it: nothing of Yard's is broken, so a warning.
#[tokio::test]
async fn doctor_warns_unanswering_agent_nothing_uses() {
    let (d, _) = mail_daemon(Some(not_answering)).await;
    let d = d.start().await;
    let report = doctor_of(&d).await;
    let check = only(&report, "emailulator");
    assert_eq!(check.status, CheckStatus::Warn, "{check:?}");
    assert_eq!(check.message, "emailulator is not answering");
    assert_eq!(check.hint.as_deref(), Some("emailulator service status"));
    d.shutdown().await.unwrap();
}

/// Offline, as `yard doctor` runs with yardd down: the same probe, from the files.
#[tokio::test]
async fn doctor_fails_missing_binary_when_yard_lists_it() {
    let e = env().await;
    let dir = e.secured_site();
    std::fs::write(dir.path().join(".yard"), "[services]\nemailulator = true\n").unwrap();
    let report = e.offline(&e.helper).await;
    let check = only(&report, "emailulator");
    assert_eq!(check.status, CheckStatus::Fail, "{check:?}");
    assert_eq!(check.message, "emailulator is not installed");
    assert_eq!(check.hint.as_deref(), Some(yard_core::emailulator::INSTALLER));
}

#[tokio::test]
async fn doctor_silent_without_emailulator() {
    let d = prepared("").await.start().await;
    assert_eq!(emailulator_ids(&doctor_of(&d).await), Vec::<&str>::new());
    d.shutdown().await.unwrap();
    // Installed but unused: nothing to say either.
    let (d, _) = mail_daemon(None).await;
    let d = d.start().await;
    assert_eq!(emailulator_ids(&doctor_of(&d).await), Vec::<&str>::new());
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn doctor_warns_old_version() {
    let e = env().await;
    let fake = e.fx.add_emailulator();
    std::fs::write(fake.join("version"), "emailulator 0.1.2 (fake, 2026-10-01)\n").unwrap();
    let dir = e.secured_site();
    std::fs::write(dir.path().join(".yard"), "[services]\nemailulator = true\n").unwrap();
    let report = e.offline(&e.helper).await;
    let check = only(&report, "emailulator-version");
    assert_eq!(check.status, CheckStatus::Warn, "{check:?}");
    assert_eq!(check.message, "emailulator 0.1.2 is older than 0.1.3");
    assert_eq!(check.hint.as_deref(), Some("emailulator self-update"));
    assert_eq!(only(&report, "emailulator").hint.as_deref(), Some("emailulator self-update"));
}

/// Offline, a hung binary costs the doctor seconds, not ten: and what it cannot read is a
/// warning, never an emailulator that is not installed.
#[tokio::test]
async fn offline_doctor_waits_briefly_on_a_hung_emailulator() {
    let e = env().await;
    let fake = e.fx.add_emailulator();
    std::fs::write(fake.join("hang-version"), "").unwrap();
    let dir = e.secured_site();
    std::fs::write(dir.path().join(".yard"), "[services]\nemailulator = true\n").unwrap();
    let started = std::time::Instant::now();
    let report = e.offline(&e.helper).await;
    assert!(started.elapsed() < Duration::from_secs(4), "doctor took {:?}", started.elapsed());
    let check = only(&report, "emailulator-status");
    assert_eq!(check.status, CheckStatus::Warn, "{check:?}");
    assert!(check.message.contains("did not answer within 2 s"), "{check:?}");
    assert_eq!(emailulator_ids(&report), ["emailulator-status"], "{report:#?}");
}

#[tokio::test]
async fn doctor_warns_unreadable_status() {
    let (d, _) = mail_daemon(Some(|_, _| "0\nnot json".to_string())).await;
    let shop = d.project("shop");
    std::fs::write(shop.join(".yard"), "[services]\nemailulator = true\n").unwrap();
    let d = d.start().await;
    let report = doctor_of(&d).await;
    let check = only(&report, "emailulator-status");
    assert_eq!(check.status, CheckStatus::Warn, "{check:?}");
    assert!(check.message.starts_with("could not ask emailulator: "), "{check:?}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn doctor_warns_site_named_mail() {
    let (d, _) = mail_daemon(Some(|smtp, http| agent_json(0, smtp, http))).await;
    d.project("mail");
    let d = d.start().await;
    let report = doctor_of(&d).await;
    let check = only(&report, "mail-host");
    assert_eq!(check.status, CheckStatus::Warn, "{check:?}");
    assert_eq!(check.message, "the site mail is served at mail.yard, so emailulator's web UI is not");
    assert_eq!(check.hint.as_deref(), Some("yard unlink mail"));
    assert!(only(&report, "emailulator").message.contains("web UI http://127.0.0.1:"), "{report:#?}");
    d.shutdown().await.unwrap();
}

/// After `emailulator service uninstall`, the hint yard service remove gives, doctor has
/// nothing to fail on while no .yard asks for emailulator, though services.toml records it.
#[tokio::test]
async fn doctor_silent_after_the_agent_is_uninstalled() {
    let (d, _) = mail_daemon(None).await;
    let bin = d.fx.paths.root().join("home/.local/bin/emailulator");
    std::fs::write(
        d.fx.paths.services_toml(),
        format!("[emailulator]\npath = {:?}\n", bin.display().to_string()),
    )
    .unwrap();
    let d = d.start().await;
    assert_eq!(emailulator_ids(&doctor_of(&d).await), Vec::<&str>::new());
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn doctor_says_not_installed_when_a_yard_asks_and_no_agent() {
    let (d, _) = mail_daemon(None).await;
    let shop = d.project("shop");
    std::fs::write(shop.join(".yard"), "[services]\nemailulator = true\n").unwrap();
    let d = d.start().await;
    let report = doctor_of(&d).await;
    let check = only(&report, "emailulator");
    assert_eq!(check.status, CheckStatus::Fail, "{check:?}");
    assert_eq!(check.message, "emailulator's LaunchAgent is not installed");
    assert_eq!(check.hint.as_deref(), Some("yard service add emailulator"));
    d.shutdown().await.unwrap();
}

mod tunnels {
    use super::support::auto_range;
    use super::support::daemon::{Client, Daemon, prepared, run_job};
    use serde_json::{Value, json};
    use std::time::Duration;
    use yard_core::brew::Brew;
    use yard_core::tunnel::cloudflared::cert_path;
    use yard_core::tunnel::facts::{Facts, LeftRecord, NamedFacts};
    use yard_daemon::doctor::{self, DoctorInput};
    use yard_daemon::helper_client::HelperClient;
    use yard_proto::Check;

    /// A daemon with the fake cloudflared and `blog` linked (its docroot `public/`), not started.
    async fn tunnel_daemon() -> Daemon {
        let d = prepared("").await;
        d.fx.add_cloudflared();
        let ports = std::fs::read_to_string(d.fx.paths.ports_toml()).unwrap();
        std::fs::write(d.fx.paths.ports_toml(), format!("{}{ports}", auto_range())).unwrap();
        let blog = d.project("blog");
        std::fs::create_dir_all(blog.join("public")).unwrap();
        d
    }

    async fn checks(c: &mut Client) -> Vec<Check> {
        let report = c.call("doctor", Value::Null).await.unwrap();
        serde_json::from_value(report["checks"].clone()).unwrap()
    }

    fn find<'a>(checks: &'a [Check], id: &str) -> Option<&'a Check> {
        checks.iter().find(|c| c.id == id)
    }

    fn status(checks: &[Check], id: &str) -> Option<String> {
        find(checks, id).map(|c| serde_json::to_value(c.status).unwrap().as_str().unwrap().to_string())
    }

    async fn add_quick(c: &mut Client) {
        let (lines, error) = run_job(c, "tunnels.add", json!({"site": "blog"})).await;
        assert_eq!(error, None, "{lines:?}");
    }

    fn cloudflared_dir(d: &Daemon) -> std::path::PathBuf {
        Brew::new(d.fx.brew.path()).cloudflared_bin().parent().unwrap().to_path_buf()
    }

    #[tokio::test]
    async fn doctor_is_silent_without_tunnels() {
        let d = tunnel_daemon().await.start().await;
        let mut c = d.client().await;
        let checks = checks(&mut c).await;
        let ids: Vec<&str> = checks
            .iter()
            .map(|c| c.id.as_str())
            .filter(|id| id.contains("tunnel") || *id == "cloudflared")
            .collect();
        assert!(ids.is_empty(), "{ids:?}");
        d.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn doctor_reports_a_ready_tunnel_and_a_missing_login() {
        let d = tunnel_daemon().await;
        std::fs::write(
            d.fx.paths.yard_toml(),
            "[tunnels.cloudflared]\ndomains = [\"example.com\", \"example.org\"]\n",
        )
        .unwrap();
        let cert = cert_path(&d.opts.home, "example.com");
        std::fs::create_dir_all(cert.parent().unwrap()).unwrap();
        std::fs::write(&cert, "x").unwrap();
        let d = d.start().await;
        let mut c = d.client().await;
        add_quick(&mut c).await;
        let checks = checks(&mut c).await;
        assert_eq!(status(&checks, "cloudflared").as_deref(), Some("ok"), "{checks:?}");
        assert_eq!(status(&checks, "tunnel:blog").as_deref(), Some("ok"), "{checks:?}");
        let login: Vec<&Check> = checks.iter().filter(|c| c.id == "tunnel-login").collect();
        assert_eq!(login.len(), 1, "{login:?}");
        assert_eq!(login[0].hint.as_deref(), Some("yard tunnels domain add example.org"));
        d.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn doctor_warns_while_connecting() {
        let d = tunnel_daemon().await.start().await;
        let mut c = d.client().await;
        add_quick(&mut c).await;
        std::fs::write(cloudflared_dir(&d).join("not-ready"), "").unwrap();
        let mut last = vec![];
        for _ in 0..50 {
            last = checks(&mut c).await;
            if status(&last, "tunnel:blog").as_deref() == Some("warn") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let check = find(&last, "tunnel:blog").expect("a tunnel check");
        assert_eq!(status(&last, "tunnel:blog").as_deref(), Some("warn"), "{check:?}");
        assert!(check.message.contains("connecting to Cloudflare"), "{check:?}");
        let log = d.fx.paths.root().join("logs/tunnel-blog.log");
        assert_eq!(check.hint, Some(format!("tail -n 50 {}", log.display())), "{check:?}");
        d.shutdown().await.unwrap();
    }

    fn named_facts(d: &Daemon, credentials: std::path::PathBuf) {
        let mut text = std::fs::read_to_string(d.fx.paths.sites_toml()).unwrap();
        text.push_str("\n[sites.blog.tunnel]\nhost = \"blog.example.com\"\n");
        std::fs::write(d.fx.paths.sites_toml(), text).unwrap();
        let mut facts = Facts::default();
        facts.named.insert(
            "blog".into(),
            NamedFacts {
                id: "id-1".into(),
                name: "yard-blog".into(),
                created_by_yard: true,
                routed: vec!["blog.example.com".into()],
                credentials,
                domain: "example.com".into(),
            },
        );
        facts.save(&d.fx.paths.tunnels_state()).unwrap();
    }

    #[tokio::test]
    async fn doctor_fails_missing_credentials() {
        let d = tunnel_daemon().await;
        named_facts(&d, d.opts.home.join("gone.json"));
        let d = d.start().await;
        let mut c = d.client().await;
        let checks = checks(&mut c).await;
        let check = find(&checks, "tunnel-credentials:blog").expect("a credentials check");
        assert_eq!(status(&checks, "tunnel-credentials:blog").as_deref(), Some("fail"));
        assert!(check.message.contains("gone.json"), "{check:?}");
        assert_eq!(
            check.hint.as_deref(),
            Some("yard untunnel blog && yard tunnel blog --host blog.example.com")
        );
        d.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn doctor_drops_a_gone_record_and_warns_a_kept_one() {
        let d = tunnel_daemon().await;
        let mut facts = Facts::default();
        for host in ["gone.example.com", "kept.example.com"] {
            facts.dns_left.push(LeftRecord {
                host: host.into(),
                target: "id-1.cfargotunnel.com".into(),
                since: "2026-11-01".into(),
            });
        }
        facts.save(&d.fx.paths.tunnels_state()).unwrap();
        // The CLI's doctor while yardd is down warns but never writes the file.
        let helper = HelperClient::new(&d.opts.helper_socket);
        let brew = Brew::new(d.fx.brew.path());
        let offline = doctor::run(DoctorInput {
            paths: &d.fx.paths,
            brew: &brew,
            helper: &helper,
            state: None,
            units: vec![],
            daemon_running: false,
            resolver_dir: &d.opts.resolver_dir,
            security: &d.fx.security,
            client_env: Default::default(),
            sleeping: Default::default(),
            home: &d.opts.home,
            tunnels: vec![],
            resolve_host: d.opts.resolve_host,
            shares: vec![],
            tailnet: None,
        })
        .await;
        assert!(offline.checks.iter().any(|c| c.id == "tunnel-dns:kept.example.com"), "{:?}", offline.checks);
        assert_eq!(Facts::load(&d.fx.paths.tunnels_state()).unwrap(), facts);

        let d = d.start().await;
        let mut c = d.client().await;
        let checks = checks(&mut c).await;
        let dns: Vec<&Check> = checks.iter().filter(|c| c.id.starts_with("tunnel-dns:")).collect();
        assert_eq!(dns.len(), 1, "{dns:?}");
        assert_eq!(dns[0].id, "tunnel-dns:kept.example.com");
        assert_eq!(dns[0].message, "the DNS record kept.example.com → id-1.cfargotunnel.com is still there");
        assert_eq!(
            dns[0].hint.as_deref(),
            Some("delete the CNAME kept.example.com in the Cloudflare dashboard")
        );
        let left = Facts::load(&d.fx.paths.tunnels_state()).unwrap().dns_left;
        assert_eq!(left.iter().map(|l| l.host.as_str()).collect::<Vec<_>>(), ["kept.example.com"]);
        d.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn doctor_warns_a_vite_hot_file() {
        let d = tunnel_daemon().await;
        let hot = d.projects.path().join("blog/public/hot");
        std::fs::write(&hot, "http://127.0.0.1:5173").unwrap();
        let d = d.start().await;
        let mut c = d.client().await;
        add_quick(&mut c).await;
        let checks = checks(&mut c).await;
        let check = find(&checks, "tunnel-hot:blog").expect("a hot-file check");
        assert_eq!(status(&checks, "tunnel-hot:blog").as_deref(), Some("warn"));
        let hint = check.hint.clone().unwrap_or_default();
        assert!(hint.starts_with("stop npm run dev, or delete ") && hint.ends_with("public/hot"), "{hint}");
        d.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn doctor_names_a_leftover_tunnel() {
        let d = tunnel_daemon().await;
        let mut facts = Facts::default();
        facts.named.insert(
            "old".into(),
            NamedFacts {
                id: "id-old".into(),
                name: "yard-old".into(),
                created_by_yard: true,
                routed: vec![],
                credentials: d.opts.home.join("x.json"),
                domain: "example.com".into(),
            },
        );
        facts.save(&d.fx.paths.tunnels_state()).unwrap();
        let d = d.start().await;
        let mut c = d.client().await;
        let checks = checks(&mut c).await;
        let check = find(&checks, "tunnel-leftover:yard-old").expect("a leftover check");
        assert_eq!(status(&checks, "tunnel-leftover:yard-old").as_deref(), Some("warn"));
        assert_eq!(check.hint.as_deref(), Some("yard untunnel old"));
        d.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn doctor_fails_a_corrupt_tunnels_json() {
        let d = tunnel_daemon().await;
        let file = d.fx.paths.tunnels_state();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{ not json").unwrap();
        let d = d.start().await;
        let mut c = d.client().await;
        let checks = checks(&mut c).await;
        let check = find(&checks, "tunnel-state").expect("a check for the broken file");
        assert_eq!(status(&checks, "tunnel-state").as_deref(), Some("fail"));
        assert!(check.message.contains("is not valid"), "{check:?}");
        assert_eq!(check.hint.clone().unwrap_or_default(), format!("fix the JSON in {}", file.display()));
        d.shutdown().await.unwrap();
    }
}

/// Doctor on recipe engines and their programs (recipes spec §12).
mod recipes {
    use super::support::daemon::{Client, prepared};
    use super::support::{free_port, served, wait_until};
    use serde_json::Value;
    use std::time::Duration;
    use yard_proto::{Check, CheckStatus};

    async fn checks(c: &mut Client) -> Vec<Check> {
        let report = c.call("doctor", Value::Null).await.unwrap();
        serde_json::from_value(report["checks"].clone()).unwrap()
    }

    fn find<'a>(checks: &'a [Check], id: &str) -> Option<&'a Check> {
        checks.iter().find(|c| c.id == id)
    }

    fn echo(addr: &str, usual: u16) -> String {
        format!(
            "schema = 1\nkey = \"echo\"\nname = \"Echo\"\n\n[source]\nkind = \"brew\"\nformula = \"fake-echo\"\n\n\
             [ports]\nmain = {usual}\n\n[run]\ncommand = [\"{{home}}/bin/fake-service\", \"{addr}:{{port.main}}\"]\n\n\
             [health]\ntcp = \"main\"\n"
        )
    }

    #[tokio::test]
    async fn a_broken_recipe_fails_engine() {
        let d = prepared("").await;
        d.fx.add_recipe("echo", "schema = 1\nkey = \"echo\"\nname = \n");
        let d = d.start().await;
        let mut c = d.client().await;
        let all = checks(&mut c).await;
        let check = find(&all, "engine:echo").unwrap_or_else(|| panic!("{all:?}"));
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(check.message.contains("echo.toml:3:"), "{}", check.message);
        assert_eq!(
            check.hint.as_deref(),
            Some(
                format!("yard engines check {}", d.fx.paths.engines_dir().join("echo.toml").display())
                    .as_str()
            )
        );
        d.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_missing_program_fails_engine_program() {
        let d = prepared("").await;
        d.fx.add_recipe(
            "dl",
            &format!(
                "schema = 1\nkey = \"dl\"\nname = \"Dl\"\n\n[source]\nkind = \"download\"\nversion = \"1.0\"\n\
                 url = \"https://example.com/dl.tgz\"\nsha256 = \"{}\"\n\n[ports]\nmain = {}\n\n[run]\n\
                 command = [\"{{home}}/fake-service\", \"127.0.0.1:{{port.main}}\"]\n\n[health]\ntcp = \"main\"\n",
                "a".repeat(64),
                free_port()
            ),
        );
        std::fs::write(d.fx.paths.services_toml(), "[services.dl]\nengine = \"dl\"\nversion = \"0.9\"\n")
            .unwrap();
        let d = d.start().await;
        let mut c = d.client().await;
        let all = checks(&mut c).await;
        let program = find(&all, "engine-program:dl").unwrap_or_else(|| panic!("{all:?}"));
        assert_eq!(program.status, CheckStatus::Fail);
        assert_eq!(program.hint.as_deref(), Some("yard engines install dl"));
        // engine-version: the recipe pins 1.0, the instance recorded 0.9.
        let version = find(&all, "engine-version:dl").unwrap_or_else(|| panic!("{all:?}"));
        assert_eq!(version.status, CheckStatus::Ok);
        assert!(version.message.contains("0.9") && version.message.contains("1.0"), "{}", version.message);
        d.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_wildcard_listener_warns_service_exposed() {
        let port = free_port();
        let d = prepared(&format!("\"echo\" = {{ port = {port}, mode = \"pinned\" }}\n")).await;
        d.fx.add_fake_formula("fake-echo");
        d.fx.add_recipe("echo", &echo("0.0.0.0", port));
        d.fx.add_service("echo", "fake-echo", false);
        let d = d.start().await;
        let mut c = d.client().await;
        assert!(wait_until(|| served(port), Duration::from_secs(5)).await);
        let mut exposed = None;
        for _ in 0..50 {
            exposed = find(&checks(&mut c).await, "service-exposed:echo").cloned();
            if exposed.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let exposed = exposed.expect("service-exposed:echo");
        assert_eq!(exposed.status, CheckStatus::Warn);
        assert!(exposed.message.contains(&format!("*:{port}")), "{}", exposed.message);
        d.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_loopback_listener_is_not_exposed() {
        let port = free_port();
        let d = prepared(&format!("\"echo\" = {{ port = {port}, mode = \"pinned\" }}\n")).await;
        d.fx.add_fake_formula("fake-echo");
        d.fx.add_recipe("echo", &echo("127.0.0.1", port));
        d.fx.add_service("echo", "fake-echo", false);
        let d = d.start().await;
        let mut c = d.client().await;
        assert!(wait_until(|| served(port), Duration::from_secs(5)).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(find(&checks(&mut c).await, "service-exposed:echo").is_none());
        d.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn unused_install_roots_are_reported() {
        let d = prepared("").await;
        let old = d.fx.paths.program_root("gone", "1.0");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("bin"), vec![0u8; 2048]).unwrap();
        let d = d.start().await;
        let mut c = d.client().await;
        let all = checks(&mut c).await;
        let unused = find(&all, "programs-unused").unwrap_or_else(|| panic!("{all:?}"));
        assert_eq!(unused.status, CheckStatus::Ok);
        assert!(
            unused.message.contains("gone/1.0") && unused.message.contains("2.0 KB"),
            "{}",
            unused.message
        );
        d.shutdown().await.unwrap();
    }
}

// ---- runtimes (runtimes spec §14) ----

/// A Composer version as `runtime.install` leaves it, without a download.
fn put_composer(paths: &yard_core::Paths, version: &str) {
    let root = paths.install_root("composer", version);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("composer.phar"), "<?php\n").unwrap();
    let v: yard_core::runtimes::version::RuntimeVersion = version.parse().unwrap();
    let record = yard_core::runtimes::select::InstallRecord {
        requires_php: (v >= "2.3.0".parse().unwrap()).then(|| "7.2.5".parse().unwrap()),
        version: v,
        url: String::new(),
        sha256: "a".repeat(64),
        installed_at: String::new(),
    };
    std::fs::write(paths.install_record("composer", version), record.render()).unwrap();
}

fn runtime_ids(report: &DoctorReport) -> Vec<&str> {
    report
        .checks
        .iter()
        .map(|c| c.id.as_str())
        .filter(|id| id.starts_with("runtime") || id.starts_with("composer"))
        .collect()
}

/// A Composer installed before an advisory covered it keeps running (refusing it would stop every
/// project on it), so doctor names it and how to move off it.
#[tokio::test]
async fn an_installed_composer_an_advisory_covers_is_named() {
    let e = env().await;
    put_composer(&e.fx.paths, "2.7.7");
    put_composer(&e.fx.paths, "2.11.2");
    let report = e.offline(&e.helper).await;
    let c = only(&report, "composer-insecure:2.7.7");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(
        c.message.starts_with("Composer 2.7.7 is installed and has a known security flaw ("),
        "{}",
        c.message
    );
    assert!(c.message.ends_with("; Composer 2.11.2 and later are fixed"), "{}", c.message);
    assert_eq!(
        c.hint.as_deref(),
        Some(
            "yard runtime install composer 2.11.2, move what runs 2.7.7 onto it, then yard runtime uninstall composer 2.7.7"
        )
    );
    assert!(!report.checks.iter().any(|c| c.id == "composer-insecure:2.11.2"));
}

#[tokio::test]
async fn a_written_composer_default_that_is_gone_is_named_as_the_default() {
    let e = env().await;
    std::fs::write(e.fx.paths.yard_toml(), "[runtimes.composer]\ndefault = \"2.11.2\"\n").unwrap();
    let dir = tempfile::tempdir().unwrap();
    e.node_site("shop", &[("composer.json", "{}")], &dir);
    let report = e.offline(&e.helper).await;
    let c = only(&report, "runtime-missing:shop:composer");
    assert_eq!(c.message, "shop needs Composer 2.11.2 (the default), which is not installed");
    assert_eq!(c.hint.as_deref(), Some("yard runtime install composer 2.11.2"));
}

#[tokio::test]
async fn doctor_warns_a_sites_missing_composer() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.node_site("shop", &[("composer.json", "{}")], &dir);
    let report = e.offline(&e.helper).await;
    let c = only(&report, "runtime-missing:shop:composer");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.message, "shop needs Composer 2, which is not installed");
    assert_eq!(c.hint.as_deref(), Some("yard runtime install composer 2"));
    put_composer(&e.fx.paths, "2.11.2");
    // Installed, but yardd has not written it as the default yet.
    let report = e.offline(&e.helper).await;
    let c = only(&report, "runtime-missing:shop:composer");
    assert_eq!(c.message, "shop needs Composer 2, and yard.toml names no Composer default yet");
    assert_eq!(c.hint.as_deref(), Some("yard runtime default composer 2.11.2"));
    std::fs::write(e.fx.paths.yard_toml(), "[runtimes.composer]\ndefault = \"2.11.2\"\n").unwrap();
    assert!(runtime_ids(&e.offline(&e.helper).await).is_empty());
}

#[tokio::test]
async fn doctor_warns_a_composer_too_new_for_the_sites_php() {
    let e = env().await;
    e.fx.add_php("7.1");
    let dir = tempfile::tempdir().unwrap();
    e.node_site(
        "old",
        &[("composer.json", "{}"), (".yard", "php = \"7.1\"\n\n[runtimes]\ncomposer = \"2\"\n")],
        &dir,
    );
    put_composer(&e.fx.paths, "2.11.2");
    let report = e.offline(&e.helper).await;
    let c = only(&report, "composer-php:old");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains("Composer 2.11.2 needs PHP 7.2.5"), "{c:?}");
    assert_eq!(c.hint.as_deref(), Some("yard runtime install composer 2.2"));
}

#[tokio::test]
async fn doctor_names_an_unknown_runtime() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.node_site("shop", &[(".yard", "[runtimes]\nbun = \"1\"\n")], &dir);
    let report = e.offline(&e.helper).await;
    let c = only(&report, "runtime-unknown:shop:bun");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.hint.as_deref(), Some("add ~/.yard/runtimes/bun.toml"));
}

#[tokio::test]
async fn doctor_notes_brews_composer_while_yard_has_none() {
    let e = env().await;
    std::fs::create_dir_all(e.fx.brew.path().join("bin")).unwrap();
    std::fs::write(e.fx.brew.path().join("bin/composer"), "").unwrap();
    let report = e.offline(&e.helper).await;
    let c = only(&report, "composer-brew");
    assert_eq!(c.status, CheckStatus::Ok, "{c:?}");
    assert_eq!(c.hint.as_deref(), Some("yard runtime install composer"));
    put_composer(&e.fx.paths, "2.11.2");
    assert!(!ids(&e.offline(&e.helper).await).contains(&"composer-brew"));
}

/// While the shim falls back to brew's composer, a site it serves is not missing anything: it
/// is named under composer-brew instead. A PHP 7.1 site, which brew's Composer cannot run on,
/// still warns, for the pin its committed .yard needs.
#[tokio::test]
async fn brews_composer_covers_the_sites_it_runs_for() {
    let e = env().await;
    e.fx.add_php("7.1");
    std::fs::create_dir_all(e.fx.brew.path().join("bin")).unwrap();
    std::fs::write(e.fx.brew.path().join("bin/composer"), "").unwrap();
    let (shop, old) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    e.node_site("shop", &[("composer.json", "{}")], &shop);
    e.node_site("old", &[("composer.json", "{}"), (".yard", "php = \"7.1\"\n")], &old);
    let report = e.offline(&e.helper).await;
    let ids = runtime_ids(&report);
    assert!(!ids.contains(&"runtime-missing:shop:composer"), "{ids:?}");
    assert!(ids.contains(&"composer-pin:old"), "it needs a pin of its own: {ids:?}");
    let c = only(&report, "composer-brew");
    assert!(c.message.contains("shop"), "{c:?}");
    assert!(!c.message.contains("old"), "{c:?}");
}

#[tokio::test]
async fn doctor_is_quiet_for_a_site_without_composer_json() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    e.node_site("plain", &[], &dir);
    assert!(runtime_ids(&e.offline(&e.helper).await).is_empty());
}

// ---- explicit defaults (explicit-defaults spec §2.4, §2.5) ----

#[tokio::test]
async fn written_defaults_show_as_info() {
    let d = prepared("").await.start().await;
    let file = d.fx.paths.yard_toml();
    let written = || std::fs::read_to_string(&file).unwrap_or_default().contains("default_php");
    assert!(wait_until(written, Duration::from_secs(10)).await);
    let report = doctor_of(&d).await;
    let c = only(&report, "runtime-default-written:php");
    assert_eq!(c.status, CheckStatus::Ok, "{c:?}");
    assert_eq!(
        c.message,
        "wrote default_php = \"8.4\" to yard.toml; yard runtime default php <version> changes it"
    );
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_prefix_default_warns_with_its_exact_version() {
    let e = env().await;
    e.fx.add_node("22.3.0");
    e.fx.add_node("22.23.5");
    std::fs::write(e.fx.paths.yard_toml(), "default_php = \"8.4\"\ndefault_node = \"22\"\n").unwrap();
    let report = e.offline(&e.helper).await;
    let c = only(&report, "runtime-default-not-exact:node");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(c.message, "default_node = \"22\" in yard.toml is not one version; it runs Node 22.23.5 now");
    assert_eq!(c.hint.as_deref(), Some("yard node default 22.23.5"));
}

#[tokio::test]
async fn a_committed_old_project_without_a_pin_is_named() {
    let e = env().await;
    e.fx.add_php("7.1");
    put_composer(&e.fx.paths, "2.2.32");
    put_composer(&e.fx.paths, "2.11.2");
    std::fs::write(
        e.fx.paths.yard_toml(),
        "default_php = \"8.4\"\n\n[runtimes.composer]\ndefault = \"2.11.2\"\n",
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let project = e.node_site("old", &[("composer.json", "{}"), (".yard", "php = \"7.1\"\n")], &dir);
    let report = e.offline(&e.helper).await;
    let c = only(&report, "composer-pin:old");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert!(c.message.contains("cannot run Composer 2.11.2"), "{c:?}");
    let file = project.join(".yard");
    assert_eq!(c.hint, Some(format!("add [runtimes] composer = \"2.2.32\" to {}", file.display())));
    assert!(
        runtime_ids(&report).iter().all(|id| !id.starts_with("runtime-") || !id.contains(":old")),
        "named once: {report:#?}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "php = \"7.1\"\n", "never edited");
}

// ---- PHP builds (runtimes spec §10.3, §10.5) ----

/// A prefix with a build's programs, a build file for it and the check's record.
fn path_build(e: &Env, name: &str, full: &str, error: Option<&str>) -> std::path::PathBuf {
    let prefix = e.fx.root.path().join(format!("builds/{name}"));
    for bin in yard_core::php_builds::PROGRAMS {
        std::fs::create_dir_all(prefix.join(bin).parent().unwrap()).unwrap();
        std::fs::write(prefix.join(bin), "").unwrap();
    }
    let dir = e.fx.paths.php_build_files_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{name}.toml")),
        format!(
            "schema = 1\nname = \"{name}\"\n[source]\nkind = \"path\"\nprefix = {:?}\n",
            prefix.display().to_string()
        ),
    )
    .unwrap();
    let mut state = yard_core::php_builds::read_state(&e.fx.paths);
    state.insert(
        name.to_string(),
        yard_core::php_builds::Checked {
            prefix: prefix.clone(),
            mtime: yard_core::php_builds::mtime(&prefix.join("bin/php")).unwrap(),
            config_mtime: None,
            file_mtime: None,
            full: Some(full.to_string()),
            ini_dir: None,
            error: error.map(str::to_string),
        },
    );
    yard_core::php_builds::write_state(&e.fx.paths, &state).unwrap();
    prefix
}

#[tokio::test]
async fn a_path_build_is_ok_and_says_so_when_brew_has_no_such_line() {
    let e = env().await;
    let prefix = path_build(&e, "8.6-dev", "8.6.0", None);
    let report = e.offline(&e.helper).await;
    let c = only(&report, "php-build:8.6-dev");
    assert_eq!(c.status, CheckStatus::Ok, "{c:?}");
    assert_eq!(
        c.message,
        format!(
            "8.6-dev runs PHP 8.6.0 from {}; Yard has no brew build of 8.6 to compare it with, so it checks only what is here",
            prefix.display()
        )
    );
    path_build(&e, "8.4-asan", "8.4.3", None);
    let report = e.offline(&e.helper).await;
    assert_eq!(only(&report, "php-build:8.4-asan").status, CheckStatus::Ok);
}

#[tokio::test]
async fn a_path_build_that_fails_its_check_is_named() {
    let e = env().await;
    path_build(&e, "8.4-asan", "8.3.14", Some("bin/php-config says 8.3.14, but 8.4-asan is a PHP 8.4 build"));
    let broken = e.fx.paths.php_build_files_dir().join("8.4-zts.toml");
    std::fs::write(&broken, "schema = 1\nname = \"8.4-zts\"\n[source]\nkind = \"path\"\nprefix = \"/x\"\n")
        .unwrap();
    let report = e.offline(&e.helper).await;
    let c = only(&report, "php-build:8.4-asan");
    assert_eq!(c.status, CheckStatus::Fail, "{c:?}");
    assert!(c.message.contains("bin/php-config says 8.3.14, but 8.4-asan is a PHP 8.4 build"), "{c:?}");
    let file = e.fx.paths.php_build_files_dir().join("8.4-asan.toml");
    assert_eq!(c.hint.as_deref(), Some(format!("edit {}", file.display()).as_str()));
    let c = only(&report, "php-build:8.4-zts");
    assert_eq!(c.status, CheckStatus::Fail, "{c:?}");
    assert!(c.message.contains(&broken.display().to_string()) && c.message.contains("line 2"), "{c:?}");
    assert_eq!(c.hint.as_deref(), Some(format!("edit {}", broken.display()).as_str()));
}

#[tokio::test]
async fn a_keg_whose_formula_left_the_tap_warns() {
    let e = env().await;
    e.fx.add_php("7.0");
    let report = e.offline(&e.helper).await;
    assert!(!report.checks.iter().any(|c| c.id.starts_with("php-formula-gone")), "no tap, no check");
    let tap = e.fx.brew.path().join("Library/Taps/shivammathur/homebrew-php");
    std::fs::create_dir_all(tap.join("Formula")).unwrap();
    std::fs::create_dir_all(tap.join("Aliases")).unwrap();
    std::fs::write(tap.join("Formula/php@8.4.rb"), "").unwrap();
    let report = e.offline(&e.helper).await;
    let c = only(&report, "php-formula-gone:7.0");
    assert_eq!(c.status, CheckStatus::Warn, "{c:?}");
    assert_eq!(
        c.message,
        "brew's shivammathur/php no longer has php@7.0; its keg stays, but brew's library upgrades can break it"
    );
    assert_eq!(c.hint.as_deref(), Some("build it yourself and add ~/.yard/runtimes/php/7.0-<label>.toml"));
    assert!(!report.checks.iter().any(|c| c.id == "php-formula-gone:8.4"), "{report:#?}");
    std::fs::write(tap.join("Aliases/php@7.0"), "").unwrap();
    let report = e.offline(&e.helper).await;
    assert!(!report.checks.iter().any(|c| c.id == "php-formula-gone:7.0"));
}

#[tokio::test]
async fn a_broken_recipe_is_doctors_runtime_check() {
    let e = env().await;
    std::fs::create_dir_all(e.fx.paths.runtimes_dir()).unwrap();
    std::fs::write(e.fx.paths.runtimes_dir().join("e2e.toml"), "schema = 1\nkey = \"e2e\"\nname = \n")
        .unwrap();
    let report = e.offline(&e.helper).await;
    let c = only(&report, "runtime:e2e");
    assert_eq!(c.status, CheckStatus::Fail, "{c:?}");
    assert!(c.message.contains("e2e.toml:3:"), "{c:?}");
    assert_eq!(
        c.hint.as_deref(),
        Some(format!("fix {}", e.fx.paths.runtimes_dir().join("e2e.toml").display()).as_str())
    );
}

mod shares {
    use super::*;
    use yard_daemon::doctor::{ShareFacts, share_checks};
    use yard_proto::{ShareInfo, ShareState};

    fn share(state: ShareState) -> ShareInfo {
        ShareInfo {
            site: "blog".into(),
            device: "blog-k7m2q9".into(),
            url: None,
            dns_name: None,
            state,
            login_url: None,
            key_expiry: None,
            unit: "share-blog".into(),
            port: 29001,
            wg_port: 29002,
            last_error: None,
        }
    }

    fn running(dns: &str, expires_in_days: i64) -> ShareInfo {
        let expiry = time::OffsetDateTime::now_utc() + time::Duration::days(expires_in_days);
        ShareInfo {
            url: Some(format!("https://{dns}/")),
            dns_name: Some(dns.into()),
            key_expiry: Some(expiry.format(&time::format_description::well_known::Rfc3339).unwrap()),
            ..share(ShareState::Running)
        }
    }

    fn checks(shares: Vec<ShareInfo>, tailnet: bool) -> Vec<Check> {
        let configured = shares.iter().map(|s| s.site.clone()).collect();
        let facts = ShareFacts { shares, configured, tailnet_present: tailnet, logs_dir: "/r/logs".into() };
        share_checks(&facts, time::OffsetDateTime::now_utc())
    }

    fn find<'a>(checks: &'a [Check], id: &str) -> &'a Check {
        checks.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("no {id} in {checks:?}"))
    }

    #[test]
    fn share_checks_say_what_to_do() {
        let c = checks(vec![share(ShareState::NeedsLogin)], true);
        let login = find(&c, "share:blog");
        assert_eq!(login.status, CheckStatus::Warn);
        assert_eq!(login.hint.as_deref(), Some("yard share blog"));
        assert_eq!(find(&c, "share-binary").status, CheckStatus::Ok);

        let c = checks(vec![share(ShareState::NeedsApproval)], true);
        let approval = find(&c, "share:blog");
        assert_eq!(approval.status, CheckStatus::Warn);
        assert!(
            approval.message.contains("admin console")
                || approval.hint.as_deref().unwrap_or("").contains("admin console")
        );

        let c = checks(vec![running("blog-k7m2q9.tailnet.example", 10)], true);
        let soon = find(&c, "share:blog");
        assert_eq!(soon.status, CheckStatus::Warn, "{soon:?}");
        assert!(
            soon.message.contains("sign") || soon.hint.as_deref().unwrap_or("").contains("sign"),
            "{soon:?}"
        );

        assert!(soon.message.contains("expires on"), "{soon:?}");

        let c = checks(vec![running("blog-k7m2q9.tailnet.example", -2)], true);
        let past = find(&c, "share:blog");
        assert_eq!(past.status, CheckStatus::Warn, "{past:?}");
        assert!(past.message.contains("expired on"), "a key already past its expiry: {past:?}");
        assert!(!past.message.contains("will need"), "{past:?}");

        let c = checks(vec![running("blog-k7m2q9.tailnet.example", 30)], true);
        let fine = find(&c, "share:blog");
        assert_eq!(fine.status, CheckStatus::Ok, "{fine:?}");
        assert!(fine.message.contains("on your tailnet only"), "{fine:?}");

        let c = checks(vec![running("blog-k7m2q9-1.tailnet.example", 30)], true);
        let renamed = find(&c, "share:blog");
        assert_eq!(renamed.status, CheckStatus::Ok, "{renamed:?}");
        assert!(renamed.message.contains("blog-k7m2q9-1"), "{renamed:?}");

        let failed = ShareInfo {
            last_error: Some("listening on 443 failed: enable HTTPS".into()),
            ..share(ShareState::Failed)
        };
        let c = checks(vec![failed], true);
        assert_eq!(find(&c, "share:blog").status, CheckStatus::Fail);

        let c = checks(vec![share(ShareState::NeedsLogin)], false);
        let binary = find(&c, "share-binary");
        assert_eq!(binary.status, CheckStatus::Fail);
        assert!(binary.message.contains("yard-tailnet"), "{binary:?}");

        assert!(checks(vec![], true).is_empty(), "no shares, no share checks");
        assert!(checks(vec![], false).is_empty());
    }

    #[test]
    fn no_share_check_says_tunnel_or_public() {
        for state in [ShareState::Running, ShareState::NeedsLogin, ShareState::Stopped, ShareState::Starting]
        {
            let s = if state == ShareState::Running {
                running("blog-k7m2q9.t.example", 60)
            } else {
                share(state)
            };
            for c in checks(vec![s], true) {
                let text = format!("{} {}", c.message, c.hint.unwrap_or_default()).to_lowercase();
                assert!(!text.contains("tunnel") && !text.contains("public"), "{text}");
            }
        }
    }
}
