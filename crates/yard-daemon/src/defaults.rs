//! Filling in missing defaults (explicit-defaults spec §2.2): a runtime's default is an exact
//! version written in `yard.toml`, and when one is not written yardd writes it from what is
//! installed. A written default is never moved here. On the same check, a linked site whose PHP
//! cannot run the Composer default gets its own pin (spec §2.1).
//!
//! The check runs at the start of every reconcile, so a fresh Mac, a deleted line, an install
//! and a site moved to an old PHP are all the same case. Its own writes cause one more
//! reconcile, which finds nothing missing. A version installed without a command (copied in, or
//! restored from a backup) is noticed by the periodic scan through [`Installed`].

use crate::managed::{SiteFile, set_site_runtime, site_file};
use crate::runtimes::{installed, php_full, resolve_at};
use std::collections::BTreeMap;
use std::path::Path;
use toml_edit::value;
use yard_core::brew::Brew;
use yard_core::config::{SitesConfig, TomlFile, YardConfig, load_sites, load_yard};
use yard_core::node::{FIRST_DEFAULT as FIRST_NODE, NodeVersion, pick as pick_node};
use yard_core::runtimes::recipe::RuntimeRecipe;
use yard_core::runtimes::select::{fill_candidate, fitting, needs_pin};
use yard_core::runtimes::version::{RuntimeVersion, VersionSpec};
use yard_core::runtimes::{RuntimeKind, Runtimes};
use yard_core::{Paths, PhpBuild, PhpVersion};
use yard_proto::YardError;

/// One value the check wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// The runtime: `php`, `node`, or a recipe's key.
    pub key: String,
    /// The site the pin was written for; `None` for a default in `yard.toml`.
    pub site: Option<String>,
    /// The value as written: `default_php = "8.4"`, `[runtimes.composer] default = "2.11.2"`,
    /// or `[runtimes] composer = "2.2.32"` for a site.
    pub line: String,
    /// The version written.
    pub version: String,
}

/// What is installed that [`fill`] reads: PHP's lines, Node's versions and each recipe runtime's.
/// The reconcile records it before filling; the periodic scan reconciles when it differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    php: Vec<PhpBuild>,
    /// Each PHP build file and its `bin/php`'s mtime, so a file added or a prefix rebuilt is
    /// seen before yardd has checked it.
    php_files: BTreeMap<String, Vec<Option<i64>>>,
    node: Vec<NodeVersion>,
    runtimes: BTreeMap<String, Vec<RuntimeVersion>>,
}

pub fn installed_now(paths: &Paths, runtimes: &Runtimes, brew: &Brew, home: &Path) -> Installed {
    Installed {
        php: crate::php_builds::installed(paths, brew),
        php_files: yard_core::php_builds::fingerprint(paths, home),
        node: crate::node::installed(paths),
        runtimes: runtimes
            .iter()
            .filter(|r| r.kind() == RuntimeKind::Recipe)
            .map(|r| (r.key().to_string(), versions(paths, r.key())))
            .collect(),
    }
}

/// The recipe runtimes `yard.toml` names no default for, each with the version [`fill`] would
/// write for it, or `None` when nothing installed can be the default.
pub fn unnamed(
    paths: &Paths,
    runtimes: &Runtimes,
    yard: &YardConfig,
) -> BTreeMap<String, Option<RuntimeVersion>> {
    runtimes
        .iter()
        .filter(|r| r.kind() == RuntimeKind::Recipe && !yard.runtime_defaults.contains_key(r.key()))
        .map(|r| (r.key().to_string(), fill_candidate(r.recipe(), &versions(paths, r.key()))))
        .collect()
}

/// Writes every missing default, then every old-PHP pin, and answers what it wrote. Does
/// nothing while `yard.toml` or `sites.toml` does not parse; a write that fails is logged and
/// skipped, never failing the reconcile.
pub fn fill(paths: &Paths, runtimes: &Runtimes, brew: &Brew) -> Vec<Written> {
    let (Ok((mut yard, _)), Ok(sites)) = (load_yard(paths), load_sites(paths)) else { return vec![] };
    let mut written = vec![];
    if yard.default_php.is_none()
        && let Some(v) = php_candidate(paths, brew)
        && let Some(w) = write_default(paths, &["default_php"], "php", "default_php", &v.to_string())
    {
        yard.default_php = Some(v);
        written.push(w);
    }
    if yard.default_node.is_none()
        && let Some(v) = node_candidate(paths)
        && let Some(w) = write_default(paths, &["default_node"], "node", "default_node", &v)
    {
        yard.default_node = yard_core::node::parse_spec(&v).ok();
        written.push(w);
    }
    for rt in runtimes.iter().filter(|r| r.kind() == RuntimeKind::Recipe) {
        let key = rt.key();
        if yard.runtime_defaults.contains_key(key) {
            continue;
        }
        let Some(v) = fill_candidate(rt.recipe(), &versions(paths, key)) else { continue };
        let line = format!("[runtimes.{key}] default");
        if let Some(w) = write_default(paths, &["runtimes", key, "default"], key, &line, &v.to_string())
            && let Ok(spec) = VersionSpec::parse(&w.version)
        {
            yard.runtime_defaults.insert(key.to_string(), spec);
            written.push(w);
        }
    }
    for rt in runtimes.iter().filter(|r| r.kind() == RuntimeKind::Recipe && !r.recipe().requires.is_empty()) {
        written.extend(pin_old_sites(paths, brew, rt.recipe(), &yard, &sites));
    }
    written
}

/// PHP's first default (8.4) when it is installed, else the newest installed line: brew's
/// plain builds only, as a variant or a user build runs only where something names it.
fn php_candidate(paths: &Paths, brew: &Brew) -> Option<PhpBuild> {
    let installed: Vec<PhpBuild> =
        crate::php_builds::installed(paths, brew).into_iter().filter(PhpBuild::is_plain).collect();
    let first = PhpBuild::from(PhpVersion::FIRST_DEFAULT);
    if installed.contains(&first) {
        return Some(first);
    }
    installed.last().cloned()
}

/// Node's newest installed 22.x, else the newest installed version, exact.
fn node_candidate(paths: &Paths) -> Option<String> {
    let installed = crate::node::installed(paths);
    let lts = crate::node::lts(paths);
    pick_node(&FIRST_NODE, &installed, &lts)
        .or_else(|| installed.iter().max().copied())
        .map(|v| v.to_string())
}

fn versions(paths: &Paths, key: &str) -> Vec<RuntimeVersion> {
    installed(paths, key).into_iter().map(|(v, _)| v).collect()
}

/// Sets `keys` in `yard.toml` to `version` unless something is there already (written by a
/// command since `yard.toml` was read), keeping every comment.
fn write_default(paths: &Paths, keys: &[&str], key: &str, line: &str, version: &str) -> Option<Written> {
    let result = TomlFile::edit(&paths.yard_toml(), |file| {
        let mut item = Some(file.doc().as_item());
        for k in keys {
            item = item.and_then(|i| i.get(k));
        }
        if item.is_some() {
            return Ok(false);
        }
        file.set(keys, value(version));
        Ok(true)
    });
    match result {
        Ok(true) => {
            let line = format!("{line} = \"{version}\"");
            tracing::info!("wrote {line} to {}", paths.yard_toml().display());
            Some(Written { key: key.to_string(), site: None, line, version: version.to_string() })
        }
        Ok(false) => None,
        Err(e) => {
            tracing::warn!("could not write {line} to yard.toml: {}", e.message);
            None
        }
    }
}

/// A linked site that uses `recipe` (one of its `uses_when` files in its root) and has no pin
/// of its own, with the file that holds its settings and the full version of its PHP.
struct Unpinned {
    name: String,
    file: SiteFile,
    php: RuntimeVersion,
}

fn unpinned(
    paths: &Paths,
    brew: &Brew,
    recipe: &RuntimeRecipe,
    yard: &YardConfig,
    sites: &SitesConfig,
) -> Vec<Unpinned> {
    let mut out = vec![];
    for (name, entry) in &sites.sites {
        let Some(path) = &entry.path else { continue };
        let Ok(root) = std::fs::canonicalize(path) else { continue };
        if !recipe.uses_when.iter().any(|f| root.join(f).is_file()) {
            continue;
        }
        if !matches!(resolve_at(&root, recipe, sites, paths), Ok(None)) {
            continue;
        }
        let Ok(file) = site_file(paths, name) else { continue };
        let Some(php) = site_php(paths, yard, sites, &root) else { continue };
        out.push(Unpinned { name: name.clone(), file, php: php_full(paths, brew, &php) });
    }
    out
}

/// The sites a new `default` for `recipe` leaves without a version they can run and that
/// yardd cannot pin itself (spec §2.4): a committed `.yard` (the line to add), or nothing
/// fitting installed (the install). A site Yard can pin gets its pin at the next check.
pub fn unfit(
    paths: &Paths,
    brew: &Brew,
    recipe: &RuntimeRecipe,
    default: Option<&VersionSpec>,
) -> Vec<yard_proto::UnfitSite> {
    let (Ok((yard, _)), Ok(sites)) = (load_yard(paths), load_sites(paths)) else { return vec![] };
    let installed = versions(paths, &recipe.key);
    let key = &recipe.key;
    let mut out = vec![];
    for site in unpinned(paths, brew, recipe, &yard, &sites) {
        if !needs_pin(recipe, default, &installed, &site.php) {
            continue;
        }
        let fit = fitting(recipe, &installed, &site.php).map(|v| v.to_string());
        let offer = || {
            yard_core::runtimes::select::offer_spec(recipe, &site.php, true)
                .map_or_else(|| "<version>".to_string(), |s| s.to_string())
        };
        let hint = match (&site.file, fit) {
            (SiteFile::Committed(file), Some(fit)) => {
                format!("add [runtimes] {key} = \"{fit}\" to {}", file.display())
            }
            (SiteFile::Committed(file), None) => {
                let offer = offer();
                format!(
                    "yard runtime install {key} {offer}, then add [runtimes] {key} = \"{offer}\" to {}",
                    file.display()
                )
            }
            (_, Some(_)) => continue,
            (_, None) => format!("yard runtime install {key} {}", offer()),
        };
        out.push(yard_proto::UnfitSite { site: site.name, hint });
    }
    out
}

/// The pins §2.1 writes: for each linked site that uses `recipe`, has no pin of its own and
/// no committed `.yard`, and whose PHP cannot run the written default, the newest installed
/// version it can run.
fn pin_old_sites(
    paths: &Paths,
    brew: &Brew,
    recipe: &RuntimeRecipe,
    yard: &YardConfig,
    sites: &SitesConfig,
) -> Vec<Written> {
    let installed = versions(paths, &recipe.key);
    if installed.is_empty() {
        return vec![];
    }
    let default = yard.runtime_defaults.get(&recipe.key);
    let mut written = vec![];
    for Unpinned { name, file, php } in unpinned(paths, brew, recipe, yard, sites) {
        if matches!(file, SiteFile::Committed(_)) || !needs_pin(recipe, default, &installed, &php) {
            continue;
        }
        let Some(fit) = fitting(recipe, &installed, &php) else { continue };
        let line = format!("[runtimes] {} = \"{fit}\"", recipe.key);
        match set_site_runtime(paths, &name, &recipe.key, Some(&fit.to_string())) {
            Ok(()) => {
                tracing::info!("wrote {line} for site {name}, whose PHP {php} cannot run the default");
                written.push(Written {
                    key: recipe.key.clone(),
                    site: Some(name),
                    line,
                    version: fit.to_string(),
                });
            }
            Err(e) => tracing::warn!("could not pin {} for site {name}: {}", recipe.key, e.message),
        }
    }
    written
}

/// The PHP a site's root runs, as the shim resolves it.
fn site_php(paths: &Paths, yard: &YardConfig, sites: &SitesConfig, root: &Path) -> Option<PhpBuild> {
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let resolved: Result<_, YardError> =
        yard_core::shim::resolve_version(root, yard, sites, paths, &crate::node::read_pin, &canonical);
    resolved.ok().map(|(v, _)| v)
}

impl Written {
    /// What a person reads about the write: in an install's output and doctor's info line.
    pub fn describe(&self) -> String {
        match &self.site {
            None => format!(
                "wrote {} to yard.toml; yard runtime default {} <version> changes it",
                self.line, self.key
            ),
            Some(site) => format!(
                "wrote {} for site {site}, whose PHP cannot run the default; yard runtime use {} <version> --site {site} changes it",
                self.line, self.key
            ),
        }
    }
}

/// Where the record of writes stands; an install job takes it when it begins, so a default the
/// scan's reconcile writes while the install runs is still the job's to report.
pub async fn mark(reconciler: &crate::reconcile::Reconciler) -> usize {
    reconciler.state().await.defaults_written.len()
}

/// The reconcile an install job ends with (explicit-defaults spec §2.2): the fill-in may now
/// write a default or a pin, and the job's output says which: those for `key` since `since`.
pub async fn reconcile_after_install(
    job: &crate::jobs::JobCtx,
    reconciler: &crate::reconcile::Reconciler,
    since: usize,
    key: &str,
) -> Result<(), YardError> {
    reconciler.reconcile().await?;
    for w in written_by(&reconciler.state().await.defaults_written, since, key) {
        job.line(w.describe());
    }
    Ok(())
}

/// The writes for `key` after the first `since`.
fn written_by<'a>(all: &'a [Written], since: usize, key: &str) -> Vec<&'a Written> {
    all.iter().skip(since).filter(|w| w.key == key).collect()
}

#[cfg(test)]
mod tests {
    use super::{Written, written_by};

    fn w(key: &str, version: &str) -> Written {
        Written { key: key.into(), site: None, line: format!("{key} = {version:?}"), version: version.into() }
    }

    /// An install job reports what was written for its runtime since it began, even when the
    /// scan's reconcile wrote it before the job's own, and never another runtime's write.
    #[test]
    fn a_job_reports_its_runtimes_writes_since_it_began() {
        let all = vec![w("composer", "2.7.7"), w("node", "22.23.5"), w("composer", "2.11.2")];
        let mine: Vec<&str> = written_by(&all, 1, "composer").iter().map(|w| w.version.as_str()).collect();
        assert_eq!(mine, ["2.11.2"]);
        assert!(written_by(&all, 0, "php").is_empty());
    }

    /// A pin yardd wrote comes back after `unuse` while the PHP still cannot run the default,
    /// so the message names what moves it, not what removes it.
    #[test]
    fn a_written_pin_says_what_changes_it() {
        let w = Written {
            key: "composer".into(),
            site: Some("old".into()),
            line: "[runtimes] composer = \"2.2.32\"".into(),
            version: "2.2.32".into(),
        };
        let text = w.describe();
        assert!(text.contains("yard runtime use composer <version> --site old changes it"), "{text}");
        assert!(!text.contains("unuse"), "{text}");
    }
}
