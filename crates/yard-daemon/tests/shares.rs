//! Shares in yardd (sharing spec §6): the unit, its listener and ports, the node key in the
//! Keychain, the state yardd keeps, and orphans. The fake `yard-tailnet` speaks the control
//! protocol with no network.

mod support;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use support::auto_range;
use support::daemon::{Daemon, prepared, run_job_result};
use yard_core::config::TomlFile;
use yard_core::ports::Registry;

const DEVICE: &str = "awesome-squid-k7m2q9";

/// A daemon with the fake `yard-tailnet`, `blog` linked, its `auto` ports from a range of its
/// own, and `[sites.blog.share]` written by hand. Returns the fake's directory too.
async fn share_daemon(extra: &str) -> (Daemon, PathBuf) {
    let mut d = prepared("").await;
    let bin = d.fx.add_tailnet();
    d.opts.tailnet = Some(bin.clone());
    let ports = std::fs::read_to_string(d.fx.paths.ports_toml()).unwrap();
    std::fs::write(d.fx.paths.ports_toml(), format!("{}{ports}", auto_range())).unwrap();
    d.project("blog");
    write_share(&d, extra);
    (d, bin.parent().unwrap().to_path_buf())
}

fn write_share(d: &Daemon, extra: &str) {
    let text = std::fs::read_to_string(d.fx.paths.sites_toml()).unwrap();
    std::fs::write(
        d.fx.paths.sites_toml(),
        format!("{text}\n[sites.blog.share]\ndevice = \"{DEVICE}\"\n{extra}"),
    )
    .unwrap();
}

fn entries(d: &Daemon) -> Vec<(String, u16)> {
    let registry = Registry::load(&d.fx.paths).unwrap();
    registry.entries.into_iter().filter(|(k, _)| k.contains("share-")).map(|(k, e)| (k, e.port)).collect()
}

/// `blog`'s entry in `shares.list` once `done` holds for it.
async fn share_where(d: &Daemon, done: impl Fn(&Value) -> bool) -> Value {
    let mut c = d.client().await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let list = c.call("shares.list", Value::Null).await.unwrap();
        let blog = list.as_array().unwrap().iter().find(|s| s["site"] == "blog").cloned();
        if let Some(s) = blog.clone().filter(|s| done(s)) {
            return s;
        }
        assert!(Instant::now() < deadline, "blog's share: timed out; last seen {blog:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn unit(d: &Daemon, name: &str) -> Option<Value> {
    let mut c = d.client().await;
    let units = c.call("status", Value::Null).await.unwrap()["units"].clone();
    units.as_array().unwrap().iter().find(|u| u["name"] == name).cloned()
}

fn log(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("tailnet.log")).unwrap_or_default()
}

fn keychain(d: &Daemon) -> Value {
    let file = d.fx.security.parent().unwrap().join("keychain.json");
    std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}))
}

fn item(d: &Daemon) -> Option<String> {
    keychain(d)["dev.more.yard.tailnet/blog"].as_str().map(|v| {
        use base64::Engine;
        String::from_utf8(base64::engine::general_purpose::STANDARD.decode(v).unwrap()).unwrap()
    })
}

#[tokio::test]
async fn a_share_starts_its_unit_and_listener() {
    let (d, _) = share_daemon("").await;
    let d = d.start().await;
    let running = share_where(&d, |s| s["state"] == "running").await;
    assert_eq!(running["unit"], "share-blog");
    assert_eq!(running["device"], DEVICE);
    let conf = std::fs::read_to_string(d.fx.paths.nginx_site("blog")).unwrap();
    let port = running["port"].as_u64().unwrap();
    assert!(conf.contains(&format!("listen 127.0.0.1:{port} proxy_protocol;")), "{conf}");
    let names: Vec<String> = entries(&d).into_iter().map(|(k, _)| k).collect();
    assert_eq!(names, ["nginx-share-blog", "share-blog"]);
    let registry = Registry::load(&d.fx.paths).unwrap();
    assert!(
        registry
            .entries
            .values()
            .all(|e| e.mode == yard_proto::PortMode::Auto || e.mode == yard_proto::PortMode::Pinned)
    );
    assert_eq!(registry.entries["share-blog"].mode, yard_proto::PortMode::Auto);
    let dir = d.fx.paths.tailnet_dir("blog");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn needs_login_then_running() {
    let (d, fake) = share_daemon("").await;
    std::fs::write(fake.join("login-needed"), "https://login.tailscale.com/a/1f2e").unwrap();
    let d = d.start().await;
    let waiting = share_where(&d, |s| s["state"] == "needs_login").await;
    assert_eq!(waiting["login_url"], "https://login.tailscale.com/a/1f2e");
    assert_eq!(waiting["url"], Value::Null);
    std::fs::remove_file(fake.join("login-needed")).unwrap();
    let running = share_where(&d, |s| s["state"] == "running").await;
    assert_eq!(running["url"], format!("https://{DEVICE}.tailnet.example/"));
    assert_eq!(running["dns_name"], format!("{DEVICE}.tailnet.example"));
    assert_eq!(running["login_url"], Value::Null);
    assert_eq!(running["key_expiry"], "2027-06-01T00:00:00Z");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_login_url_off_tailscale_is_dropped() {
    let (d, fake) = share_daemon("").await;
    std::fs::write(fake.join("login-needed"), "https://evil.example/a/1f2e").unwrap();
    let d = d.start().await;
    let waiting = share_where(&d, |s| s["state"] == "needs_login").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let waiting2 = share_where(&d, |s| s["state"] == "needs_login").await;
    assert_eq!(waiting["login_url"], Value::Null);
    assert_eq!(waiting2["login_url"], Value::Null);
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_persisted_blob_reaches_the_keychain() {
    let (d, fake) = share_daemon("").await;
    let d = d.start().await;
    share_where(&d, |s| s["state"] == "running").await;
    assert!(support::wait_until(|| item(&d).is_some(), Duration::from_secs(5)).await, "{}", keychain(&d));
    assert_eq!(item(&d).as_deref(), Some(format!("node:{DEVICE}:1").as_str()));
    // The next persist replaces it, and the unit started from nothing saved.
    std::fs::write(fake.join("persist-now"), "").unwrap();
    let want = format!("node:{DEVICE}:2");
    assert!(support::wait_until(|| item(&d).as_deref() == Some(want.as_str()), Duration::from_secs(5)).await);
    assert!(log(&fake).contains("init "), "{}", log(&fake));
    assert!(log(&fake).lines().any(|l| l.starts_with("init ") && l.ends_with(" -")), "{}", log(&fake));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_restarted_unit_starts_from_the_saved_state_once() {
    let (d, fake) = share_daemon("").await;
    let mut d = d.start().await;
    share_where(&d, |s| s["state"] == "running").await;
    assert!(support::wait_until(|| item(&d).is_some(), Duration::from_secs(5)).await);
    d.stop().await.unwrap();
    let d = d.start().await;
    share_where(&d, |s| s["state"] == "running").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let inits: Vec<String> =
        log(&fake).lines().filter(|l| l.starts_with("init ")).map(str::to_string).collect();
    assert_eq!(inits.len(), 2, "one init per process: {inits:?}");
    assert!(inits[1].ends_with(&format!(" node:{DEVICE}:1")), "{inits:?}");
    let pids: std::collections::BTreeSet<&str> = inits.iter().map(|l| l.split(' ').nth(1).unwrap()).collect();
    assert_eq!(pids.len(), 2);
    d.shutdown().await.unwrap();
}

/// A fake `yard-tailnet` started outside yardd and left to launchd, as a killed yardd leaves
/// one, with its pid file. Returns its pid.
async fn orphan(d: &Daemon, bin: &Path) -> u32 {
    let control = d.fx.paths.share_socket("blog");
    let out = std::process::Command::new("/bin/sh")
        .args(["-c", "\"$0\" --site blog --device \"$1\" --origin 1 --udp-port 2 --dir \"$2\" --control \"$3\" >/dev/null 2>&1 & echo $!"])
        .arg(bin)
        .arg(DEVICE)
        .arg(d.fx.paths.tailnet_dir("blog"))
        .arg(&control)
        .output()
        .unwrap();
    let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
    assert!(
        support::wait_until(
            || support::ppid(pid) == 1 && std::os::unix::net::UnixStream::connect(&control).is_ok(),
            Duration::from_secs(5)
        )
        .await
    );
    std::fs::write(d.fx.paths.run_dir().join("share-blog.pid"), format!("{pid}\n")).unwrap();
    pid
}

fn ask(control: &Path, line: &str) -> Value {
    use std::io::{BufRead, BufReader, Write};
    let mut s = std::os::unix::net::UnixStream::connect(control).unwrap();
    s.write_all(format!("{line}\n").as_bytes()).unwrap();
    let mut answer = String::new();
    BufReader::new(s).read_line(&mut answer).unwrap();
    serde_json::from_str(&answer).unwrap()
}

#[tokio::test]
async fn orphaned_share_units_are_stopped() {
    let (d, _) = share_daemon("").await;
    let bin = d.opts.tailnet.clone().unwrap();
    let pid = orphan(&d, &bin).await;
    let d = d.start().await;
    // SAFETY: signal 0 only checks that the pid exists.
    assert!(support::wait_until(|| unsafe { libc::kill(pid as i32, 0) } != 0, Duration::from_secs(5)).await);
    let running = share_where(&d, |s| s["state"] == "running").await;
    assert_eq!(running["unit"], "share-blog");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_unsaved_persist_is_saved_after_a_restart() {
    // A killed yardd never saved what its unit reported last: the next yardd asks the orphan
    // before stopping it, so the device keeps its sign-in.
    let (d, fake) = share_daemon("").await;
    let bin = d.opts.tailnet.clone().unwrap();
    orphan(&d, &bin).await;
    let control = d.fx.paths.share_socket("blog");
    assert_eq!(ask(&control, r#"{"op":"init","state":null}"#)["reply"], "ok");
    assert_eq!(item(&d), None);
    let d = d.start().await;
    assert_eq!(
        item(&d).as_deref(),
        Some(format!("node:{DEVICE}:1").as_str()),
        "saved before the orphan stopped"
    );
    share_where(&d, |s| s["state"] == "running").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let inits: Vec<String> =
        log(&fake).lines().filter(|l| l.starts_with("init ")).map(str::to_string).collect();
    assert!(inits.last().unwrap().ends_with(&format!(" node:{DEVICE}:1")), "{inits:?}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn share_and_tunnel_live_side_by_side() {
    let (d, _) = share_daemon("").await;
    d.fx.add_cloudflared();
    let d = d.start().await;
    share_where(&d, |s| s["state"] == "running").await;
    let mut c = d.client().await;
    let (_, error, _) = run_job_result(&mut c, "tunnels.add", json!({"site": "blog"})).await;
    assert_eq!(error, None);
    let shared = entries(&d);
    let (_, error, _) = run_job_result(&mut c, "tunnels.remove", json!({"site": "blog"})).await;
    assert_eq!(error, None);
    assert_eq!(entries(&d), shared, "untunnel keeps the share's ports");
    assert_eq!(unit(&d, "share-blog").await.unwrap()["state"], "running");
    let conf = std::fs::read_to_string(d.fx.paths.nginx_site("blog")).unwrap();
    assert!(conf.contains("# Share listener") && !conf.contains("# Tunnel listener"), "{conf}");

    // And the reverse: the tunnel stays when the share goes.
    let (_, error, _) = run_job_result(&mut c, "tunnels.add", json!({"site": "blog"})).await;
    assert_eq!(error, None);
    let mut file = TomlFile::load(&d.fx.paths.sites_toml()).unwrap();
    file.remove(&["sites", "blog", "share"]);
    file.save().unwrap();
    assert!(
        support::wait_until(|| entries(&d).is_empty(), Duration::from_secs(5)).await,
        "{:?}",
        entries(&d)
    );
    let registry = Registry::load(&d.fx.paths).unwrap();
    assert!(
        registry.entries.contains_key("tunnel-blog") && registry.entries.contains_key("nginx-tunnel-blog")
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while unit(&d, "share-blog").await.is_some() {
        assert!(Instant::now() < deadline, "share-blog still runs");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_stopped_share_runs_no_unit() {
    let (d, _) = share_daemon("stopped = true\n").await;
    let d = d.start().await;
    let stopped = share_where(&d, |s| s["state"] == "stopped").await;
    assert_eq!(stopped["url"], Value::Null);
    assert!(unit(&d, "share-blog").await.is_none());
    assert_eq!(entries(&d).len(), 2, "a kept device keeps its ports");
    let conf = std::fs::read_to_string(d.fx.paths.nginx_site("blog")).unwrap();
    assert!(!conf.contains("# Share listener"), "{conf}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn shares_json_has_no_login_url() {
    let (d, fake) = share_daemon("").await;
    std::fs::write(fake.join("login-needed"), "https://login.tailscale.com/a/1f2e").unwrap();
    let d = d.start().await;
    share_where(&d, |s| s["state"] == "needs_login").await;
    let file = d.fx.paths.shares_state();
    assert!(support::wait_until(|| file.exists(), Duration::from_secs(5)).await);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("login.tailscale.com") && !text.contains("1f2e"), "{text}");
    let saved: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(saved["blog"]["state"], "needs_login");
    assert_eq!(saved["blog"]["device"], DEVICE);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_missing_yard_tailnet_is_a_warning_not_a_failed_reconcile() {
    let (mut d, _) = share_daemon("").await;
    d.opts.tailnet = Some(d.fx.root.path().join("nowhere/yard-tailnet"));
    let d = d.start().await;
    let mut c = d.client().await;
    let status = c.call("status", Value::Null).await.unwrap();
    assert_eq!(status["config_error"], Value::Null, "{status}");
    assert!(unit(&d, "share-blog").await.is_none());
    // Everything else still serves.
    assert!(d.fx.paths.nginx_site("blog").exists());
    d.shutdown().await.unwrap();
}
