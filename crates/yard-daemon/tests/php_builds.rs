//! PHP builds (runtimes spec §10): brew's variants beside the plain build.

mod support;

use serde_json::{Value, json};
use support::daemon::{Client, Daemon, prepared, run_job};

fn brew_log(d: &Daemon) -> String {
    std::fs::read_to_string(d.fx.brew.path().join("fake-brew.log")).unwrap_or_default()
}

async fn site(c: &mut Client, name: &str) -> Value {
    let list = c.call("sites.list", Value::Null).await.unwrap();
    list.as_array().unwrap().iter().find(|s| s["name"] == name).cloned().unwrap_or_else(|| panic!("{list}"))
}

async fn unit_running(c: &mut Client, name: &str) -> bool {
    let status = c.call("status", Value::Null).await.unwrap();
    status["units"].as_array().unwrap().iter().any(|u| u["name"] == name && u["state"] == "running")
}

#[tokio::test]
async fn a_site_isolated_to_a_variant_gets_its_own_pool() {
    let d = prepared("").await;
    d.fx.add_php("8.4-zts");
    d.project("blog");
    d.project("threads");
    let d = d.start().await;
    let mut c = d.client().await;
    let s = c.call("sites.isolate", json!({"site": "threads", "php": "8.4-zts"})).await.unwrap();
    assert_eq!(s["php"], "8.4-zts", "{s}");
    let zts: yard_core::PhpBuild = "8.4-zts".parse().unwrap();
    assert!(
        support::wait_until(|| d.fx.paths.php_ini(&zts).is_file(), std::time::Duration::from_secs(5)).await,
        "no php/8.4-zts/php.ini"
    );
    assert!(unit_running(&mut c, "php-fpm-8.4").await);
    assert!(unit_running(&mut c, "php-fpm-8.4-zts").await);
    let conf = std::fs::read_to_string(d.fx.paths.nginx_site("threads")).unwrap();
    assert!(conf.contains("run/php-8.4-zts.sock"), "{conf}");
    let blog = std::fs::read_to_string(d.fx.paths.nginx_site("blog")).unwrap();
    assert!(blog.contains("run/php-8.4.sock"), "{blog}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn installing_a_variant_asks_brew_for_its_formula() {
    let d = prepared("").await.start().await;
    let mut c = d.client().await;
    let (lines, error) = run_job(&mut c, "php.install", json!({"php": "8.4-zts"})).await;
    assert_eq!(error, None, "{lines:?}");
    assert!(brew_log(&d).contains("install shivammathur/php/php@8.4-zts"), "{}", brew_log(&d));
    let list = c.call("php.list", Value::Null).await.unwrap();
    let names: Vec<&str> = list.as_array().unwrap().iter().map(|r| r["version"].as_str().unwrap()).collect();
    assert_eq!(names, ["8.4", "8.4-zts"], "{list}");
    let (lines, error) = run_job(&mut c, "php.uninstall", json!({"php": "8.4-zts"})).await;
    assert_eq!(error, None, "{lines:?}");
    assert!(brew_log(&d).contains("uninstall shivammathur/php/php@8.4-zts"), "{}", brew_log(&d));
    d.shutdown().await.unwrap();
}

/// Review Focus 1: a default naming a variant that is not installed puts sites on their setup
/// page with an installable need, and nothing falls back to the plain build.
#[tokio::test]
async fn a_default_variant_that_is_not_installed_is_a_need() {
    let d = prepared("").await;
    std::fs::write(d.fx.paths.yard_toml(), "default_php = \"8.4-zts\"\n").unwrap();
    d.project("blog");
    let d = d.start().await;
    let mut c = d.client().await;
    let s = site(&mut c, "blog").await;
    assert_eq!(s["php"], "8.4-zts", "{s}");
    assert_eq!(s["needs"], json!([{"kind": "php", "php": "8.4-zts"}]), "{s}");
    let page = std::fs::read_to_string(d.fx.paths.nginx_setup_page("blog")).unwrap();
    assert!(page.contains("yard php install 8.4-zts"), "{page}");
    d.shutdown().await.unwrap();
}

// ---- path builds: a prefix the user compiled (runtimes spec §10.3) ----

/// A prefix whose `sbin/php-fpm` and `bin/phpize` are the fake, `bin/php` a script, and
/// `bin/php-config` a script saying `full` for `--version` and `ini_dir` for `--ini-dir`.
fn user_build(d: &Daemon, full: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let prefix = d.fx.root.path().join("builds/8.4-asan");
    let ini_dir = d.fx.root.path().join("builds/8.4-asan-conf.d");
    std::fs::create_dir_all(prefix.join("sbin")).unwrap();
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    std::fs::create_dir_all(&ini_dir).unwrap();
    for bin in ["sbin/php-fpm", "bin/phpize"] {
        let _ = std::fs::remove_file(prefix.join(bin));
        std::os::unix::fs::symlink(&d.fx.fake, prefix.join(bin)).unwrap();
    }
    write_script(&prefix.join("bin/php"), "echo php");
    php_config(&prefix, full, &ini_dir);
    (prefix, ini_dir)
}

fn write_script(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn php_config(prefix: &std::path::Path, full: &str, ini_dir: &std::path::Path) {
    let body =
        format!("case \"$1\" in --version) echo {full};; --ini-dir) echo {};; esac", ini_dir.display());
    write_script(&prefix.join("bin/php-config"), &body);
}

fn build_file(d: &Daemon, prefix: &std::path::Path) {
    let dir = d.fx.paths.php_build_files_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        "schema = 1\nname = \"8.4-asan\"\ndescription = \"8.4 with ASan\"\n[source]\nkind = \"path\"\nprefix = \"{}\"\n",
        prefix.display()
    );
    std::fs::write(dir.join("8.4-asan.toml"), text).unwrap();
}

async fn installed_builds(c: &mut Client) -> Vec<String> {
    let list = c.call("php.list", Value::Null).await.unwrap();
    list.as_array()
        .unwrap()
        .iter()
        .filter(|r| r["installed"] == true)
        .map(|r| r["version"].as_str().unwrap().to_string())
        .collect()
}

async fn wait_for(c: &mut Client, want: impl Fn(&[String]) -> bool) -> Vec<String> {
    for _ in 0..100 {
        let now = installed_builds(c).await;
        if want(&now) {
            return now;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    installed_builds(c).await
}

#[tokio::test]
async fn a_path_build_serves_and_is_recorded() {
    let d = prepared("").await;
    let (prefix, ini_dir) = user_build(&d, "8.4.3");
    std::fs::write(ini_dir.join("ext-x.ini"), "extension=x.so\n").unwrap();
    build_file(&d, &prefix);
    d.project("asan");
    let d = d.start().await;
    let mut c = d.client().await;
    let got = wait_for(&mut c, |b| b.iter().any(|n| n == "8.4-asan")).await;
    assert!(got.iter().any(|n| n == "8.4-asan"), "{got:?}");
    c.call("sites.isolate", json!({"site": "asan", "php": "8.4-asan"})).await.unwrap();
    assert!(unit_running(&mut c, "php-fpm-8.4-asan").await);
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(d.fx.paths.php_builds_state()).unwrap()).unwrap();
    assert_eq!(state["8.4-asan"]["full"], "8.4.3", "{state}");
    assert_eq!(state["8.4-asan"]["error"], Value::Null, "{state}");
    let asan: yard_core::PhpBuild = "8.4-asan".parse().unwrap();
    let mirrored = d.fx.paths.php_conf_d(&asan).join("10-build-ext-x.ini");
    assert!(std::fs::read_to_string(&mirrored).unwrap().contains("extension=x.so"), "{}", mirrored.display());
    d.shutdown().await.unwrap();
}

/// Review Focus 3: a prefix rebuilt as another line stops counting: no pool, a manual need.
#[tokio::test]
async fn a_rebuilt_path_build_of_another_line_stops_counting() {
    let d = prepared("").await;
    let (prefix, ini_dir) = user_build(&d, "8.4.3");
    build_file(&d, &prefix);
    d.project("asan");
    let d = d.start().await;
    let mut c = d.client().await;
    wait_for(&mut c, |b| b.iter().any(|n| n == "8.4-asan")).await;
    c.call("sites.isolate", json!({"site": "asan", "php": "8.4-asan"})).await.unwrap();
    assert!(unit_running(&mut c, "php-fpm-8.4-asan").await);
    php_config(&prefix, "8.3.14", &ini_dir);
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_script(&prefix.join("bin/php"), "echo rebuilt");
    let got = wait_for(&mut c, |b| !b.iter().any(|n| n == "8.4-asan")).await;
    assert!(!got.iter().any(|n| n == "8.4-asan"), "{got:?}");
    // The scan sees the new mtime and reconciles, which checks the prefix again.
    let state_file = d.fx.paths.php_builds_state();
    let recorded = || std::fs::read_to_string(&state_file).unwrap_or_default().contains("8.3.14");
    assert!(support::wait_until(recorded, std::time::Duration::from_secs(5)).await, "never rechecked");
    let state: Value = serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
    let error = state["8.4-asan"]["error"].as_str().unwrap_or_default().to_string();
    assert!(error.contains("8.3.14") && error.contains("8.4"), "{state}");
    let mut s = site(&mut c, "asan").await;
    for _ in 0..100 {
        if s["needs"][0]["kind"] == "manual" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        s = site(&mut c, "asan").await;
    }
    assert_eq!(s["needs"][0]["kind"], "manual", "{s}");
    let mut stopped = false;
    for _ in 0..100 {
        if !unit_running(&mut c, "php-fpm-8.4-asan").await {
            stopped = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(stopped, "php-fpm-8.4-asan still runs");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn installing_a_path_build_checks_and_installs_nothing() {
    let d = prepared("").await;
    let (prefix, _) = user_build(&d, "8.4.3");
    let d = d.start().await;
    let mut c = d.client().await;
    let err = c.call("php.install", json!({"php": "8.4-asan"})).await.unwrap_err();
    assert_eq!(err.code, yard_proto::ErrorCode::PhpNotInstalled, "{err:?}");
    assert!(err.hint.as_deref().unwrap_or_default().ends_with("runtimes/php/8.4-asan.toml"), "{err:?}");
    build_file(&d, &prefix);
    let (lines, error) = run_job(&mut c, "php.install", json!({"php": "8.4-asan"})).await;
    assert_eq!(error, None, "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("PHP 8.4-asan is ready")), "{lines:?}");
    assert!(!brew_log(&d).contains("install"), "{}", brew_log(&d));
    assert!(installed_builds(&mut c).await.iter().any(|n| n == "8.4-asan"));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn uninstalling_a_path_build_is_refused() {
    let d = prepared("").await;
    let (prefix, _) = user_build(&d, "8.4.3");
    build_file(&d, &prefix);
    d.project("asan");
    let d = d.start().await;
    let mut c = d.client().await;
    wait_for(&mut c, |b| b.iter().any(|n| n == "8.4-asan")).await;
    c.call("sites.isolate", json!({"site": "asan", "php": "8.4-asan"})).await.unwrap();
    let err = c.call("php.uninstall", json!({"php": "8.4-asan"})).await.unwrap_err();
    assert_eq!(err.code, yard_proto::ErrorCode::PhpInUse, "{err:?}");
    c.call("sites.isolate", json!({"site": "asan"})).await.unwrap();
    let err = c.call("php.uninstall", json!({"php": "8.4-asan"})).await.unwrap_err();
    assert_eq!(err.code, yard_proto::ErrorCode::InvalidArgument, "{err:?}");
    assert!(err.message.contains("Yard installed nothing for 8.4-asan"), "{err:?}");
    assert!(err.hint.as_deref().unwrap_or_default().contains("8.4-asan.toml"), "{err:?}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn php_list_shows_builds_and_offers_variants() {
    let d = prepared("").await;
    d.fx.add_php("8.4-zts");
    let d = d.start().await;
    let mut c = d.client().await;
    let list = c.call("php.list", json!({"available": true})).await.unwrap();
    let row = |v: &str| list.as_array().unwrap().iter().find(|r| r["version"] == v).cloned().unwrap();
    assert_eq!(row("8.4")["kind"], "brew", "{list}");
    assert_eq!(row("8.4-zts")["kind"], "variant", "{list}");
    assert_eq!(row("8.4")["variants"], json!(["8.4-debug", "8.4-debug-zts"]), "{list}");
    assert_eq!(row("7.0")["variants"], json!(["7.0-zts", "7.0-debug", "7.0-debug-zts"]), "{list}");
    assert!(row("8.4-zts").get("variants").is_none(), "{list}");
    let plain = c.call("php.list", Value::Null).await.unwrap();
    assert!(plain.as_array().unwrap().iter().all(|r| r.get("variants").is_none()), "{plain}");
    d.shutdown().await.unwrap();
}

/// A check that failed is tried again once php-config changes, though bin/php does not: the
/// fix a user makes for "php-config says 8.3" is to php-config.
#[tokio::test]
async fn a_failed_check_is_retried_once_php_config_changes() {
    let d = prepared("").await;
    let (prefix, ini_dir) = user_build(&d, "8.3.14");
    build_file(&d, &prefix);
    let d = d.start().await;
    let mut c = d.client().await;
    let state_file = d.fx.paths.php_builds_state();
    let failed = || std::fs::read_to_string(&state_file).unwrap_or_default().contains("8.3.14");
    assert!(support::wait_until(failed, std::time::Duration::from_secs(5)).await, "never checked");
    std::thread::sleep(std::time::Duration::from_millis(20));
    php_config(&prefix, "8.4.3", &ini_dir);
    let got = wait_for(&mut c, |b| b.iter().any(|n| n == "8.4-asan")).await;
    assert!(got.iter().any(|n| n == "8.4-asan"), "{got:?}");
    d.shutdown().await.unwrap();
}
