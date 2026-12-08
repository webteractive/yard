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
async fn a_failed_save_still_shows_the_sign_in_link() {
    // The status is recorded before the node state is saved: a Keychain that will not take the
    // state (here locked; for real, a dialog nobody answers) must not hide the link.
    let (d, fake) = share_daemon("").await;
    std::fs::write(fake.join("login-needed"), "https://login.tailscale.com/a/1f2e").unwrap();
    std::fs::write(d.fx.security.parent().unwrap().join("fake-keychain-locked"), "").unwrap();
    let d = d.start().await;
    let waiting = share_where(&d, |s| s["state"] == "needs_login" && !s["last_error"].is_null()).await;
    assert_eq!(waiting["login_url"], "https://login.tailscale.com/a/1f2e");
    assert!(waiting["last_error"].as_str().unwrap().contains("Keychain"), "{waiting}");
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
async fn a_slow_share_does_not_hold_up_another() {
    // blog's device takes 6 s to start; shop's, asked after it, must not wait for it.
    const SHOP: &str = "brave-otter-p3x8z1";
    let (d, fake) = share_daemon("").await;
    d.project("shop");
    let text = std::fs::read_to_string(d.fx.paths.sites_toml()).unwrap();
    std::fs::write(d.fx.paths.sites_toml(), format!("{text}\n[sites.shop.share]\ndevice = \"{SHOP}\"\n"))
        .unwrap();
    std::fs::write(fake.join(format!("init-delay-{DEVICE}")), "6000").unwrap();
    let d = d.start().await;
    let started = Instant::now();
    let mut c = d.client().await;
    let state = |list: &Value, site: &str| {
        list.as_array().unwrap().iter().find(|s| s["site"] == site).map(|s| s["state"].clone())
    };
    loop {
        let list = c.call("shares.list", Value::Null).await.unwrap();
        if state(&list, "shop") == Some(json!("running")) {
            assert_ne!(state(&list, "blog"), Some(json!("running")), "blog is still starting: {list}");
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(4), "shop waited for blog: {list}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    share_where(&d, |s| s["state"] == "running").await;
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

// ---- shares.add, shares.remove, unlink (Task 8) ----

/// A started daemon with the fake `yard-tailnet` and `blog` linked, not shared.
async fn unshared_daemon() -> (Daemon, PathBuf) {
    let mut d = prepared("").await;
    let bin = d.fx.add_tailnet();
    d.opts.tailnet = Some(bin.clone());
    let ports = std::fs::read_to_string(d.fx.paths.ports_toml()).unwrap();
    std::fs::write(d.fx.paths.ports_toml(), format!("{}{ports}", auto_range())).unwrap();
    d.project("blog");
    (d.start().await, bin.parent().unwrap().to_path_buf())
}

fn sites_toml(d: &Daemon) -> String {
    std::fs::read_to_string(d.fx.paths.sites_toml()).unwrap()
}

fn device_in_file(d: &Daemon) -> Option<String> {
    let cfg = yard_core::config::load_sites(&d.fx.paths).unwrap();
    cfg.sites.get("blog")?.share.as_ref().map(|s| s.device().to_string())
}

async fn add(d: &Daemon, params: Value) -> Result<Value, yard_proto::YardError> {
    d.client().await.call("shares.add", params).await
}

async fn remove(d: &Daemon, params: Value) -> (Vec<String>, Option<yard_proto::YardError>, Value) {
    let mut c = d.client().await;
    run_job_result(&mut c, "shares.remove", params).await
}

#[tokio::test]
async fn add_writes_a_generated_device_and_returns_info() {
    let (d, _) = unshared_daemon().await;
    let info = add(&d, json!({"site": "blog"})).await.unwrap();
    let device = info["device"].as_str().unwrap().to_string();
    let parts: Vec<&str> = device.split('-').collect();
    assert_eq!(parts.len(), 3, "{device}");
    assert_eq!(parts[2].len(), 6, "{device}");
    assert_eq!(device_in_file(&d).as_deref(), Some(device.as_str()));
    assert!(["starting", "needs_login", "running"].contains(&info["state"].as_str().unwrap()), "{info}");
    assert_eq!(info["unit"], "share-blog");
    share_where(&d, |s| s["state"] == "running").await;
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn add_with_name_uses_the_prefix() {
    let (d, _) = unshared_daemon().await;
    let info = add(&d, json!({"site": "blog", "name": "blog"})).await.unwrap();
    let device = info["device"].as_str().unwrap();
    assert!(device.starts_with("blog-") && device.len() == "blog-".len() + 6, "{device}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn add_again_returns_the_same_share() {
    let (d, _) = unshared_daemon().await;
    let first = add(&d, json!({"site": "blog", "name": "blog"})).await.unwrap();
    let before = std::fs::metadata(d.fx.paths.sites_toml()).unwrap().modified().unwrap();
    let again = add(&d, json!({"site": "blog"})).await.unwrap();
    let same_name = add(&d, json!({"site": "blog", "name": "blog"})).await.unwrap();
    assert_eq!(first["device"], again["device"]);
    assert_eq!(first["device"], same_name["device"]);
    assert_eq!(std::fs::metadata(d.fx.paths.sites_toml()).unwrap().modified().unwrap(), before, "no rewrite");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn add_with_another_name_is_refused() {
    let (d, _) = unshared_daemon().await;
    add(&d, json!({"site": "blog", "name": "blog"})).await.unwrap();
    let e = add(&d, json!({"site": "blog", "name": "shop"})).await.unwrap_err();
    assert_eq!(e.code, yard_proto::ErrorCode::InvalidArgument);
    assert_eq!(e.hint.as_deref(), Some("yard unshare blog"));
    assert!(device_in_file(&d).unwrap().starts_with("blog-"));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn add_a_bad_name_is_refused() {
    let (d, _) = unshared_daemon().await;
    for name in ["Bad_Name", "-x", &"a".repeat(57)] {
        let e = add(&d, json!({"site": "blog", "name": name})).await.unwrap_err();
        assert_eq!(e.code, yard_proto::ErrorCode::InvalidArgument, "{name}");
        assert!(e.message.contains("lowercase letters, digits and -"), "{}", e.message);
    }
    assert_eq!(device_in_file(&d), None);
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn add_an_unknown_site_is_not_found() {
    let (d, _) = unshared_daemon().await;
    let e = add(&d, json!({"site": "nope"})).await.unwrap_err();
    assert_eq!(e.code, yard_proto::ErrorCode::SiteNotFound);
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn add_without_yard_tailnet_is_tailnet_missing() {
    let mut d = prepared("").await;
    d.opts.tailnet = Some(d.fx.root.path().join("nowhere/yard-tailnet"));
    d.project("blog");
    let d = d.start().await;
    let e = add(&d, json!({"site": "blog"})).await.unwrap_err();
    assert_eq!(e.code, yard_proto::ErrorCode::TailnetMissing);
    assert_eq!(device_in_file(&d), None);
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn add_restarts_a_kept_device() {
    let (d, _) = share_daemon("stopped = true\n").await;
    let d = d.start().await;
    share_where(&d, |s| s["state"] == "stopped").await;
    let info = add(&d, json!({"site": "blog"})).await.unwrap();
    assert_eq!(info["device"], DEVICE);
    assert!(!sites_toml(&d).contains("stopped"), "{}", sites_toml(&d));
    share_where(&d, |s| s["state"] == "running").await;
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn remove_logs_out_and_forgets() {
    let (d, fake) = share_daemon("").await;
    let d = d.start().await;
    share_where(&d, |s| s["state"] == "running").await;
    assert!(support::wait_until(|| item(&d).is_some(), Duration::from_secs(5)).await);
    let (lines, error, result) = remove(&d, json!({"site": "blog"})).await;
    assert_eq!(error, None, "{lines:?}");
    assert_eq!(result, json!({"site": "blog", "logged_out": true, "left_in_console": false}));
    assert!(log(&fake).contains("logout "), "{}", log(&fake));
    assert_eq!(device_in_file(&d), None);
    assert!(!sites_toml(&d).contains("share"), "{}", sites_toml(&d));
    assert_eq!(item(&d), None, "the Keychain item is gone");
    assert!(!d.fx.paths.tailnet_dir("blog").exists());
    assert!(lines.iter().any(|l| l.contains(DEVICE)), "{lines:?}");
    assert!(lines.iter().all(|l| !l.contains("://")), "no link in a job line: {lines:?}");
    assert!(entries(&d).is_empty());
    let mut c = d.client().await;
    assert_eq!(c.call("shares.list", Value::Null).await.unwrap(), json!([]));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn remove_keep_device_keeps_name_and_key() {
    let (d, fake) = share_daemon("").await;
    let d = d.start().await;
    share_where(&d, |s| s["state"] == "running").await;
    assert!(support::wait_until(|| item(&d).is_some(), Duration::from_secs(5)).await);
    let (lines, error, result) = remove(&d, json!({"site": "blog", "keep_device": true})).await;
    assert_eq!(error, None, "{lines:?}");
    assert_eq!(result["logged_out"], false);
    assert!(!log(&fake).contains("logout "));
    assert_eq!(device_in_file(&d).as_deref(), Some(DEVICE));
    assert!(sites_toml(&d).contains("stopped = true"), "{}", sites_toml(&d));
    assert!(item(&d).is_some());
    assert!(d.fx.paths.tailnet_dir("blog").exists());
    share_where(&d, |s| s["state"] == "stopped").await;
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn remove_while_the_unit_is_down_still_cleans_up() {
    let (d, fake) = share_daemon("").await;
    std::fs::write(fake.join("start-fails"), "").unwrap();
    let d = d.start().await;
    let (lines, error, result) = remove(&d, json!({"site": "blog"})).await;
    assert_eq!(error, None, "{lines:?}");
    assert_eq!(result["logged_out"], false);
    assert_eq!(result["left_in_console"], true);
    assert!(lines.iter().any(|l| l.contains("admin console")), "{lines:?}");
    assert_eq!(device_in_file(&d), None);
    assert!(!d.fx.paths.tailnet_dir("blog").exists());
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn remove_without_a_share_is_share_not_found() {
    let (d, _) = unshared_daemon().await;
    let e = d.client().await.call("shares.remove", json!({"site": "blog"})).await.unwrap_err();
    assert_eq!(e.code, yard_proto::ErrorCode::ShareNotFound);
    assert_eq!(e.hint.as_deref(), Some("yard share blog"));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn unlink_refuses_a_shared_site() {
    let (d, _) = share_daemon("").await;
    let d = d.start().await;
    let e = d.client().await.call("sites.unlink", json!({"name": "blog"})).await.unwrap_err();
    assert_eq!(e.code, yard_proto::ErrorCode::SiteShared);
    assert_eq!(e.hint.as_deref(), Some("yard unshare blog"));
    assert!(sites_toml(&d).contains("[sites.blog]"));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn site_detail_shows_the_share() {
    let (d, _) = share_daemon("").await;
    let d = d.start().await;
    share_where(&d, |s| s["state"] == "running").await;
    let detail = d.client().await.call("sites.info", json!({"site": "blog"})).await.unwrap();
    assert_eq!(detail["share"]["url"], format!("https://{DEVICE}.tailnet.example/"));
    assert_eq!(detail["share"]["state"], "running");
    assert_eq!(detail["tunnel"], Value::Null);
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn doctor_names_a_share_waiting_for_sign_in() {
    let (d, fake) = share_daemon("").await;
    std::fs::write(fake.join("login-needed"), "https://login.tailscale.com/a/1f2e").unwrap();
    let d = d.start().await;
    share_where(&d, |s| s["state"] == "needs_login").await;
    let report = d.client().await.call("doctor", json!({})).await.unwrap();
    let checks = report["checks"].as_array().unwrap();
    let share = checks.iter().find(|c| c["id"] == "share:blog").expect("a share check");
    assert_eq!(share["status"], "warn");
    assert_eq!(share["hint"], "yard share blog");
    assert!(!report.to_string().contains("1f2e"), "no sign-in link in doctor");
    let binary = checks.iter().find(|c| c["id"] == "share-binary").unwrap();
    assert_eq!(binary["status"], "ok");
    d.shutdown().await.unwrap();
}
