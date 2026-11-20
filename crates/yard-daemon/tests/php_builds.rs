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
