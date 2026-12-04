//! Runtime installs (runtimes spec §6, §9): Composer versions from an index and the recipe's
//! pinned versions, checked by SHA-256 and renamed into `installs/<key>/<version>/`. The
//! downloads are `file://` fixtures shaped like getcomposer.org.

mod support;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use support::daemon::{Client, prepared, run_job};
use yard_core::Paths;
use yard_core::runtimes::Origin;
use yard_core::runtimes::recipe::{RuntimeRecipe, parse_runtime_recipe};
use yard_core::runtimes::version::{RuntimeVersion, VersionSpec};
use yard_core::services::engines::LoadOptions;
use yard_daemon::events::EventBus;
use yard_daemon::jobs::{JobCtx, Jobs};
use yard_daemon::runtimes;
use yard_proto::{ErrorCode, Event, YardError};

const OPTS: LoadOptions = LoadOptions { allow_file_urls: true };
const INDEX: &str = include_str!("../../yard-core/src/runtimes/testdata/composer-versions.json");

struct Fixture {
    dir: tempfile::TempDir,
    site: PathBuf,
    paths: Paths,
    hashes: std::collections::BTreeMap<String, String>,
}

/// getcomposer.org's layout under a temp dir: `versions`, and per version `composer.phar`
/// and its `.sha256sum`.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("getcomposer");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("versions"), INDEX).unwrap();
    let mut hashes = std::collections::BTreeMap::new();
    for v in ["2.2.32", "2.11.2", "2.11.3"] {
        let d = site.join(v);
        std::fs::create_dir_all(&d).unwrap();
        let phar = format!("<?php echo 'Composer version {v}';\n");
        std::fs::write(d.join("composer.phar"), &phar).unwrap();
        let hash = yard_core::install::sha256_hex(phar.as_bytes());
        std::fs::write(d.join("composer.phar.sha256sum"), format!("{hash}  composer.phar\n")).unwrap();
        hashes.insert(v.to_string(), hash);
    }
    let paths = Paths::new(dir.path().join("root"));
    Fixture { dir, site, paths, hashes }
}

impl Drop for Fixture {
    /// Installs are read-only; let the temp dir go.
    fn drop(&mut self) {
        let _ = std::process::Command::new("/bin/chmod").args(["-R", "u+w"]).arg(self.dir.path()).status();
    }
}

/// The carried Composer recipe with its URLs pointing at the fixture.
fn recipe(f: &Fixture, index: &str) -> RuntimeRecipe {
    let (_, text) =
        yard_core::runtimes::carried::texts().into_iter().find(|(k, _)| *k == "composer").unwrap();
    let base = format!("file://{}", f.site.display());
    let text = text
        .replace("https://getcomposer.org/download", &base)
        .replace("https://getcomposer.org/versions", &format!("{base}/{index}"))
        .replace("241a3d13b7c6d35d970b1f69a000298b66943541302148a438a932f5dd44a9fc", &f.hashes["2.2.32"]);
    parse_runtime_recipe(&text, Path::new("composer.toml"), Origin::Carried, &OPTS).unwrap()
}

/// Runs `work` as a job and answers its progress lines and its error.
async fn job<F, Fut>(work: F) -> (Vec<String>, Option<YardError>)
where
    F: FnOnce(JobCtx) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), YardError>> + Send + 'static,
{
    let bus = EventBus::new();
    let mut events = bus.subscribe();
    let jobs = Jobs::new(bus.clone());
    let id = jobs.start("runtime-install", work).job_id;
    let mut lines = vec![];
    loop {
        match events.recv().await.unwrap() {
            Event::JobProgress { job_id, line } if job_id == id => lines.push(line),
            Event::JobFinished { job_id, error, .. } if job_id == id => return (lines, error),
            _ => {}
        }
    }
}

async fn install(f: &Fixture, r: &RuntimeRecipe, spec: &str) -> (Vec<String>, Option<YardError>) {
    let (paths, r, spec) = (f.paths.clone(), r.clone(), VersionSpec::parse(spec).unwrap());
    job(move |ctx| async move { runtimes::install(&ctx, &paths, &r, spec, &OPTS).await.map(|_| ()) }).await
}

fn children(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

#[tokio::test]
async fn installs_a_channel_from_the_index() {
    let f = fixture();
    let (lines, error) = install(&f, &recipe(&f, "versions"), "2.2").await;
    assert_eq!(error, None, "{lines:?}");
    let root = f.paths.install_root("composer", "2.2.32");
    assert!(root.join("composer.phar").is_file());
    let got = runtimes::installed(&f.paths, &recipe(&f, "versions"));
    assert_eq!(got.len(), 1);
    let record = got[0].record.as_ref().unwrap();
    assert_eq!(record.requires_php, None);
    assert_eq!(record.sha256, f.hashes["2.2.32"]);
    assert!(lines.iter().any(|l| l == "Installed Composer 2.2.32"), "{lines:?}");
}

/// Composer's self-update refuses a phar it cannot write, so a spelling the shim's refusal
/// misses still cannot replace Yard's checked file; uninstall can still remove it.
#[tokio::test]
async fn an_installed_version_is_read_only() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let r = recipe(&f, "versions");
    assert_eq!(install(&f, &r, "2.2").await.1, None);
    let root = f.paths.install_root("composer", "2.2.32");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&root.join("composer.phar")), 0o444);
    assert_eq!(mode(&root.join(".yard-install.toml")), 0o444);
    assert_eq!(mode(&root), 0o555);
    assert!(std::fs::write(root.join("composer.phar"), "x").is_err());
    let (paths, rr) = (f.paths.clone(), r.clone());
    let v = "2.2.32".parse().unwrap();
    let (_, error) = job(move |ctx| async move { runtimes::uninstall(&ctx, &paths, &rr, &v).await }).await;
    assert_eq!(error, None);
    assert!(!root.exists());
    assert_eq!(children(&f.paths.installs_dir().join("composer")), Vec::<String>::new());
}

#[tokio::test]
async fn installs_the_current_line_with_its_requirement() {
    let f = fixture();
    let (lines, error) = install(&f, &recipe(&f, "versions"), "2").await;
    assert_eq!(error, None, "{lines:?}");
    let got = runtimes::installed(&f.paths, &recipe(&f, "versions"));
    assert_eq!(got[0].version.to_string(), "2.11.2");
    let needs = got[0].record.as_ref().and_then(|r| r.requires_php.as_ref()).map(ToString::to_string);
    assert_eq!(needs.as_deref(), Some("7.2.5"));
    // An exact version the index does not list comes by the URL template.
    let (lines, error) = install(&f, &recipe(&f, "versions"), "2.11.3").await;
    assert_eq!(error, None, "{lines:?}");
    assert!(f.paths.install_root("composer", "2.11.3").join("composer.phar").is_file());
}

#[tokio::test]
async fn an_installed_version_is_not_fetched_again() {
    let f = fixture();
    let r = recipe(&f, "versions");
    assert_eq!(install(&f, &r, "2.2").await.1, None);
    std::fs::remove_file(f.site.join("2.2.32/composer.phar")).unwrap();
    let (lines, error) = install(&f, &r, "2.2").await;
    assert_eq!(error, None, "{lines:?}");
    assert!(lines.iter().any(|l| l == "Composer 2.2.32 is installed"), "{lines:?}");
}

#[tokio::test]
async fn a_bad_hash_leaves_nothing() {
    let f = fixture();
    std::fs::write(
        f.site.join("2.2.32/composer.phar.sha256sum"),
        format!("{}  composer.phar\n", "0".repeat(64)),
    )
    .unwrap();
    // 2.2.32 is pinned in the recipe, so its hash is the recipe's; 2.11.2's comes from the
    // .sha256sum, which this test garbles.
    std::fs::write(
        f.site.join("2.11.2/composer.phar.sha256sum"),
        format!("{}  composer.phar\n", "0".repeat(64)),
    )
    .unwrap();
    let (_, error) = install(&f, &recipe(&f, "versions"), "2").await;
    assert_eq!(error.unwrap().code, ErrorCode::DownloadHashMismatch);
    assert_eq!(children(&f.paths.installs_dir().join("composer")), Vec::<String>::new());
}

#[tokio::test]
async fn a_garbled_sha256sum_is_refused() {
    let f = fixture();
    std::fs::write(f.site.join("2.11.2/composer.phar.sha256sum"), "<html>not found</html>\n").unwrap();
    let (_, error) = install(&f, &recipe(&f, "versions"), "2").await;
    let error = error.unwrap();
    assert!(error.message.contains("2.11.2/composer.phar.sha256sum"), "{}", error.message);
    assert_eq!(children(&f.paths.installs_dir().join("composer")), Vec::<String>::new());
}

#[tokio::test]
async fn an_unreachable_index_falls_back_to_the_pinned_lts() {
    let f = fixture();
    let r = recipe(&f, "missing-index");
    let (lines, error) = install(&f, &r, "2.2").await;
    assert_eq!(error, None, "{lines:?}");
    assert!(f.paths.install_root("composer", "2.2.32").join("composer.phar").is_file());
    let (_, error) = install(&f, &r, "2").await;
    let error = error.unwrap();
    assert!(error.message.contains("missing-index"), "{}", error.message);
}

/// A download cancelled while curl waits on it (the phar is a FIFO nobody writes) ends the job
/// as JOB_CANCELLED and leaves no stage and no install.
#[tokio::test]
async fn a_cancelled_download_leaves_nothing() {
    let f = fixture();
    let phar = f.site.join("2.11.2/composer.phar");
    std::fs::remove_file(&phar).unwrap();
    assert!(std::process::Command::new("/usr/bin/mkfifo").arg(&phar).status().unwrap().success());
    let (paths, r, spec) = (f.paths.clone(), recipe(&f, "versions"), VersionSpec::parse("2").unwrap());
    let bus = EventBus::new();
    let mut events = bus.subscribe();
    let jobs = Jobs::new(bus.clone());
    let id = jobs
        .start("runtime-install", move |ctx| async move {
            runtimes::install(&ctx, &paths, &r, spec, &OPTS).await.map(|_| ())
        })
        .job_id;
    let error = loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
            .await
            .expect("the job finished")
            .unwrap();
        match event {
            Event::JobProgress { job_id, line } if job_id == id && line.starts_with("downloading") => {
                // Long enough for curl to be blocked opening the FIFO.
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                jobs.cancel(&id).unwrap();
            }
            Event::JobFinished { job_id, error, .. } if job_id == id => break error,
            _ => {}
        }
    };
    assert_eq!(error.unwrap().code, ErrorCode::JobCancelled);
    assert_eq!(children(&f.paths.installs_dir().join("composer")), Vec::<String>::new());
}

/// A captive portal answers the index URL with a page: as unreadable as no answer, so the
/// pinned LTS still installs, and the error for the rest says why.
#[tokio::test]
async fn an_index_that_is_not_json_falls_back_to_the_pinned_lts() {
    let f = fixture();
    std::fs::write(f.site.join("portal"), "<html><body>Sign in to the Wi-Fi</body></html>\n").unwrap();
    let r = recipe(&f, "portal");
    let (lines, error) = install(&f, &r, "2.2").await;
    assert_eq!(error, None, "{lines:?}");
    assert!(f.paths.install_root("composer", "2.2.32").join("composer.phar").is_file());
    let (_, error) = install(&f, &r, "2").await;
    let error = error.unwrap();
    assert_eq!(error.code, ErrorCode::JobFailed);
    assert!(error.message.contains("portal") && error.message.contains("not JSON"), "{}", error.message);
}

/// A Composer a published advisory covers (below 2.2.32, and 2.3.0 to 2.11.1) is never
/// installed, whoever asks: a cloned project's pin can name any exact version.
#[tokio::test]
async fn a_composer_with_a_known_flaw_is_refused_before_downloading() {
    let f = fixture();
    for v in ["2.0.0", "1.10.27", "2.2.23", "2.2.31", "2.5.8", "2.7.7", "2.10.0", "2.11.1"] {
        let (lines, error) = install(&f, &recipe(&f, "versions"), v).await;
        let error = error.unwrap_or_else(|| panic!("{v} was installed"));
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{v}");
        assert!(error.message.contains("GHSA-w6hj-6587-3jh5"), "{v}: {}", error.message);
        // The first fixed version of the flawed one's own line, which runs where it ran.
        let below_2_3 = v.parse::<RuntimeVersion>().unwrap() < "2.3.0".parse().unwrap();
        let fixed = if below_2_3 { "2.2.32" } else { "2.11.2" };
        assert_eq!(
            error.hint.as_deref(),
            Some(format!("yard runtime install composer {fixed}").as_str()),
            "{v}"
        );
        assert!(lines.iter().all(|l| !l.contains("downloading")), "{v}: {lines:?}");
        assert!(!f.paths.install_root("composer", v).exists(), "{v}");
    }
}

#[tokio::test]
async fn a_partial_minor_is_refused_before_downloading() {
    let f = fixture();
    let (lines, error) = install(&f, &recipe(&f, "versions"), "2.7").await;
    let error = error.unwrap();
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert!(error.message.contains("exact"), "{}", error.message);
    assert!(lines.iter().all(|l| !l.contains("downloading")), "{lines:?}");
}

#[tokio::test]
async fn uninstall_removes_only_that_version() {
    let f = fixture();
    let r = recipe(&f, "versions");
    assert_eq!(install(&f, &r, "2.2").await.1, None);
    assert_eq!(install(&f, &r, "2").await.1, None);
    let (paths, rr) = (f.paths.clone(), r.clone());
    let v = "2.2.32".parse().unwrap();
    let (_, error) = job(move |ctx| async move { runtimes::uninstall(&ctx, &paths, &rr, &v).await }).await;
    assert_eq!(error, None);
    assert_eq!(children(&f.paths.installs_dir().join("composer")), ["2.11.2"]);
    let (paths, rr) = (f.paths.clone(), r.clone());
    let v = "2.2.32".parse().unwrap();
    let (_, error) = job(move |ctx| async move { runtimes::uninstall(&ctx, &paths, &rr, &v).await }).await;
    assert_eq!(error.unwrap().code, ErrorCode::RuntimeMissing);
}

/// A Composer version as `runtime.install` leaves it, without a download.
fn put_composer(paths: &Paths, version: &str) {
    let root = paths.install_root("composer", version);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("composer.phar"), "<?php\n").unwrap();
    let v: yard_core::runtimes::version::RuntimeVersion = version.parse().unwrap();
    let record = yard_core::runtimes::select::InstallRecord {
        requires_php: (v >= "2.3.0".parse().unwrap()).then(|| "7.2.5".parse().unwrap()),
        version: v,
        url: format!("https://getcomposer.org/download/{version}/composer.phar"),
        sha256: "a".repeat(64),
        installed_at: "2026-11-19T00:00:00Z".into(),
    };
    std::fs::write(paths.install_record("composer", version), record.render()).unwrap();
}

fn write(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).unwrap();
}

async fn site(c: &mut Client, name: &str) -> Value {
    let list = c.call("sites.list", Value::Null).await.unwrap();
    list.as_array().unwrap().iter().find(|s| s["name"] == name).cloned().unwrap_or_else(|| panic!("{list}"))
}

fn composer_of(site: &Value) -> Value {
    site["runtimes"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["key"] == "composer"))
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test]
async fn runtimes_list_names_the_three_carried() {
    let d = prepared("").await.start().await;
    let mut c = d.client().await;
    let list = c.call("runtimes.list", Value::Null).await.unwrap();
    let keys: Vec<&str> =
        list["runtimes"].as_array().unwrap().iter().map(|r| r["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["composer", "node", "php"], "{list}");
    assert!(list["runtimes"].as_array().unwrap().iter().all(|r| r["origin"] == "carried"), "{list}");
    let php = &list["runtimes"][2];
    assert!(php["installed"].as_array().unwrap().iter().any(|v| v == "8.4"), "{list}");
    assert_eq!(list["errors"], json!([]));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_site_with_composer_json_shows_its_composer() {
    let d = prepared("").await;
    d.fx.add_php("7.1");
    let dir = d.project("shop");
    write(&dir, "composer.json", "{}");
    write(&dir, ".yard", "php = \"7.1\"\n\n[runtimes]\ncomposer = \"2.2.32\"\n");
    let d = d.start().await;
    let mut c = d.client().await;
    let composer = composer_of(&site(&mut c, "shop").await);
    assert_eq!(composer["spec"], "2.2.32", "{composer}");
    assert_eq!(composer["source"], "project_file", "{composer}");
    assert_eq!(composer["name"], "Composer", "{composer}");
    assert_eq!(composer["version"], Value::Null, "{composer}");
    put_composer(&d.fx.paths, "2.2.32");
    let composer = composer_of(&site(&mut c, "shop").await);
    assert_eq!(composer["version"], "2.2.32", "{composer}");
    let info = c.call("sites.info", json!({"site": "shop"})).await.unwrap();
    assert_eq!(composer_of(&info["site"])["version"], "2.2.32", "{info}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_site_without_composer_json_shows_none() {
    let d = prepared("").await;
    d.project("plain");
    let d = d.start().await;
    let mut c = d.client().await;
    let s = site(&mut c, "plain").await;
    assert!(s.get("runtimes").is_none(), "{s}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn use_writes_the_managed_file_and_unuse_removes_it() {
    let d = prepared("").await;
    let dir = d.project("shop");
    write(&dir, "composer.json", "{}");
    let managed = d.fx.paths.managed_project_file("shop");
    std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
    std::fs::write(&managed, format!("# mine\nproject = {:?}\n", dir.display().to_string())).unwrap();
    let d = d.start().await;
    let mut c = d.client().await;
    let s = c.call("runtime.use", json!({"key": "composer", "site": "shop", "spec": "2.2"})).await.unwrap();
    let composer = composer_of(&s);
    assert_eq!(
        (composer["spec"].as_str(), composer["source"].as_str()),
        (Some("2.2"), Some("managed_file")),
        "{s}"
    );
    let text = std::fs::read_to_string(&managed).unwrap();
    assert!(text.contains("[runtimes]\ncomposer = \"2.2\""), "{text}");
    assert!(text.starts_with("# mine\n"), "{text}");
    c.call("runtime.unuse", json!({"key": "composer", "site": "shop"})).await.unwrap();
    let text = std::fs::read_to_string(&managed).unwrap();
    assert!(!text.contains("runtimes"), "{text}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn use_is_refused_for_a_committed_yard() {
    let d = prepared("").await;
    let dir = d.project("shop");
    write(&dir, ".yard", "php = \"8.4\"\n");
    let d = d.start().await;
    let mut c = d.client().await;
    let e =
        c.call("runtime.use", json!({"key": "composer", "site": "shop", "spec": "2.2"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::SiteHasProjectFile);
    assert!(e.hint.unwrap().contains("[runtimes] composer = \"2.2\""));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn use_writes_sites_toml_without_a_managed_file() {
    let d = prepared("").await;
    let dir = d.project("shop");
    write(&dir, "composer.json", "{}");
    let d = d.start().await;
    let mut c = d.client().await;
    let s = c.call("runtime.use", json!({"key": "composer", "site": "shop", "spec": "2"})).await.unwrap();
    assert_eq!(composer_of(&s)["source"], "sites_toml", "{s}");
    let sites = yard_core::config::load_sites(&d.fx.paths).unwrap();
    assert_eq!(sites.sites["shop"].runtimes["composer"].to_string(), "2");
    c.call("runtime.unuse", json!({"key": "composer", "site": "shop"})).await.unwrap();
    let sites = yard_core::config::load_sites(&d.fx.paths).unwrap();
    assert!(sites.sites["shop"].runtimes.is_empty());
    let e = c.call("runtime.use", json!({"key": "bun", "site": "shop", "spec": "1"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::RuntimeUnknown);
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn default_writes_yard_toml_and_needs_an_installed_match() {
    let d = prepared("").await.start().await;
    let mut c = d.client().await;
    let e = c.call("runtime.default", json!({"key": "composer", "spec": "2.11.2"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::RuntimeMissing);
    let list = c.call("runtime.list", json!({"key": "composer"})).await.unwrap();
    assert_eq!(list["default"], "", "nothing written, as a 2.14 client reads it: {list}");
    put_composer(&d.fx.paths, "2.11.2");
    let set = c.call("runtime.default", json!({"key": "composer", "spec": "2.11.2"})).await.unwrap();
    assert_eq!(set, json!({"unfit": []}));
    let (yard, _) = yard_core::config::load_yard(&d.fx.paths).unwrap();
    assert_eq!(yard.runtime_defaults["composer"].to_string(), "2.11.2");
    let list = c.call("runtime.list", json!({"key": "composer"})).await.unwrap();
    assert_eq!(list["default"], "2.11.2", "{list}");
    assert_eq!(list["versions"][0]["version"], "2.11.2", "{list}");
    assert_eq!(list["versions"][0]["default"], true, "{list}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn uninstall_refuses_the_only_version_a_site_runs() {
    let d = prepared("").await;
    d.fx.add_php("7.1");
    let dir = d.project("shop");
    write(&dir, "composer.json", "{}");
    write(&dir, ".yard", "php = \"7.1\"\n\n[runtimes]\ncomposer = \"2.2.32\"\n");
    put_composer(&d.fx.paths, "2.2.32");
    put_composer(&d.fx.paths, "2.11.2");
    // The newest becomes the written default, so 2.11.2 is free to go.
    put_composer(&d.fx.paths, "2.12.0");
    let d = d.start().await;
    let mut c = d.client().await;
    let e = c.call("runtime.uninstall", json!({"key": "composer", "version": "2.2.32"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::RuntimeInUse);
    assert!(e.message.contains("shop"), "{}", e.message);
    let (_, error) =
        run_job(&mut c, "runtime.uninstall", json!({"key": "composer", "version": "2.11.2"})).await;
    assert_eq!(error, None);
    assert!(!d.fx.paths.install_root("composer", "2.11.2").exists());
    d.shutdown().await.unwrap();
}

/// A default written by hand as a prefix is read as one (explicit-defaults spec §2.4), as the
/// shim takes it: uninstalling one match leaves the site on the next.
#[tokio::test]
async fn a_hand_written_prefix_default_is_read_as_a_prefix() {
    let d = prepared("").await;
    let dir = d.project("shop");
    write(&dir, "composer.json", "{}");
    write(&dir, ".yard", "php = \"8.4\"\n");
    put_composer(&d.fx.paths, "2.2.32");
    put_composer(&d.fx.paths, "2.11.2");
    std::fs::write(d.fx.paths.yard_toml(), "default_php = \"8.4\"\n\n[runtimes.composer]\ndefault = \"2\"\n")
        .unwrap();
    let d = d.start().await;
    let mut c = d.client().await;
    assert_eq!(composer_of(&site(&mut c, "shop").await)["version"], "2.11.2");
    let (_, error) =
        run_job(&mut c, "runtime.uninstall", json!({"key": "composer", "version": "2.11.2"})).await;
    assert_eq!(error, None);
    assert_eq!(composer_of(&site(&mut c, "shop").await)["version"], "2.2.32");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_unknown_runtime_in_yard_is_reported_not_fatal() {
    let d = prepared("").await;
    let dir = d.project("shop");
    write(&dir, ".yard", "php = \"8.4\"\n\n[runtimes]\nbun = \"1\"\n");
    let d = d.start().await;
    let mut c = d.client().await;
    let s = site(&mut c, "shop").await;
    assert!(s.get("project_error").is_none() && s.get("needs").is_none(), "{s}");
    let bun = s["runtimes"].as_array().unwrap().iter().find(|r| r["key"] == "bun").cloned().unwrap();
    assert_eq!(bun["error"]["code"], "RUNTIME_UNKNOWN", "{bun}");
    assert_eq!(bun["spec"], "1", "{bun}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn runtime_install_node_delegates() {
    let d = prepared("").await.start().await;
    let mut c = d.client().await;
    let started = c.call("runtime.install", json!({"key": "node", "spec": "22"})).await.unwrap();
    assert!(started["job_id"].as_str().unwrap().starts_with("node-install-"), "{started}");
    // Installed already, so the job finds it without the network.
    put_composer(&d.fx.paths, "2.2.32");
    let (lines, error) =
        run_job(&mut c, "runtime.install", json!({"key": "composer", "spec": "2.2.32"})).await;
    assert_eq!(error, None, "{lines:?}");
    assert!(lines.iter().any(|l| l == "Composer 2.2.32 is installed"), "{lines:?}");
    // Refused before any job: 2.7 is not a channel.
    let e = c.call("runtime.install", json!({"key": "composer", "spec": "2.7"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let e = c.call("runtime.install", json!({"key": "composer"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let e = c.call("runtime.list", json!({"key": "bun"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::RuntimeUnknown);
    d.shutdown().await.unwrap();
}

/// `yard init` moves a site's `yard runtime use` pin from sites.toml into the managed `.yard`,
/// so a later `init --force` cannot write the old pin back over a newer one.
#[tokio::test]
async fn init_moves_a_runtime_pin_out_of_sites_toml() {
    let d = prepared("").await;
    let dir = d.project("shop");
    write(&dir, "composer.json", "{}");
    let d = d.start().await;
    let mut c = d.client().await;
    c.call("runtime.use", json!({"key": "composer", "site": "shop", "spec": "2.2"})).await.unwrap();
    c.call("sites.init", json!({"path": dir.display().to_string(), "name": "shop"})).await.unwrap();
    let sites = yard_core::config::load_sites(&d.fx.paths).unwrap();
    assert!(sites.sites["shop"].runtimes.is_empty(), "{:?}", sites.sites["shop"]);
    let managed = d.fx.paths.managed_project_file("shop");
    assert!(std::fs::read_to_string(&managed).unwrap().contains("[runtimes]\ncomposer = \"2.2\""));
    c.call("runtime.use", json!({"key": "composer", "site": "shop", "spec": "2"})).await.unwrap();
    c.call("sites.init", json!({"path": dir.display().to_string(), "name": "shop", "force": true}))
        .await
        .unwrap();
    let text = std::fs::read_to_string(&managed).unwrap();
    assert!(text.contains("composer = \"2\"") && !text.contains("composer = \"2.2\""), "{text}");
    d.shutdown().await.unwrap();
}

// ---- explicit defaults (explicit-defaults spec §2.2) ----

use std::time::Duration;
use support::wait_until;

fn yard_toml(paths: &Paths) -> String {
    std::fs::read_to_string(paths.yard_toml()).unwrap_or_default()
}

/// Waits up to 10 s for `file` to hold `text`.
async fn holds(file: PathBuf, text: &str) -> bool {
    let text = text.to_string();
    wait_until(
        move || std::fs::read_to_string(&file).unwrap_or_default().contains(&text),
        Duration::from_secs(10),
    )
    .await
}

/// Touches `sites.toml` and waits for the reconcile it causes, drained of earlier events.
async fn reconcile(c: &mut Client, paths: &Paths) {
    c.call("subscribe", json!({"topics": ["state"]})).await.unwrap();
    while c.event(Duration::from_millis(100)).await.is_some() {}
    let mut text = std::fs::read_to_string(paths.sites_toml()).unwrap_or_default();
    text.push('\n');
    std::fs::write(paths.sites_toml(), text).unwrap();
    assert!(c.event_where(Duration::from_secs(10), |e| e["type"] == "reconciled").await.is_some());
}

#[tokio::test]
async fn a_fresh_root_with_php_installed_gets_default_php_written() {
    let d = prepared("").await;
    d.fx.add_php("7.4");
    let d = d.start().await;
    assert!(holds(d.fx.paths.yard_toml(), "default_php = \"8.4\"").await, "{}", yard_toml(&d.fx.paths));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn with_only_an_older_php_its_line_is_written() {
    let d = prepared("").await;
    d.fx.add_php("7.4");
    std::fs::remove_dir_all(d.fx.brew.path().join("opt/php@8.4")).unwrap();
    let d = d.start().await;
    assert!(holds(d.fx.paths.yard_toml(), "default_php = \"7.4\"").await, "{}", yard_toml(&d.fx.paths));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_deleted_default_php_is_written_back() {
    let d = prepared("").await;
    d.project("blog");
    let d = d.start().await;
    let mut c = d.client().await;
    assert!(holds(d.fx.paths.yard_toml(), "default_php = \"8.4\"").await);
    std::fs::write(d.fx.paths.yard_toml(), "# the user's own note\n").unwrap();
    let file = d.fx.paths.yard_toml();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        // Never the setup page while the line is missing: the site keeps 8.4 throughout.
        let blog = site(&mut c, "blog").await;
        assert_eq!(blog["php"], "8.4", "{blog}");
        assert!(blog.get("needs").is_none_or(|n| n == &json!([])), "{blog}");
        let text = std::fs::read_to_string(&file).unwrap();
        if text.contains("default_php = \"8.4\"") {
            assert!(text.contains("# the user's own note"), "{text}");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "not written back: {text}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_written_default_is_never_moved_by_an_install() {
    let d = prepared("").await;
    std::fs::write(
        d.fx.paths.yard_toml(),
        "default_php = \"8.4\"\n\n[runtimes.composer]\ndefault = \"2.11.2\"\n",
    )
    .unwrap();
    put_composer(&d.fx.paths, "2.11.2");
    let d = d.start().await;
    let mut c = d.client().await;
    put_composer(&d.fx.paths, "2.12.0");
    reconcile(&mut c, &d.fx.paths).await;
    let (yard, _) = yard_core::config::load_yard(&d.fx.paths).unwrap();
    assert_eq!(yard.runtime_defaults["composer"].to_string(), "2.11.2");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_version_put_in_by_hand_becomes_the_default_without_a_restart() {
    let d = prepared("").await;
    let d = d.start().await;
    assert!(holds(d.fx.paths.yard_toml(), "default_php = \"8.4\"").await, "{}", yard_toml(&d.fx.paths));
    // Nothing yardd watches changes: the periodic scan has to notice the new version.
    put_composer(&d.fx.paths, "2.11.2");
    assert!(holds(d.fx.paths.yard_toml(), "[runtimes.composer]").await, "{}", yard_toml(&d.fx.paths));
    let (yard, _) = yard_core::config::load_yard(&d.fx.paths).unwrap();
    assert_eq!(yard.runtime_defaults["composer"].to_string(), "2.11.2");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_composer_default_needs_the_main_line() {
    let d = prepared("").await;
    put_composer(&d.fx.paths, "2.2.32");
    put_composer(&d.fx.paths, "2.11.2");
    let d = d.start().await;
    assert!(holds(d.fx.paths.yard_toml(), "[runtimes.composer]").await, "{}", yard_toml(&d.fx.paths));
    let (yard, _) = yard_core::config::load_yard(&d.fx.paths).unwrap();
    assert_eq!(yard.runtime_defaults["composer"].to_string(), "2.11.2");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn linking_an_old_php_project_first_pins_it_and_writes_no_default() {
    let d = prepared("").await;
    d.fx.add_php("7.1");
    put_composer(&d.fx.paths, "2.2.32");
    let dir = d.project("shop");
    write(&dir, "composer.json", "{}");
    let mut sites = yard_core::config::TomlFile::load(&d.fx.paths.sites_toml()).unwrap();
    sites.set(&["sites", "shop", "php"], toml_edit::value("7.1"));
    sites.save().unwrap();
    let d = d.start().await;
    let mut c = d.client().await;
    assert!(holds(d.fx.paths.sites_toml(), "composer = \"2.2.32\"").await);
    reconcile(&mut c, &d.fx.paths).await;
    assert!(!yard_toml(&d.fx.paths).contains("[runtimes.composer]"), "{}", yard_toml(&d.fx.paths));
    assert_eq!(composer_of(&site(&mut c, "shop").await)["version"], "2.2.32");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn isolating_below_7_2_5_pins_composer() {
    let d = prepared("").await;
    d.fx.add_php("7.1");
    std::fs::write(
        d.fx.paths.yard_toml(),
        "default_php = \"8.4\"\n\n[runtimes.composer]\ndefault = \"2.11.2\"\n",
    )
    .unwrap();
    put_composer(&d.fx.paths, "2.2.32");
    put_composer(&d.fx.paths, "2.11.2");
    let dir = d.project("shop");
    write(&dir, "composer.json", "{}");
    let managed = d.fx.paths.managed_project_file("shop");
    std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
    std::fs::write(&managed, format!("project = {:?}\nphp = \"8.4\"\n", dir.display().to_string())).unwrap();
    let d = d.start().await;
    let mut c = d.client().await;
    c.call("sites.isolate", json!({"site": "shop", "php": "7.1"})).await.unwrap();
    assert!(
        holds(managed.clone(), "composer = \"2.2.32\"").await,
        "{}",
        std::fs::read_to_string(&managed).unwrap()
    );
    assert!(std::fs::read_to_string(&managed).unwrap().contains("php = \"7.1\""));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_fill_in_does_not_loop() {
    let d = prepared("").await;
    put_composer(&d.fx.paths, "2.11.2");
    let d = d.start().await;
    assert!(holds(d.fx.paths.yard_toml(), "[runtimes.composer]").await);
    assert!(holds(d.fx.paths.yard_toml(), "default_php").await);
    // Let the reconcile the write itself caused run, then watch for 5 s.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mtime = || std::fs::metadata(d.fx.paths.yard_toml()).unwrap().modified().unwrap();
    let (before, text) = (mtime(), yard_toml(&d.fx.paths));
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(mtime(), before, "yard.toml was written again");
    assert_eq!(yard_toml(&d.fx.paths), text);
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn run_defaults_toml_follows_a_good_yard_toml() {
    let d = prepared("").await;
    put_composer(&d.fx.paths, "2.11.2");
    let d = d.start().await;
    let file = d.fx.paths.defaults_toml();
    assert!(holds(file.clone(), "default_php = \"8.4\"").await);
    assert!(holds(file.clone(), "default = \"2.11.2\"").await);
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_recipe_with_two_part_versions_can_move_its_default() {
    // A recipe's versions are what it names them; `1.0` is exact when a version is exactly 1.0.
    let d = prepared("").await;
    for v in ["1.0", "1.1"] {
        std::fs::create_dir_all(d.fx.brew.path().join(format!("tool-{v}/bin"))).unwrap();
    }
    let text = format!(
        "schema = 1\nkey = \"tool\"\nname = \"Tool\"\n\n[shims.tool]\nexec = [\"{{home}}/bin/tool\"]\n\n\
         [versions.\"1.0\"]\npath = \"{0}/tool-1.0\"\n\n[versions.\"1.1\"]\npath = \"{0}/tool-1.1\"\n",
        d.fx.brew.path().display()
    );
    put_runtime_recipe(&d.fx.paths, "tool", &text);
    let d = d.start().await;
    let mut c = d.client().await;
    runtimes_until(&mut c, |l| {
        l["runtimes"].as_array().unwrap().iter().any(|r| r["key"] == "tool" && r["default"] == "1.1")
    })
    .await;
    c.call("runtime.default", json!({"key": "tool", "spec": "1.0"})).await.unwrap();
    assert!(
        yard_toml(&d.fx.paths).contains("[runtimes.tool]\ndefault = \"1.0\""),
        "{}",
        yard_toml(&d.fx.paths)
    );
    // 1 still names more than one version: not a default.
    let e = c.call("runtime.default", json!({"key": "tool", "spec": "1"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument, "{e:?}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn runtime_default_refuses_a_prefix() {
    let d = prepared("").await;
    put_composer(&d.fx.paths, "2.2.32");
    put_composer(&d.fx.paths, "2.11.2");
    let d = d.start().await;
    let mut c = d.client().await;
    let e = c.call("runtime.default", json!({"key": "composer", "spec": "2"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.contains("exact") && e.message.contains("2.11.2, 2.2.32"), "{}", e.message);
    assert_eq!(e.hint.as_deref(), Some("yard runtime default composer 2.11.2"));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn php_default_takes_a_line() {
    let d = prepared("").await.start().await;
    let mut c = d.client().await;
    let set = c.call("runtime.default", json!({"key": "php", "spec": "8.4"})).await.unwrap();
    assert_eq!(set, json!({"unfit": []}));
    assert!(yard_toml(&d.fx.paths).contains("default_php = \"8.4\""));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_default_version_cannot_be_uninstalled() {
    let d = prepared("").await;
    std::fs::write(
        d.fx.paths.yard_toml(),
        "default_php = \"8.4\"\n\n[runtimes.composer]\ndefault = \"2.11.2\"\n",
    )
    .unwrap();
    put_composer(&d.fx.paths, "2.11.2");
    put_composer(&d.fx.paths, "2.12.0");
    let d = d.start().await;
    let mut c = d.client().await;
    let e = c.call("runtime.uninstall", json!({"key": "composer", "version": "2.11.2"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::RuntimeInUse);
    assert!(e.message.contains("yard.toml"), "{}", e.message);
    assert_eq!(e.hint.as_deref(), Some("yard runtime default composer 2.12.0"));
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn moving_the_default_lists_sites_that_cannot_run_it() {
    let d = prepared("").await;
    d.fx.add_php("7.1");
    put_composer(&d.fx.paths, "2.2.32");
    put_composer(&d.fx.paths, "2.11.2");
    let dir = d.project("old");
    write(&dir, "composer.json", "{}");
    write(&dir, ".yard", "php = \"7.1\"\n");
    let d = d.start().await;
    let mut c = d.client().await;
    let set = c.call("runtime.default", json!({"key": "composer", "spec": "2.11.2"})).await.unwrap();
    let file = dir.join(".yard");
    assert_eq!(
        set,
        json!({"unfit": [{"site": "old", "hint": format!("add [runtimes] composer = \"2.2.32\" to {}", file.display())}]})
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "php = \"7.1\"\n",
        "a committed .yard is never edited"
    );
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_committed_old_projects_composer_names_the_line_to_add() {
    let d = prepared("").await;
    d.fx.add_php("7.1");
    put_composer(&d.fx.paths, "2.2.32");
    put_composer(&d.fx.paths, "2.11.2");
    let dir = d.project("old");
    write(&dir, "composer.json", "{}");
    write(&dir, ".yard", "php = \"7.1\"\n");
    let d = d.start().await;
    let mut c = d.client().await;
    let composer = composer_of(&site(&mut c, "old").await);
    assert_eq!(composer["version"], Value::Null, "{composer}");
    let hint = format!("add [runtimes] composer = \"2.2.32\" to {}", dir.join(".yard").display());
    assert_eq!(composer["error"]["hint"], hint.as_str(), "{composer}");
    assert_eq!(composer["error"]["data"]["needs_pin"], "2.2.32", "{composer}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn moving_default_php_below_7_2_5_reports_the_pins_it_causes() {
    let d = prepared("").await;
    d.fx.add_php("7.1");
    put_composer(&d.fx.paths, "2.2.32");
    put_composer(&d.fx.paths, "2.11.2");
    let dir = d.project("shop");
    write(&dir, "composer.json", "{}");
    let d = d.start().await;
    let mut c = d.client().await;
    assert!(holds(d.fx.paths.yard_toml(), "[runtimes.composer]").await);
    let set = c.call("runtime.default", json!({"key": "php", "spec": "7.1"})).await.unwrap();
    let written: Vec<&str> = set["written"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect();
    assert_eq!(written.len(), 1, "{set}");
    assert!(written[0].starts_with("wrote [runtimes] composer = \"2.2.32\" for site shop"), "{set}");
    d.shutdown().await.unwrap();
}

// User runtime recipes, loaded and watched by yardd (runtimes spec §5.3, plan 3 Task 3).

/// A user recipe `e2e` whose one version is a `file://` download (never fetched here).
fn e2e_recipe(name: &str) -> String {
    format!(
        "schema = 1\nkey = \"e2e\"\nname = \"{name}\"\n\n[shims.e2e]\nexec = [\"{{home}}/bin/e2e\"]\n\n\
         [source]\nkind = \"download\"\nurl = \"file:///nowhere/e2e-{{version}}\"\nfile = \"e2e\"\n\n\
         [versions.\"1.0.0\"]\nsha256 = \"{}\"\n",
        "a".repeat(64)
    )
}

fn put_runtime_recipe(paths: &Paths, key: &str, text: &str) {
    std::fs::create_dir_all(paths.runtimes_dir()).unwrap();
    std::fs::write(paths.runtimes_dir().join(format!("{key}.toml")), text).unwrap();
}

/// Polls `runtimes.list` until `check` holds, for up to 10 s.
async fn runtimes_until(c: &mut Client, check: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    for _ in 0..200 {
        last = c.call("runtimes.list", Value::Null).await.unwrap();
        if check(&last) {
            return last;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("runtimes.list never matched: {last}");
}

fn row<'a>(list: &'a Value, key: &str) -> Option<&'a Value> {
    list["runtimes"].as_array()?.iter().find(|r| r["key"] == key)
}

#[tokio::test]
async fn a_recipe_dropped_in_is_listed_without_a_restart() {
    let d = prepared("").await.start().await;
    let mut c = d.client().await;
    c.call("subscribe", json!({"topics": ["state"]})).await.unwrap();
    put_runtime_recipe(&d.fx.paths, "e2e", &e2e_recipe("E2E"));
    let list = runtimes_until(&mut c, |l| row(l, "e2e").is_some()).await;
    let e2e = row(&list, "e2e").unwrap();
    assert_eq!(e2e["origin"], "user", "{e2e}");
    assert_eq!(e2e["kind"], "recipe", "{e2e}");
    assert_eq!(e2e["listed"], json!(["1.0.0"]), "{e2e}");
    assert!(e2e.get("paths").is_none(), "no path versions: {e2e}");
    assert_eq!(row(&list, "php").unwrap()["kind"], "php");
    let event = c.event_where(std::time::Duration::from_secs(10), |e| e["type"] == "runtimes_changed").await;
    assert!(event.is_some(), "runtimes_changed after the new recipe");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_broken_recipe_is_reported_and_keeps_its_last_good_version() {
    let d = prepared("").await;
    put_runtime_recipe(&d.fx.paths, "e2e", &e2e_recipe("E2E"));
    let d = d.start().await;
    let mut c = d.client().await;
    runtimes_until(&mut c, |l| row(l, "e2e").is_some()).await;
    put_runtime_recipe(&d.fx.paths, "e2e", "schema = 1\nkey = \"e2e\"\nname = \n");
    let mut status = Value::Null;
    for _ in 0..200 {
        status = c.call("status", Value::Null).await.unwrap();
        if status["runtime_errors"].as_array().is_some_and(|a| !a.is_empty()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let message = status["runtime_errors"][0]["message"].as_str().unwrap_or_default().to_string();
    assert!(message.contains("e2e.toml:3:"), "{status}");
    assert!(message.ends_with("(the e2e runtime runs on its last good version)"), "{message}");
    let list = c.call("runtimes.list", Value::Null).await.unwrap();
    assert_eq!(row(&list, "e2e").unwrap()["name"], "E2E", "{list}");
    assert_eq!(list["errors"][0]["message"], message, "{list}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_removed_recipe_leaves_its_pins_unknown() {
    let d = prepared("").await;
    put_runtime_recipe(&d.fx.paths, "e2e", &e2e_recipe("E2E"));
    let dir = d.project("shop");
    write(&dir, "index.php", "<?php echo 'ok';\n");
    write(&dir, ".yard", "[runtimes]\ne2e = \"1.0\"\n");
    let d = d.start().await;
    let mut c = d.client().await;
    runtimes_until(&mut c, |l| row(l, "e2e").is_some()).await;
    std::fs::remove_file(d.fx.paths.runtimes_dir().join("e2e.toml")).unwrap();
    runtimes_until(&mut c, |l| row(l, "e2e").is_none()).await;
    let s = site(&mut c, "shop").await;
    let e2e = s["runtimes"].as_array().and_then(|r| r.iter().find(|r| r["key"] == "e2e")).cloned();
    let e2e = e2e.unwrap_or_else(|| panic!("{s}"));
    assert_eq!(e2e["error"]["code"], "RUNTIME_UNKNOWN", "{e2e}");
    assert_eq!(e2e["error"]["hint"], "add ~/.yard/runtimes/e2e.toml", "{e2e}");
    assert!(s["needs"].as_array().is_none_or(|n| n.is_empty()), "no setup page: {s}");
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_broken_composer_recipe_leaves_composer_working() {
    let d = prepared("").await;
    put_runtime_recipe(&d.fx.paths, "composer", "schema = 1\nkey = \"composer\"\n");
    let d = d.start().await;
    let mut c = d.client().await;
    let list = c.call("runtimes.list", Value::Null).await.unwrap();
    let composer = row(&list, "composer").unwrap();
    assert_eq!(composer["origin"], "carried", "{list}");
    assert!(list["errors"][0]["message"].as_str().unwrap().contains("composer.toml"), "{list}");
    c.call("runtime.list", json!({"key": "composer"})).await.unwrap();
    d.shutdown().await.unwrap();
}

// Installing a user recipe's versions (runtimes spec §6, plan 3 Task 4).

fn user_recipe(f: &Fixture, key: &str, text: &str) -> RuntimeRecipe {
    let file = f.paths.runtimes_dir().join(format!("{key}.toml"));
    parse_runtime_recipe(text, &file, Origin::User(file.clone()), &OPTS).unwrap()
}

fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn a_downloaded_program_runs_after_it_is_sealed() {
    let f = fixture();
    // An archive holding bin/tool (executable) and a README (not), and a bare program.
    let src = f.dir.path().join("src/tool-1.0.0");
    std::fs::create_dir_all(src.join("bin")).unwrap();
    std::fs::write(src.join("bin/tool"), "#!/bin/sh\necho tool\n").unwrap();
    std::fs::write(src.join("README"), "read me\n").unwrap();
    std::process::Command::new("/bin/chmod").arg("0755").arg(src.join("bin/tool")).status().unwrap();
    let tar = f.dir.path().join("tool-1.0.0.tar.gz");
    let ok = std::process::Command::new("/usr/bin/tar")
        .args(["-czf"])
        .arg(&tar)
        .arg("-C")
        .arg(f.dir.path().join("src"))
        .arg("tool-1.0.0")
        .status()
        .unwrap();
    assert!(ok.success());
    let tar_hash = yard_core::install::sha256_hex(&std::fs::read(&tar).unwrap());
    let bare = f.dir.path().join("jq-1.7.1");
    std::fs::write(&bare, "#!/bin/sh\necho jq\n").unwrap();
    let bare_hash = yard_core::install::sha256_hex(&std::fs::read(&bare).unwrap());

    let archived = format!(
        "schema = 1\nkey = \"tool\"\nname = \"Tool\"\n\n[shims.tool]\nexec = [\"{{home}}/bin/tool\"]\n\n[source]\nkind = \"download\"\n\
         url = \"file://{}/tool-{{version}}.tar.gz\"\nstrip = 1\n\n[versions.\"1.0.0\"]\nsha256 = \"{tar_hash}\"\n",
        f.dir.path().display()
    );
    let r = user_recipe(&f, "tool", &archived);
    let (lines, error) = install(&f, &r, "1.0.0").await;
    assert_eq!(error, None, "{lines:?}");
    let root = f.paths.install_root("tool", "1.0.0");
    assert_eq!(mode(&root.join("bin/tool")), 0o555, "the program stays runnable");
    assert_eq!(mode(&root.join("README")), 0o444);
    assert_eq!(mode(&root.join("bin")), 0o555);
    assert!(std::process::Command::new(root.join("bin/tool")).status().unwrap().success());

    let single = format!(
        "schema = 1\nkey = \"jq\"\nname = \"jq\"\n\n[shims.jq]\nexec = [\"{{home}}/jq\"]\n\n[source]\nkind = \"download\"\n\
         url = \"file://{}/jq-{{version}}\"\nfile = \"jq\"\n\n[versions.\"1.7.1\"]\nsha256 = \"{bare_hash}\"\n",
        f.dir.path().display()
    );
    let r = user_recipe(&f, "jq", &single);
    let (lines, error) = install(&f, &r, "1.7.1").await;
    assert_eq!(error, None, "{lines:?}");
    let jq = f.paths.install_root("jq", "1.7.1").join("jq");
    assert_eq!(mode(&jq), 0o555);
    assert!(std::process::Command::new(&jq).status().unwrap().success());
}

fn py_recipe(f: &Fixture, path: &Path) -> RuntimeRecipe {
    let text = format!(
        "schema = 1\nkey = \"py\"\nname = \"Python\"\n\n[shims.py]\nexec = [\"{{home}}/bin/python3\"]\n\n\
         [versions.\"3.9\"]\npath = \"{}\"\n",
        path.display()
    );
    user_recipe(f, "py", &text)
}

#[tokio::test]
async fn a_path_version_installs_nothing() {
    let f = fixture();
    let prefix = f.dir.path().join("python");
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    let r = py_recipe(&f, &prefix);
    let (lines, error) = install(&f, &r, "3.9").await;
    assert_eq!(error, None, "{lines:?}");
    assert_eq!(
        lines.last().map(String::as_str),
        Some(format!("Python 3.9 is {}; Yard installs nothing for it", prefix.display()).as_str()),
        "{lines:?}"
    );
    assert!(!f.paths.installs_dir().join("py").exists());
    let got: Vec<String> = runtimes::versions(&f.paths, &r).iter().map(ToString::to_string).collect();
    assert_eq!(got, ["3.9"]);

    let missing = py_recipe(&f, &f.dir.path().join("nowhere"));
    let (_, error) = install(&f, &missing, "3.9").await;
    let error = error.unwrap();
    assert_eq!(error.code, ErrorCode::InvalidArgument, "{error:?}");
    assert!(error.message.contains("does not exist"), "{error:?}");
}

#[tokio::test]
async fn a_path_version_under_another_manager_is_refused() {
    let f = fixture();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let r = py_recipe(&f, &home.join(".asdf/installs/yard-test-never-made"));
    let (_, error) = install(&f, &r, "3.9").await;
    assert_eq!(error.unwrap().code, ErrorCode::PathNotAllowed);
}

#[tokio::test]
async fn uninstalling_a_path_version_is_refused() {
    let f = fixture();
    let prefix = f.dir.path().join("python");
    std::fs::create_dir_all(&prefix).unwrap();
    let r = py_recipe(&f, &prefix);
    let (paths, rr) = (f.paths.clone(), r.clone());
    let v = "3.9".parse().unwrap();
    let (_, error) = job(move |ctx| async move { runtimes::uninstall(&ctx, &paths, &rr, &v).await }).await;
    let error = error.unwrap();
    assert_eq!(error.code, ErrorCode::InvalidArgument, "{error:?}");
    assert!(prefix.exists());
}
