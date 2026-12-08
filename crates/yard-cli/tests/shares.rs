//! `yard share`, `unshare` and `shares` (sharing spec §5, §7), and tunnels never saying share.

mod support;

use serde_json::{Value, json};
use support::{MockDaemon, stderr, stdout};
use yard_proto::{SiteInfo, SiteKind, SiteSource};

fn sites(path: &str) -> Value {
    json!([serde_json::to_value(SiteInfo {
        name: "blog".into(),
        host: "blog.yard".into(),
        url: "http://blog.yard:8080/".into(),
        source: SiteSource::Linked,
        kind: SiteKind::Php { path: path.into(), docroot: "public".into(), php: "8.4".into() },
        secure: false,
        project_file: None,
        project_file_kind: None,
        ignored_managed_file: None,
        needs: vec![],
        project_error: None,
        node: None,
        runtimes: vec![],
        php_source: None,
    })
    .unwrap()])
}

const DEVICE: &str = "awesome-squid-k7m2q9";
const LINK: &str = "https://login.tailscale.com/a/1f2e";

fn share(state: &str) -> Value {
    let running = state == "running";
    json!({
        "site": "blog", "device": DEVICE,
        "url": if running { json!(format!("https://{DEVICE}.tailnet.example/")) } else { Value::Null },
        "dns_name": if running { json!(format!("{DEVICE}.tailnet.example")) } else { Value::Null },
        "state": state,
        "login_url": if state == "needs_login" { json!(LINK) } else { Value::Null },
        "key_expiry": if running { json!("2027-06-01T00:00:00Z") } else { Value::Null },
        "unit": "share-blog", "port": 41000, "wg_port": 41001, "last_error": null,
    })
}

fn job(id: &str, lines: &[&str], result: Value) -> Vec<Value> {
    let mut events: Vec<Value> =
        lines.iter().map(|l| json!({"type": "job_progress", "job_id": id, "line": l})).collect();
    events.push(json!({"type": "job_finished", "job_id": id, "error": null, "result": result}));
    events
}

#[test]
fn share_prints_the_url_and_says_private() {
    let d = MockDaemon::start_sequenced(&[
        ("sites.list", vec![Ok(sites("/tmp/blog"))]),
        ("shares.list", vec![Ok(json!([])), Ok(json!([share("running")]))]),
        ("shares.add", vec![Ok(share("running"))]),
    ]);
    let out = d.yard().args(["share", "blog"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains(&format!("Shared blog → https://{DEVICE}.tailnet.example/")), "{text}");
    assert!(text.contains("On your tailnet only"), "{text}");
    assert!(!text.to_lowercase().contains("public"), "{text}");
    assert_eq!(d.params("shares.add"), [json!({"site": "blog", "name": null})]);
}

#[test]
fn share_prints_the_sign_in_link_and_waits() {
    let d = MockDaemon::start_sequenced(&[
        ("sites.list", vec![Ok(sites("/tmp/blog"))]),
        (
            "shares.list",
            vec![
                Ok(json!([])),
                Ok(json!([share("needs_login")])),
                Ok(json!([share("needs_login")])),
                Ok(json!([share("running")])),
            ],
        ),
        ("shares.add", vec![Ok(share("needs_login"))]),
    ]);
    let out = d.yard().args(["share", "blog"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert_eq!(text.matches(LINK).count(), 1, "the link once: {text}");
    let link_at = text.find(LINK).unwrap();
    let url_at = text.find(".example/").unwrap();
    assert!(link_at < url_at, "{text}");
}

#[test]
fn a_share_error_reaches_the_terminal_without_control_characters() {
    let mut waiting = share("needs_login");
    waiting["last_error"] = json!("INTERNAL: boom\u{1b}]52;c;aGk=\u{7}\r\nfake line");
    let d = MockDaemon::start_sequenced(&[
        ("sites.list", vec![Ok(sites("/tmp/blog"))]),
        ("shares.list", vec![Ok(json!([])), Ok(json!([waiting])), Ok(json!([share("running")]))]),
        ("shares.add", vec![Ok(share("needs_login"))]),
    ]);
    let out = d.yard().args(["share", "blog"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("note: INTERNAL: boom"), "{err}");
    assert!(!err.contains('\u{1b}') && !err.contains('\u{7}') && !err.contains('\r'), "{err:?}");
}

#[test]
fn a_failed_share_says_it_keeps_trying() {
    // yard-tailnet retries a failed listen and the supervisor restarts a failed unit, so a share
    // that fails now can run later with nothing done here.
    let mut failed = share("failed");
    failed["last_error"] = json!("listening on 443 failed: enable HTTPS in the admin console");
    let d = MockDaemon::start_sequenced(&[
        ("sites.list", vec![Ok(sites("/tmp/blog"))]),
        ("shares.list", vec![Ok(json!([])), Ok(json!([failed.clone()]))]),
        ("shares.add", vec![Ok(failed)]),
    ]);
    let out = d.yard().args(["share", "blog"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("listening on 443 failed"), "{err}");
    assert!(err.contains("keeps trying"), "{err}");
    assert!(err.contains("yard shares"), "{err}");
    assert!(err.contains("yard unshare blog"), "{err}");
}

#[test]
fn share_says_once_when_the_keychain_waits() {
    let mut waiting = share("needs_login");
    waiting["last_error"] = json!("INTERNAL: waiting for Keychain access: answer the macOS dialog");
    let d = MockDaemon::start_sequenced(&[
        ("sites.list", vec![Ok(sites("/tmp/blog"))]),
        (
            "shares.list",
            vec![
                Ok(json!([])),
                Ok(json!([waiting.clone()])),
                Ok(json!([waiting])),
                Ok(json!([share("running")])),
            ],
        ),
        ("shares.add", vec![Ok(share("needs_login"))]),
    ]);
    let out = d.yard().args(["share", "blog"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let err = stderr(&out);
    assert_eq!(err.matches("waiting for Keychain access").count(), 1, "said once: {err}");
    assert!(stdout(&out).contains("Shared blog"), "{}", stdout(&out));
}

#[test]
fn share_with_name_warns_once_that_it_is_public() {
    let d = MockDaemon::start_sequenced(&[
        ("sites.list", vec![Ok(sites("/tmp/blog"))]),
        ("shares.list", vec![Ok(json!([])), Ok(json!([share("running")]))]),
        ("shares.add", vec![Ok(share("running"))]),
    ]);
    let out = d.yard().args(["share", "blog", "--name", "blog"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let all = format!("{}{}", stdout(&out), stderr(&out));
    assert!(all.contains("crt.sh"), "{all}");
    assert_eq!(d.params("shares.add"), [json!({"site": "blog", "name": "blog"})]);

    // Again, on the same share: nothing new is published, so nothing is said.
    let d = MockDaemon::start_sequenced(&[
        ("sites.list", vec![Ok(sites("/tmp/blog"))]),
        ("shares.list", vec![Ok(json!([share("running")]))]),
        ("shares.add", vec![Ok(share("running"))]),
    ]);
    let out = d.yard().args(["share", "blog", "--name", "blog"]).output().unwrap();
    let all = format!("{}{}", stdout(&out), stderr(&out));
    assert!(!all.contains("crt.sh"), "{all}");
}

#[test]
fn share_a_bad_name_is_a_usage_error() {
    let d = MockDaemon::start(&[]);
    let out = d.yard().args(["share", "blog", "--name", "Bad_Name"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("lowercase letters, digits and -"), "{}", stderr(&out));
    assert!(d.methods().iter().all(|m| m != "shares.add"), "{:?}", d.methods());
}

#[test]
fn share_json_is_the_share_info() {
    let d = MockDaemon::start_sequenced(&[
        ("sites.list", vec![Ok(sites("/tmp/blog"))]),
        ("shares.list", vec![Ok(json!([]))]),
        ("shares.add", vec![Ok(share("needs_login"))]),
    ]);
    let out = d.yard().args(["share", "blog", "--json"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let printed: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(printed, share("needs_login"));
}

#[test]
fn shares_lists_url_state_and_expiry() {
    let mut shop = share("needs_login");
    shop["site"] = json!("shop");
    shop["device"] = json!("brave-otter-x2b3c4");
    let d = MockDaemon::start(&[("shares.list", Ok(json!([share("running"), shop])))]);
    let out = d.yard().args(["shares"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.starts_with("SITE  URL"), "{text}");
    assert!(text.contains(&format!("https://{DEVICE}.tailnet.example/")), "{text}");
    assert!(text.contains("2027-06-01"), "{text}");
    assert!(text.contains("needs_login"), "{text}");
    assert!(text.contains(LINK), "a needs_login row shows its link: {text}");
    assert!(text.contains("on your tailnet only"), "{text}");
    assert!(text.ends_with("For agents and scripts: yard shares --json\n"), "{text}");

    let d = MockDaemon::start(&[("shares.list", Ok(json!([])))]);
    let out = d.yard().args(["shares"]).output().unwrap();
    assert!(
        stdout(&out).starts_with("No shares. Share a site on your tailnet with yard share"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn unshare_says_signed_out_or_left_in_console() {
    let d = MockDaemon::start_sequenced_with_events(
        &[
            ("subscribe", vec![Ok(json!(null))]),
            ("sites.list", vec![Ok(sites("/tmp/blog"))]),
            ("shares.list", vec![Ok(json!([share("running")]))]),
            ("shares.remove", vec![Ok(json!({"job_id": "share-remove-1"}))]),
        ],
        &[(
            "shares.remove",
            job(
                "share-remove-1",
                &["Signing awesome-squid-k7m2q9 out of your tailnet…"],
                json!({"site": "blog", "logged_out": true, "left_in_console": false}),
            ),
        )],
    );
    let out = d.yard().args(["unshare", "blog"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains(&format!("{DEVICE} is signed out")), "{}", stdout(&out));
    assert_eq!(d.params("shares.remove"), [json!({"site": "blog", "keep_device": false})]);

    let d = MockDaemon::start_sequenced_with_events(
        &[
            ("subscribe", vec![Ok(json!(null))]),
            ("sites.list", vec![Ok(sites("/tmp/blog"))]),
            ("shares.list", vec![Ok(json!([share("running")]))]),
            ("shares.remove", vec![Ok(json!({"job_id": "share-remove-1"}))]),
        ],
        &[(
            "shares.remove",
            job("share-remove-1", &[], json!({"site": "blog", "logged_out": false, "left_in_console": true})),
        )],
    );
    let out = d.yard().args(["unshare", "blog"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("admin console"), "{}", stdout(&out));
}

#[test]
fn unshare_keep_device_says_it_stays_signed_in() {
    let d = MockDaemon::start_sequenced_with_events(
        &[
            ("subscribe", vec![Ok(json!(null))]),
            ("sites.list", vec![Ok(sites("/tmp/blog"))]),
            ("shares.list", vec![Ok(json!([share("running")]))]),
            ("shares.remove", vec![Ok(json!({"job_id": "share-remove-1"}))]),
        ],
        &[(
            "shares.remove",
            job(
                "share-remove-1",
                &[],
                json!({"site": "blog", "logged_out": false, "left_in_console": false}),
            ),
        )],
    );
    let out = d.yard().args(["unshare", "blog", "--keep-device"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("stays signed in"), "{}", stdout(&out));
    assert_eq!(d.params("shares.remove")[0]["keep_device"], true);
}

#[test]
fn share_in_a_project_shares_that_site() {
    let project = tempfile::tempdir().unwrap();
    let path = project.path().canonicalize().unwrap();
    let d = MockDaemon::start_sequenced(&[
        ("sites.list", vec![Ok(sites(&path.display().to_string()))]),
        ("shares.list", vec![Ok(json!([])), Ok(json!([share("running")]))]),
        ("shares.add", vec![Ok(share("running"))]),
    ]);
    let out = d.yard().arg("share").current_dir(&path).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(d.params("shares.add")[0]["site"], "blog");
}

#[test]
fn no_tunnel_text_says_share() {
    // A tunnel is public and a share is private: no tunnel surface may call itself a share.
    let d = MockDaemon::start(&[("tunnels.list", Ok(json!([])))]);
    for args in [&["tunnel", "--help"][..], &["untunnel", "--help"], &["tunnels", "--help"], &["tunnels"]] {
        let out = d.yard().args(args).output().unwrap();
        let text = stdout(&out).to_lowercase();
        assert!(!text.contains("share"), "yard {args:?}: {text}");
    }
    let help = stdout(&d.yard().args(["tunnel", "--help"]).output().unwrap()).to_lowercase();
    assert!(help.contains("public"), "{help}");
    let source = include_str!("../src/commands/tunnels.rs").to_lowercase();
    for (i, line) in source.lines().enumerate() {
        assert!(!line.contains("share"), "src/commands/tunnels.rs:{}: {line}", i + 1);
    }
    let share_help = stdout(&d.yard().args(["share", "--help"]).output().unwrap());
    assert!(share_help.contains("tailnet"), "{share_help}");
    assert!(share_help.contains("access rules"), "{share_help}");
}

#[test]
fn info_shows_the_share_beside_the_tunnel() {
    let site = sites("/tmp/blog")[0].clone();
    let tunnel = json!({
        "site": "blog", "provider": "cloudflared", "kind": "quick",
        "url": "https://words.trycloudflare.com", "host": null, "tunnel": null,
        "state": "ready", "unit": "tunnel-blog", "origin_port": 41002, "metrics_port": 41003,
        "last_error": null,
    });
    let detail = json!({
        "site": site, "php_full": null, "sources": {}, "services": [],
        "tunnel": tunnel, "share": share("running"),
    });
    let d = MockDaemon::start(&[("sites.info", Ok(detail))]);
    let out = d.yard().args(["info", "blog"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    let tunnel_line = text.lines().find(|l| l.trim_start().starts_with("tunnel")).unwrap_or_default();
    let share_line = text.lines().find(|l| l.trim_start().starts_with("share")).unwrap_or_default();
    assert!(
        tunnel_line.contains("https://words.trycloudflare.com") && tunnel_line.contains("public"),
        "{text}"
    );
    assert!(share_line.contains(".example/") && share_line.contains("on your tailnet only"), "{text}");
}
