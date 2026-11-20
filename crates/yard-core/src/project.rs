//! The `.yard` project file (project-file spec §4): how Yard serves the project it sits in,
//! from the project itself or from Yard's data root (managed-file spec §4).

use crate::config::located_error;
use crate::config::yard::{ExtName, parse_ext_name};
use crate::config::{ServicesConfig, SiteEntry, SitesConfig};
use crate::constraint::best_version;
use crate::node::{NodeSpec, parse_spec};
use crate::runtimes::version::VersionSpec;
use crate::services::engines::{EngineKey, Engines, instance_name, versioned_lines};
use crate::sites::detect_docroot;
use crate::{Paths, PhpBuild};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use toml::Spanned;
use yard_proto::{ErrorCode, Need, YardError};

/// The file's name, at the project root.
pub const FILE: &str = ".yard";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectFile {
    pub php: Option<PhpBuild>,
    /// The Node spec the project and every directory under it runs (M4c spec §5).
    pub node: Option<NodeSpec>,
    /// Relative to the project, and inside it.
    pub docroot: Option<PathBuf>,
    pub secure: Option<bool>,
    pub extensions: Vec<ExtName>,
    /// `[services]`: the engines the project needs, shared with every other project.
    pub services: BTreeMap<EngineKey, ServiceWant>,
    /// `[services] emailulator = true`: met by any emailulator Yard can reach (M4d).
    pub emailulator: bool,
    /// `[runtimes]`: a spec per runtime key (`composer = "2.2"`). A key no runtime defines is
    /// kept, and reported where it is used (runtimes spec §7.1).
    pub runtimes: BTreeMap<String, VersionSpec>,
}

/// What a `[services]` value asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceWant {
    /// A release line (`"8.4"`, `"17"`).
    Line(String),
    /// `true`: any instance of the engine.
    Default,
}

/// Where the `.yard` a site is served from lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// `<project>/.yard`, the project's own.
    Committed,
    /// `<data root>/sites/<name>/.yard`.
    Managed,
}

/// The `.yard` a site is served from.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub file: PathBuf,
    pub kind: FileKind,
    pub parsed: Result<ProjectFile, YardError>,
}

impl Loaded {
    /// The file's settings, when it could be read and parsed.
    pub fn ok(&self) -> Option<&ProjectFile> {
        self.parsed.as_ref().ok()
    }
}

/// A managed `.yard` that exists for a site but is not used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ignored {
    pub file: PathBuf,
    pub because: IgnoredBecause,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IgnoredBecause {
    /// The project has its own `.yard`, which always wins.
    Committed,
    /// Its `project` names another directory, or none.
    OtherProject(Option<PathBuf>),
}

/// The `.yard` each linked site is served from, by site name; a site without one has no
/// entry.
pub type Projects = BTreeMap<String, Loaded>;

/// By site name, a managed `.yard` that exists but is not used.
pub type IgnoredFiles = BTreeMap<String, Ignored>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    php: Option<PhpBuild>,
    node: Option<Spanned<String>>,
    docroot: Option<Spanned<PathBuf>>,
    secure: Option<bool>,
    #[serde(default)]
    extensions: Vec<Spanned<String>>,
    #[serde(default)]
    services: BTreeMap<Spanned<String>, Spanned<toml::Value>>,
    project: Option<Spanned<PathBuf>>,
    #[serde(default)]
    runtimes: BTreeMap<Spanned<String>, Spanned<toml::Value>>,
}

/// `PROJECT_FILE_INVALID` at the line at fault for a file that does not parse, has an
/// unknown key, a docroot outside the project or with a `$` nginx would expand, an
/// extension that is not a name, or a `[services]` entry that is not an engine with one of
/// its lines or `true`.
pub fn parse(text: &str, file: &Path) -> Result<ProjectFile, YardError> {
    parse_as(text, file, FileKind::Committed).map(|(parsed, _)| parsed)
}

/// A managed `.yard`: what [`parse`] accepts, plus `project`, the absolute path of the
/// directory it was written for (`None` when the file names none).
pub fn parse_managed(text: &str, file: &Path) -> Result<(ProjectFile, Option<PathBuf>), YardError> {
    parse_as(text, file, FileKind::Managed)
}

fn parse_as(text: &str, file: &Path, kind: FileKind) -> Result<(ProjectFile, Option<PathBuf>), YardError> {
    let invalid = |span, message: &str| {
        located_error(
            ErrorCode::ProjectFileInvalid,
            file,
            text,
            span,
            message,
            format!("edit {}", file.display()),
        )
    };
    let raw: Raw = toml::from_str(text).map_err(|e| invalid(e.span(), e.message()))?;
    let docroot = match raw.docroot {
        // A cloned repository must not be able to serve `/` or a sibling directory.
        Some(d) if !inside(d.get_ref()) => {
            let message =
                format!("docroot {:?} must be a path inside the project, such as \"public\"", d.get_ref());
            return Err(invalid(Some(d.span()), &message));
        }
        // nginx expands `$` in `root`: one site's file must not fail `nginx -t` for all.
        Some(d) if d.get_ref().to_string_lossy().chars().any(|c| c == '$' || c.is_control()) => {
            let message = format!("docroot {:?} cannot contain $ or control characters", d.get_ref());
            return Err(invalid(Some(d.span()), &message));
        }
        d => d.map(Spanned::into_inner),
    };
    let extensions = raw
        .extensions
        .into_iter()
        .map(|name| {
            parse_ext_name(name.get_ref())
                .map_err(|e| invalid(Some(name.span()), &format!("extensions: {}", e.message)))
        })
        .collect::<Result<_, _>>()?;
    let node = match raw.node {
        Some(n) => Some(parse_spec(n.get_ref()).map_err(|e| invalid(Some(n.span()), &format!("node: {e}")))?),
        None => None,
    };
    let (services, emailulator) = parse_services(raw.services, &invalid)?;
    let mut runtimes = BTreeMap::new();
    for (key, value) in raw.runtimes {
        let k = key.get_ref();
        if !crate::runtimes::recipe::runtime_key(k) {
            return Err(invalid(
                Some(key.span()),
                &format!("runtimes: {k:?} is not a runtime; a runtime is named like composer"),
            ));
        }
        if k == "php" || k == "node" {
            return Err(invalid(
                Some(key.span()),
                &format!("runtimes: write {k} at the top level, not under [runtimes]"),
            ));
        }
        let Some(text) = value.get_ref().as_str() else {
            return Err(invalid(
                Some(value.span()),
                &format!("runtimes.{k} must be a version in quotes, such as \"2.2\""),
            ));
        };
        let spec = VersionSpec::parse(text)
            .map_err(|e| invalid(Some(value.span()), &format!("runtimes.{k}: {e}")))?;
        runtimes.insert(key.into_inner(), spec);
    }
    let project = match (raw.project, kind) {
        (Some(p), FileKind::Committed) => {
            return Err(invalid(Some(p.span()), "project is only for a managed .yard"));
        }
        (Some(p), FileKind::Managed) if !p.get_ref().is_absolute() => {
            let message = format!("project {:?} must be an absolute path", p.get_ref());
            return Err(invalid(Some(p.span()), &message));
        }
        (p, _) => p.map(Spanned::into_inner),
    };
    Ok((
        ProjectFile {
            php: raw.php,
            node,
            docroot,
            secure: raw.secure,
            extensions,
            services,
            emailulator,
            runtimes,
        },
        project,
    ))
}

/// `[services]`: keys are engines, values a release line of that engine or `true`; and
/// `emailulator`, which takes only `true` or `false`, since it has one version that updates
/// itself.
fn parse_services(
    raw: BTreeMap<Spanned<String>, Spanned<toml::Value>>,
    invalid: &dyn Fn(Option<std::ops::Range<usize>>, &str) -> YardError,
) -> Result<(BTreeMap<EngineKey, ServiceWant>, bool), YardError> {
    let mut services = BTreeMap::new();
    let mut emailulator = false;
    for (key, value) in raw {
        let name = key.get_ref();
        if name == crate::emailulator::NAME {
            emailulator = match value.get_ref() {
                toml::Value::Boolean(b) => *b,
                _ => {
                    let message = "[services]: emailulator takes true: Yard does not choose its version";
                    return Err(invalid(Some(value.span()), message));
                }
            };
            continue;
        }
        // Whether an engine exists is the engine set's to say: an engine this Mac has no recipe
        // for is a need, never an invalid file (recipes spec §2). Only the key's spelling and,
        // for MySQL and PostgreSQL, the line are checked here.
        let engine =
            EngineKey::new(name).map_err(|e| invalid(Some(key.span()), &format!("[services]: {e}")))?;
        let lines = versioned_lines(name);
        let want = match value.get_ref() {
            toml::Value::Boolean(true) => ServiceWant::Default,
            toml::Value::String(line) if lines.is_some_and(|l| l.valid(line)) => {
                ServiceWant::Line(line.clone())
            }
            other => {
                let expected = match lines {
                    Some(l) => format!("a release line such as \"{}\", or true", l.default_line),
                    None => "true".to_string(),
                };
                let written = match other {
                    toml::Value::String(s) => format!("{s:?}"),
                    toml::Value::Integer(n) => n.to_string(),
                    toml::Value::Float(n) => n.to_string(),
                    toml::Value::Boolean(b) => b.to_string(),
                    _ => "that".to_string(),
                };
                return Err(invalid(
                    Some(value.span()),
                    &format!("[services]: {name} must be {expected}, not {written}"),
                ));
            }
        };
        services.insert(engine, want);
    }
    Ok((services, emailulator))
}

/// `docroot` as a `.yard` holds it: relative to `project`, with an absolute path under
/// `project` made relative and the project itself as `.`. `None` when it is outside.
pub fn relative_docroot(project: &Path, docroot: &str) -> Option<String> {
    let path = Path::new(docroot);
    let relative = if path.is_absolute() { path.strip_prefix(project).ok()? } else { path };
    if !inside(relative) {
        return None;
    }
    let relative = relative.to_string_lossy();
    Some(if relative.is_empty() { ".".to_string() } else { relative.into_owned() })
}

fn inside(path: &Path) -> bool {
    path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// What `file` asks for that is missing, for a site on `v`. `has_ext` says whether a
/// module is present for `v`; while `v` is not installed it can only know what
/// `yard.toml` manages, so every other listed extension is a need until PHP is there.
pub fn needs(
    paths: &Paths,
    file: &ProjectFile,
    v: &PhpBuild,
    installed: &[PhpBuild],
    has_ext: &dyn Fn(&str) -> bool,
) -> Vec<Need> {
    let php = v.to_string();
    let missing_php = (!installed.contains(v)).then(|| crate::php_builds::need(paths, v));
    let missing_exts = file
        .extensions
        .iter()
        .filter(|e| !has_ext(&e.module))
        .map(|e| Need::Extension { name: e.written.clone(), php: php.clone() });
    missing_php.into_iter().chain(missing_exts).collect()
}

/// The `[services]` entries of `file` with no instance in `services`. A line is met by
/// that exact instance, `true` by any instance of the engine. An engine `engines` does not know
/// is a need Yard cannot install: its recipe is missing on this Mac (recipes spec §2). The
/// engines Yard knows come first, in key order, then the unknown ones.
pub fn service_needs(file: &ProjectFile, services: &ServicesConfig, engines: &Engines) -> Vec<Need> {
    let (known, unknown): (Vec<_>, Vec<_>) =
        file.services.iter().partition(|(e, _)| engines.get(e.as_str()).is_some());
    let missing = known.into_iter().filter_map(|(engine, want)| {
        let (met, version) = match want {
            ServiceWant::Line(line) => (
                services.services.contains_key(&instance_name(engine.as_str(), Some(line))),
                Some(line.clone()),
            ),
            ServiceWant::Default => (services.services.values().any(|s| &s.engine == engine), None),
        };
        (!met).then(|| Need::Service { engine: engine.to_string(), version })
    });
    let unknown = unknown.into_iter().map(|(engine, _)| Need::Manual {
        what: format!("the {engine} service, which this Mac has no recipe for"),
        command: format!("add ~/.yard/engines/{engine}.toml"),
    });
    missing.chain(unknown).collect()
}

/// What `[services] emailulator = true` still needs: nothing while an emailulator is
/// reachable (its agent loaded, answering or not: a crashed mail catcher must not take the
/// site down); its installer, which Yard never runs, when the binary is not `found`; else
/// the service, whose add installs the agent (emailulator spec §8).
pub fn emailulator_need(file: &ProjectFile, reachable: bool, found: bool) -> Option<Need> {
    if !file.emailulator || reachable {
        return None;
    }
    Some(if found {
        Need::Service { engine: crate::emailulator::NAME.into(), version: None }
    } else {
        Need::Manual { what: crate::emailulator::NAME.into(), command: crate::emailulator::INSTALLER.into() }
    })
}

/// The first line `yard init --local` writes into the project.
pub const HEADER: &str = "# .yard: how Yard serves this project. Commit it.\n";

/// How the first line of a managed `.yard` starts.
pub const MANAGED_HEADER_PREFIX: &str = "# .yard for ";

/// The first line of the managed `.yard` `yard init` writes for `name`.
pub fn managed_header(name: &str) -> String {
    format!("{MANAGED_HEADER_PREFIX}{name}, kept by Yard outside the project.\n")
}

/// What `yard init` can tell about a project, never guessed (project-file spec §6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub php: Option<PhpBuild>,
    /// Relative to the project; `.` for its root.
    pub docroot: PathBuf,
    /// `None` leaves HTTPS to each teammate's `secure_by_default`.
    pub secure: Option<bool>,
    /// The site's own `node`, never `.nvmrc`'s, which the project already carries.
    pub node: Option<NodeSpec>,
    /// The site's own `[runtimes]` (`yard runtime use`).
    pub runtimes: BTreeMap<String, VersionSpec>,
}

/// `php`: the site's isolation, else the version that best meets `composer.json`'s
/// `require.php`, else none. `docroot`: the site's override, else the detected one.
/// `secure`: the site's own setting, else `true` under `secure_by_default`, else none, so
/// the file never changes how this machine serves the site. A docroot outside the project
/// is `INVALID_ARGUMENT`, since `.yard` cannot say it.
pub fn detect(
    entry: Option<&SiteEntry>,
    project: &Path,
    composer_json: Option<&str>,
    installed: &[PhpBuild],
    secure_by_default: bool,
    is_dir: &dyn Fn(&Path) -> bool,
) -> Result<Detected, YardError> {
    let php = entry.and_then(|e| e.php.clone()).or_else(|| {
        let json: serde_json::Value = serde_json::from_str(composer_json?).ok()?;
        best_version(json.get("require")?.get("php")?.as_str()?, installed).map(|(v, _)| v)
    });
    let absolute = match entry.and_then(|e| e.docroot.as_ref()) {
        Some(d) if d.is_absolute() => d.clone(),
        Some(d) => project.join(d),
        None => detect_docroot(project, is_dir),
    };
    let docroot = match absolute.strip_prefix(project) {
        Ok(rel) if rel.as_os_str().is_empty() => PathBuf::from("."),
        Ok(rel) if inside(rel) => rel.to_path_buf(),
        _ => {
            return Err(YardError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "the docroot {} is outside {}, which .yard cannot say",
                    absolute.display(),
                    project.display()
                ),
            )
            .with_hint("yard docroot <a path inside the project>"));
        }
    };
    let secure = entry.and_then(|e| e.secure).or(secure_by_default.then_some(true));
    let node = entry.and_then(|e| e.node.clone());
    let runtimes = entry.map(|e| e.runtimes.clone()).unwrap_or_default();
    Ok(Detected { php, docroot, secure, node, runtimes })
}

/// What `yard init` writes for `[services]`: one commented line per engine, since Yard does
/// not read `.env` to guess them (M4b spec §9). The user uncomments what the project needs.
const SERVICES_BLOCK: &str = "\n# [services]\n# mysql = \"8.4\"\n# postgres = \"17\"\n# redis = true\n# minio = true\n# emailulator = true\n";

/// A new `.yard`. `secure` is written only when detected: absent, HTTPS follows each
/// teammate's `secure_by_default`.
pub fn render(d: &Detected) -> String {
    format!("{HEADER}{}{}{SERVICES_BLOCK}", render_keys(d), render_runtimes(d))
}

/// A new managed `.yard` for the site `name`, written for the directory `project` (as
/// `sites.toml` spells it): what [`render`] writes, under the managed header, with
/// `project` after the detected keys.
pub fn render_managed(name: &str, project: &Path, d: &Detected) -> String {
    let project = toml_edit::Value::from(project.display().to_string());
    format!(
        "{}{}project = {project}\n{}{SERVICES_BLOCK}",
        managed_header(name),
        render_keys(d),
        render_runtimes(d)
    )
}

/// `[runtimes]`, after every top-level key, when the site has any.
fn render_runtimes(d: &Detected) -> String {
    if d.runtimes.is_empty() {
        return String::new();
    }
    // A key from sites.toml can be any TOML key: quote it when it is not bare.
    let lines: String = d
        .runtimes
        .iter()
        .map(|(k, spec)| format!("{} = \"{spec}\"\n", toml_edit::Key::new(k.as_str()).display_repr()))
        .collect();
    format!("\n[runtimes]\n{lines}")
}

fn render_keys(d: &Detected) -> String {
    let mut out = String::new();
    if let Some(v) = &d.php {
        out.push_str(&format!("php = \"{v}\"\n"));
    }
    if let Some(spec) = &d.node {
        out.push_str(&format!("node = \"{spec}\"\n"));
    }
    out.push_str(&format!("docroot = {}\n", toml_edit::Value::from(d.docroot.display().to_string())));
    if let Some(on) = d.secure {
        out.push_str(&format!("secure = {on}\n"));
    }
    out
}

fn edit_doc(text: &str) -> Result<toml_edit::DocumentMut, YardError> {
    text.parse().map_err(|e: toml_edit::TomlError| {
        YardError::new(ErrorCode::ProjectFileInvalid, format!(".yard does not parse: {}", e.message()))
            .with_hint("fix it first, or delete it and run yard init")
    })
}

/// `text` with `project` set to `project`, keeping every other key and comment.
pub fn set_project(text: &str, project: &Path) -> Result<String, YardError> {
    let mut doc = edit_doc(text)?;
    doc["project"] = toml_edit::value(project.display().to_string());
    Ok(doc.to_string())
}

/// A managed `.yard` as the project's own: without `project`, and under the committed
/// header instead of the managed one. Every other key and comment is kept.
pub fn to_committed(text: &str) -> Result<String, YardError> {
    let mut doc = edit_doc(text)?;
    doc.remove("project");
    let text = doc.to_string();
    Ok(match text.strip_prefix(MANAGED_HEADER_PREFIX) {
        Some(rest) => format!("{HEADER}{}", rest.split_once('\n').map_or("", |(_, after)| after)),
        None if text.starts_with(HEADER) => text,
        None => format!("{HEADER}{text}"),
    })
}

/// `existing` with the keys detection produced written over, keeping every other key and
/// comment: `php`, `node` and `secure` only when detected, `docroot` always.
pub fn rewrite(existing: &str, d: &Detected) -> Result<String, YardError> {
    let mut doc = edit_doc(existing)?;
    if let Some(v) = &d.php {
        doc["php"] = toml_edit::value(v.to_string());
    }
    if let Some(spec) = &d.node {
        doc["node"] = toml_edit::value(spec.to_string());
    }
    doc["docroot"] = toml_edit::value(d.docroot.display().to_string());
    if let Some(on) = d.secure {
        doc["secure"] = toml_edit::value(on);
    }
    if !d.runtimes.is_empty() && !doc.contains_key("runtimes") {
        doc["runtimes"] = toml_edit::table();
    }
    for (k, spec) in &d.runtimes {
        doc["runtimes"][k.as_str()] = toml_edit::value(spec.to_string());
    }
    Ok(doc.to_string())
}

/// The `.yard` each linked site is served from, and the managed files that are not used
/// (managed-file spec §4). `read` gives `None` when there is no file, and an error when
/// there is one Yard cannot read. The project's own `.yard` wins as soon as `read` finds
/// anything there, usable or not; else the site's managed file, while its `project` is
/// the site's `path` exactly. A managed file that does not parse is the site's error.
pub fn load(
    sites: &SitesConfig,
    paths: &Paths,
    read: &dyn Fn(&Path) -> Option<Result<String, YardError>>,
) -> (Projects, IgnoredFiles) {
    let mut projects = Projects::new();
    let mut ignored = IgnoredFiles::new();
    for (name, entry) in sites.sites.iter().filter(|(name, _)| crate::sites::is_site_name(name)) {
        let Some(path) = entry.path.as_ref() else { continue };
        let committed = path.join(FILE);
        let managed = paths.managed_project_file(name);
        if let Some(text) = read(&committed) {
            let parsed = text.and_then(|text| parse(&text, &committed));
            projects.insert(name.clone(), Loaded { file: committed, kind: FileKind::Committed, parsed });
            if read(&managed).is_some() {
                ignored.insert(name.clone(), Ignored { file: managed, because: IgnoredBecause::Committed });
            }
            continue;
        }
        let Some(text) = read(&managed) else { continue };
        match text.and_then(|text| parse_managed(&text, &managed)) {
            Ok((parsed, Some(project))) if project == *path => {
                projects.insert(
                    name.clone(),
                    Loaded { file: managed, kind: FileKind::Managed, parsed: Ok(parsed) },
                );
            }
            Ok((_, project)) => {
                ignored.insert(
                    name.clone(),
                    Ignored { file: managed, because: IgnoredBecause::OtherProject(project) },
                );
            }
            Err(e) => {
                projects
                    .insert(name.clone(), Loaded { file: managed, kind: FileKind::Managed, parsed: Err(e) });
            }
        }
    }
    (projects, ignored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Paths;
    use crate::config::SiteEntry;
    use crate::config::sites::parse_sites;
    use crate::node::NodeSpec;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use yard_proto::{ErrorCode, Need, YardError};

    const FILE: &str = "/code/eepower/.yard";

    fn parse_ok(text: &str) -> ProjectFile {
        parse(text, Path::new(FILE)).unwrap()
    }

    fn modules(file: &ProjectFile) -> Vec<&str> {
        file.extensions.iter().map(|e| e.module.as_str()).collect()
    }

    #[test]
    fn parses_every_key() {
        let f = parse_ok(
            "# .yard: how Yard serves this project. Commit it.\nphp = \"7.3\"\ndocroot = \"public\"\nsecure = true\nextensions = [\"redis\", \"imagick\"]\n",
        );
        assert_eq!(f.php, Some("7.3".parse().unwrap()));
        assert_eq!(f.docroot, Some(PathBuf::from("public")));
        assert_eq!(f.secure, Some(true));
        assert_eq!(modules(&f), ["redis", "imagick"]);
    }

    #[test]
    fn empty_file_is_all_defaults() {
        assert_eq!(parse_ok(""), ProjectFile::default());
    }

    #[test]
    fn unknown_key_names_file_and_line() {
        let e = parse("php = \"7.3\"\nnodejs = \"20\"\n", Path::new(FILE)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert_eq!(e.data.as_ref().unwrap()["line"], 2);
        assert!(e.message.contains("nodejs") && e.message.contains(FILE), "{}", e.message);
        assert_eq!(e.hint.as_deref(), Some(format!("edit {FILE}").as_str()));
    }

    #[test]
    fn node_key_parses_and_a_bad_one_names_its_line() {
        let f = parse_ok("php = \"7.3\"\nnode = \"16.14.0\"\n");
        assert_eq!(f.node, Some(crate::node::parse_spec("16.14.0").unwrap()));
        let e = parse("php = \"7.3\"\nnode = \"latest\"\n", Path::new(FILE)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert_eq!(e.data.as_ref().unwrap()["line"], 2);
        assert!(e.message.contains("latest"), "{}", e.message);
    }

    #[test]
    fn runtimes_table_parses() {
        let f = parse_ok("[runtimes]\ncomposer = \"2.2\"\n");
        assert_eq!(f.runtimes.len(), 1);
        assert_eq!(f.runtimes["composer"].to_string(), "2.2");
    }

    /// A runtime key is a recipe key (`[a-z][a-z0-9-]*`), so a hostile `.yard` cannot put
    /// control characters into what `yard info` prints; the message escapes what it quotes.
    #[test]
    fn a_runtime_key_that_is_not_a_recipe_key_is_invalid() {
        for key in [r#""\u001b]8;;x\u0007y""#, "Composer", r#""a b""#] {
            let e = parse(&format!("[runtimes]\n{key} = \"2\"\n"), Path::new(FILE)).unwrap_err();
            assert_eq!(e.code, ErrorCode::ProjectFileInvalid, "{key}");
            assert!(!e.message.contains('\u{1b}') && !e.message.contains('\u{7}'), "{:?}", e.message);
        }
    }

    /// toml's own messages quote an unknown key as it is written, control characters and all.
    #[test]
    fn an_unknown_key_with_control_characters_is_escaped() {
        let e = parse("\"\\u001b]0;pwn\\u0007\" = 1\n", Path::new(FILE)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert!(!e.message.chars().any(char::is_control), "{:?}", e.message);
        assert!(e.message.contains("unknown field"), "{:?}", e.message);
    }

    #[test]
    fn a_runtime_value_with_control_characters_is_quoted_escaped() {
        let e = parse("[runtimes]\ncomposer = \"\\u001b]8;;x\\u0007y\"\n", Path::new(FILE)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert!(!e.message.contains('\u{1b}') && !e.message.contains('\u{7}'), "{:?}", e.message);
    }

    #[test]
    fn php_or_node_under_runtimes_is_invalid() {
        for key in ["php", "node"] {
            let e = parse(&format!("[runtimes]\n{key} = \"8.4\"\n"), Path::new(FILE)).unwrap_err();
            assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
            assert!(e.message.contains(&format!("write {key} at the top level")), "{}", e.message);
        }
    }

    #[test]
    fn a_bad_runtime_spec_names_its_line() {
        let e = parse("[runtimes]\ncomposer = \"^2\"\n", Path::new(FILE)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert_eq!(e.data.as_ref().unwrap()["line"], 2);
        assert!(e.message.contains("composer"), "{}", e.message);
    }

    #[test]
    fn an_unknown_runtime_key_is_kept() {
        let f = parse_ok("[runtimes]\nbun = \"1\"\n");
        assert_eq!(f.runtimes["bun"].to_string(), "1");
    }

    #[test]
    fn a_runtime_value_must_be_a_string() {
        let e = parse("[runtimes]\ncomposer = 2\n", Path::new(FILE)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert_eq!(e.data.as_ref().unwrap()["line"], 2);
    }

    #[test]
    fn managed_files_take_runtimes_too() {
        let (f, _) =
            parse_managed("project = \"/code/shop\"\n[runtimes]\ncomposer = \"2\"\n", Path::new(FILE))
                .unwrap();
        assert_eq!(f.runtimes["composer"].to_string(), "2");
    }

    #[test]
    fn init_moves_site_runtimes_into_the_file() {
        let mut runtimes = BTreeMap::new();
        runtimes.insert("composer".to_string(), crate::runtimes::version::VersionSpec::parse("2.2").unwrap());
        let entry = SiteEntry { runtimes, ..Default::default() };
        let d = detect(Some(&entry), Path::new("/p"), None, &[], false, &|_: &Path| false).unwrap();
        assert!(render(&d).contains("[runtimes]\ncomposer = \"2.2\"\n"), "{}", render(&d));
        let managed = render_managed("shop", Path::new("/p"), &d);
        let (f, project) = parse_managed(&managed, Path::new(FILE)).unwrap();
        assert_eq!(
            (f.runtimes["composer"].to_string(), project),
            ("2.2".to_string(), Some(PathBuf::from("/p")))
        );
        let back = parse(&rewrite("php = \"8.4\"\n", &d).unwrap(), Path::new(FILE)).unwrap();
        assert_eq!(back.runtimes["composer"].to_string(), "2.2");
    }

    #[test]
    fn unsupported_php_is_invalid() {
        let e = parse("php = \"5.6\"\n", Path::new(FILE)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert!(e.message.contains("7.0–8.5"), "{}", e.message);
    }

    #[test]
    fn docroot_must_stay_inside_the_project() {
        for bad in ["/", "/etc", "../other", "public/../../x"] {
            let e = parse(&format!("php = \"8.4\"\ndocroot = {bad:?}\n"), Path::new(FILE)).unwrap_err();
            assert_eq!(e.code, ErrorCode::ProjectFileInvalid, "{bad}");
            assert_eq!(e.data.unwrap()["line"], 2, "{bad}");
        }
        for ok in [".", "public", "web/dist"] {
            assert_eq!(parse_ok(&format!("docroot = {ok:?}\n")).docroot, Some(PathBuf::from(ok)));
        }
    }

    #[test]
    fn docroot_cannot_name_an_nginx_variable() {
        // nginx expands `$` inside `root`, so one site's file would fail `nginx -t` for all.
        for bad in ["public$foo", "x$http_host", "pub\tlic", "pub\nlic"] {
            let e = parse(&format!("docroot = {bad:?}\n"), Path::new(FILE)).unwrap_err();
            assert_eq!(e.code, ErrorCode::ProjectFileInvalid, "{bad:?}");
        }
    }

    #[test]
    fn extensions_are_names_not_paths() {
        for bad in ["/x/redis.so", "redis.so", "../x"] {
            let e = parse(&format!("extensions = [{bad:?}]\n"), Path::new(FILE)).unwrap_err();
            assert_eq!(e.code, ErrorCode::ProjectFileInvalid, "{bad}");
        }
        let f = parse_ok("extensions = [\"xdebug-2.9.8\"]\n");
        assert_eq!(modules(&f), ["xdebug"]);
        assert_eq!(f.extensions[0].written, "xdebug-2.9.8");
    }

    #[test]
    fn needs_table() {
        let v = |s: &str| s.parse::<crate::PhpBuild>().unwrap();
        let file = parse_ok("php = \"7.3\"\nextensions = [\"redis\"]\n");
        let php = Need::Php { php: "7.3".into() };
        let redis = Need::Extension { name: "redis".into(), php: "7.3".into() };
        // Missing PHP: what yard.toml manages for it is known, compiled-in modules are not.
        assert_eq!(
            needs(&crate::Paths::new("/r"), &file, &v("7.3"), &[v("8.4")], &|_| false),
            [php.clone(), redis.clone()]
        );
        assert_eq!(needs(&crate::Paths::new("/r"), &file, &v("7.3"), &[v("8.4")], &|m| m == "redis"), [php]);
        assert_eq!(needs(&crate::Paths::new("/r"), &file, &v("7.3"), &[v("7.3")], &|m| m == "redis"), []);
        assert_eq!(needs(&crate::Paths::new("/r"), &file, &v("7.3"), &[v("7.3")], &|_| false), [redis]);
        let pinned = parse_ok("extensions = [\"xdebug-2.9.8\"]\n");
        assert_eq!(
            needs(&crate::Paths::new("/r"), &pinned, &v("8.4"), &[v("8.4")], &|_| false),
            [Need::Extension { name: "xdebug-2.9.8".into(), php: "8.4".into() }]
        );
        assert_eq!(needs(&crate::Paths::new("/r"), &pinned, &v("8.4"), &[v("8.4")], &|m| m == "xdebug"), []);
    }

    fn v(s: &str) -> crate::PhpBuild {
        s.parse().unwrap()
    }

    /// A build of the user's own that is not there is theirs to write, not Yard's to install.
    #[test]
    fn a_missing_path_build_is_a_manual_need() {
        let file = parse_ok("php = \"8.4-asan\"\n");
        assert_eq!(
            needs(&crate::Paths::new("/r"), &file, &v("8.4-asan"), &[v("8.4")], &|_| true),
            [Need::Manual {
                what: "PHP 8.4-asan".into(),
                command: "write ~/.yard/runtimes/php/8.4-asan.toml".into()
            }]
        );
        assert_eq!(
            needs(&crate::Paths::new("/r"), &file, &v("8.4-zts"), &[v("8.4")], &|_| true),
            [Need::Php { php: "8.4-zts".into() }]
        );
    }
    /// A build whose file is there failed Yard's check: the page sends the user to doctor,
    /// not to write a file they already have.
    #[test]
    fn a_path_build_that_failed_its_check_points_at_doctor() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::Paths::new(dir.path());
        std::fs::create_dir_all(paths.php_build_files_dir()).unwrap();
        std::fs::write(paths.php_build_files_dir().join("8.4-asan.toml"), "").unwrap();
        assert_eq!(
            crate::php_builds::need(&paths, &v("8.4-asan")),
            Need::Manual {
                what: "PHP 8.4-asan, whose build failed Yard's check,".into(),
                command: "yard doctor".into()
            }
        );
        let other = crate::Paths::new(dir.path().join("none"));
        let need = crate::php_builds::need(&other, &v("8.4-asan"));
        assert!(matches!(&need, Need::Manual { command, .. } if command.starts_with("write ")), "{need:?}");
    }

    fn service_err(text: &str) -> YardError {
        parse(text, Path::new(FILE)).unwrap_err()
    }

    #[test]
    fn project_services_parse() {
        let f = parse_ok(
            "php = \"8.4\"\n\n[services]\nmysql = \"8.4\"\nredis = true\npostgres = \"17\"\nminio = true\n",
        );
        let k = |s: &str| EngineKey::new(s).unwrap();
        assert_eq!(
            f.services,
            BTreeMap::from([
                (k("mysql"), ServiceWant::Line("8.4".into())),
                (k("postgres"), ServiceWant::Line("17".into())),
                (k("redis"), ServiceWant::Default),
                (k("minio"), ServiceWant::Default),
            ])
        );
        assert_eq!(parse_ok("[services]\n").services, BTreeMap::new());
        assert_eq!(parse_ok("").services, BTreeMap::new());
        assert_eq!(parse_ok("[services]\nmysql = true\n").services[&k("mysql")], ServiceWant::Default);
    }

    #[test]
    fn project_services_reject_what_the_spec_rejects() {
        let cases = [
            ("redis = \"8\"", "redis"),
            ("mysql = \"latest\"", "mysql"),
            ("mysql = \"8.4.13\"", "mysql"),
            ("postgres = \"17.2\"", "postgres"),
            ("mysql = 8.4", "mysql"),
            ("postgres = 17", "postgres"),
            ("minio = false", "minio"),
            ("mysql = false", "mysql"),
            ("mysql = { version = \"8.4\" }", "mysql"),
            ("Mongo = true", "Mongo"),
            ("mongo = \"7\"", "mongo"),
        ];
        for (line, key) in cases {
            let e = service_err(&format!("php = \"8.4\"\n\n[services]\n{line}\n"));
            assert_eq!(e.code, ErrorCode::ProjectFileInvalid, "{line}");
            assert_eq!(e.data.as_ref().unwrap()["line"], 4, "{line}: {}", e.message);
            assert!(e.message.contains(key) && e.message.contains(FILE), "{line}: {}", e.message);
            assert_eq!(e.hint.as_deref(), Some(format!("edit {FILE}").as_str()), "{line}");
        }
        // The line at fault is the entry's, not the table's.
        let e = service_err("[services]\nmysql = \"8.4\"\nredis = \"8\"\n");
        assert_eq!(e.data.as_ref().unwrap()["line"], 3);
        // A scalar where the table goes.
        assert_eq!(service_err("services = \"mysql\"\n").code, ErrorCode::ProjectFileInvalid);
    }

    #[test]
    fn project_unknown_engine_parses() {
        // Recipes are per machine and a .yard is committed: an engine this Mac lacks is a need,
        // never an invalid file, so the shims keep running (recipes spec §2).
        let f = parse_ok("php = \"8.4\"\n\n[services]\nsoketi = true\n");
        assert_eq!(f.services[&EngineKey::new("soketi").unwrap()], ServiceWant::Default);
    }

    #[test]
    fn project_line_on_unversioned_is_invalid() {
        let e = service_err("[services]\nredis = \"7\"\n");
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert!(e.message.contains("redis must be true"), "{}", e.message);
    }

    #[test]
    fn unknown_engine_is_a_manual_need() {
        let f = parse_ok("[services]\nsoketi = true\nredis = true\n");
        let engines = crate::services::engines::Engines::builtin();
        let needs = service_needs(&f, &ServicesConfig::default(), &engines);
        assert_eq!(
            needs,
            [
                Need::Service { engine: "redis".into(), version: None },
                Need::Manual {
                    what: "the soketi service, which this Mac has no recipe for".into(),
                    command: "add ~/.yard/engines/soketi.toml".into(),
                },
            ]
        );
    }

    #[test]
    fn emailulator_takes_only_true() {
        assert!(parse_ok("[services]\nemailulator = true\n").emailulator);
        assert!(!parse_ok("[services]\nemailulator = false\n").emailulator);
        assert!(!parse_ok("[services]\nredis = true\n").emailulator);
        // It is not an engine: no instance of it is a service need.
        assert!(parse_ok("[services]\nemailulator = true\n").services.is_empty());
        for value in ["\"0.1\"", "\"0.1.3\"", "1"] {
            let e = service_err(&format!("php = \"8.4\"\n\n[services]\nemailulator = {value}\n"));
            assert_eq!(e.code, ErrorCode::ProjectFileInvalid, "{value}");
            assert_eq!(e.data.as_ref().unwrap()["line"], 4, "{value}");
            assert!(
                e.message.contains("emailulator takes true: Yard does not choose its version"),
                "{value}: {}",
                e.message
            );
        }
        // An engine with no recipe here is a need, not an error (recipes spec §2).
        assert!(
            parse_ok("[services]\nmongo = true\n").services.contains_key(&EngineKey::new("mongo").unwrap())
        );
    }

    #[test]
    fn emailulator_need_table() {
        let wants = parse_ok("[services]\nemailulator = true\n");
        let manual =
            Need::Manual { what: "emailulator".into(), command: crate::emailulator::INSTALLER.into() };
        let service = Need::Service { engine: "emailulator".into(), version: None };
        // (reachable, found) → need
        assert_eq!(emailulator_need(&wants, true, true), None);
        assert_eq!(emailulator_need(&wants, false, false), Some(manual));
        assert_eq!(emailulator_need(&wants, false, true), Some(service));
        assert_eq!(emailulator_need(&ProjectFile::default(), false, false), None);
    }

    #[test]
    fn init_comments_emailulator() {
        let detected =
            Detected { php: None, docroot: ".".into(), secure: None, node: None, runtimes: BTreeMap::new() };
        let text = render(&detected);
        assert!(text.lines().any(|l| l == "# emailulator = true"), "{text}");
        // Uncommenting the table and that line parses.
        let uncommented =
            text.replace("# [services]", "[services]").replace("# emailulator = true", "emailulator = true");
        assert!(parse_ok(&uncommented).emailulator, "{uncommented}");
    }

    #[test]
    fn service_needs_table() {
        let services = |text: &str| {
            crate::config::services::parse_services(Some(text), Path::new("/r/services.toml")).unwrap()
        };
        let mysql_80 = services(
            "[services.\"mysql-8.0\"]\nengine = \"mysql\"\nversion = \"8.0\"\nformula = \"mysql@8.0\"\n",
        );
        let none = ServicesConfig::default();
        let engines = Engines::builtin();
        let want = |text: &str| parse_ok(text);
        let need = |engine: &str, version: Option<&str>| Need::Service {
            engine: engine.into(),
            version: version.map(Into::into),
        };
        assert_eq!(
            service_needs(&want("[services]\nmysql = \"8.4\"\n"), &mysql_80, &engines),
            [need("mysql", Some("8.4"))]
        );
        assert_eq!(service_needs(&want("[services]\nmysql = \"8.0\"\n"), &mysql_80, &engines), []);
        assert_eq!(service_needs(&want("[services]\nmysql = true\n"), &mysql_80, &engines), []);
        assert_eq!(
            service_needs(&want("[services]\nredis = true\n"), &none, &engines),
            [need("redis", None)]
        );
        assert_eq!(
            service_needs(&want("[services]\npostgres = true\n"), &mysql_80, &engines),
            [need("postgres", None)]
        );
        // A stopped instance still meets the need (spec 9).
        let stopped = services("[services.redis]\nengine = \"redis\"\nformula = \"redis\"\nstopped = true\n");
        assert_eq!(service_needs(&want("[services]\nredis = true\n"), &stopped, &engines), []);
        // Several at once come out in key order.
        assert_eq!(
            service_needs(
                &want("[services]\nminio = true\nredis = true\nmysql = \"8.4\"\n"),
                &none,
                &engines
            ),
            [need("minio", None), need("mysql", Some("8.4")), need("redis", None)]
        );
        assert_eq!(service_needs(&ProjectFile::default(), &none, &engines), []);
    }

    /// Spec §9's last bullet: one commented line per engine, since Yard does not read `.env`.
    const BLOCK: &str = "\n# [services]\n# mysql = \"8.4\"\n# postgres = \"17\"\n# redis = true\n# minio = true\n# emailulator = true\n";

    #[test]
    fn render_for_eepower() {
        let d = Detected {
            php: Some(v("7.3")),
            docroot: "public".into(),
            secure: None,
            node: None,
            runtimes: BTreeMap::new(),
        };
        assert_eq!(
            render(&d),
            format!(
                "# .yard: how Yard serves this project. Commit it.\nphp = \"7.3\"\ndocroot = \"public\"\n{BLOCK}"
            )
        );
        let off = Detected {
            php: None,
            docroot: ".".into(),
            secure: Some(false),
            node: None,
            runtimes: BTreeMap::new(),
        };
        assert!(
            render(&off).ends_with(&format!("docroot = \".\"\nsecure = false\n{BLOCK}")),
            "{}",
            render(&off)
        );
        let d = Detected {
            php: None,
            docroot: ".".into(),
            secure: Some(true),
            node: None,
            runtimes: BTreeMap::new(),
        };
        assert_eq!(
            render(&d),
            format!(
                "# .yard: how Yard serves this project. Commit it.\ndocroot = \".\"\nsecure = true\n{BLOCK}"
            )
        );
        // The block is all comments: it parses and asks for nothing.
        assert_eq!(parse(&render(&d), Path::new(FILE)).unwrap().services, BTreeMap::new());
        // Uncommenting it is what the user does next.
        let on = render(&d)
            .replace("# [services]", "[services]")
            .replace("# mysql", "mysql")
            .replace("# redis", "redis");
        let f = parse(&on, Path::new(FILE)).unwrap();
        assert_eq!(f.services[&EngineKey::new("mysql").unwrap()], ServiceWant::Line("8.4".into()));
        assert_eq!(f.services[&EngineKey::new("redis").unwrap()], ServiceWant::Default);
    }

    #[test]
    fn detect_table() {
        let dirs = ["/p/public"];
        let is_dir = |p: &Path| dirs.iter().any(|d| Path::new(d) == p);
        let project = Path::new("/p");
        let composer = Some(r#"{"require": {"php": "^7.3"}}"#);
        // Isolation wins over composer.json.
        let entry = SiteEntry { php: Some(v("7.1")), ..Default::default() };
        let d = detect(Some(&entry), project, composer, &[v("7.1")], false, &is_dir).unwrap();
        assert_eq!(
            d,
            Detected {
                php: Some(v("7.1")),
                docroot: "public".into(),
                secure: None,
                node: None,
                runtimes: BTreeMap::new()
            }
        );
        // composer.json: the lowest supported fit when none installed fits.
        let d = detect(None, project, composer, &[v("8.4")], false, &is_dir).unwrap();
        assert_eq!(d.php, Some(v("7.3")));
        assert_eq!(detect(None, project, None, &[v("8.4")], false, &is_dir).unwrap().php, None);
        // The root is the docroot when there is no public/web/public_html.
        let d = detect(None, Path::new("/q"), None, &[], true, &is_dir).unwrap();
        assert_eq!((d.docroot, d.secure), (PathBuf::from("."), Some(true)));
        // Overrides: relative kept, absolute inside made relative, outside refused.
        let over = |d: &str| SiteEntry { docroot: Some(d.into()), secure: Some(false), ..Default::default() };
        // An explicit unsecure under secure_by_default is kept, so serving does not change.
        let d = detect(Some(&over("web")), project, None, &[], true, &is_dir).unwrap();
        assert_eq!((d.docroot, d.secure), (PathBuf::from("web"), Some(false)));
        assert_eq!(
            detect(Some(&over("/p/dist")), project, None, &[], false, &is_dir).unwrap().docroot,
            PathBuf::from("dist")
        );
        for outside in ["/elsewhere/www", "../x"] {
            let e = detect(Some(&over(outside)), project, None, &[], false, &is_dir).unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidArgument, "{outside}");
        }
    }

    #[test]
    fn render_and_rewrite_carry_node() {
        let d = Detected {
            php: Some(v("7.4")),
            docroot: "public".into(),
            secure: None,
            node: Some(NodeSpec::Major(16)),
            runtimes: BTreeMap::new(),
        };
        assert!(render(&d).contains("php = \"7.4\"\nnode = \"16\"\ndocroot"), "{}", render(&d));
        let none = Detected { node: None, ..d.clone() };
        let kept = parse(&rewrite("node = \"18\"\n", &none).unwrap(), Path::new(FILE)).unwrap();
        assert_eq!(kept.node, Some(NodeSpec::Major(18)));
        let set = parse(&rewrite("node = \"18\"\n", &d).unwrap(), Path::new(FILE)).unwrap();
        assert_eq!(set.node, Some(NodeSpec::Major(16)));
    }

    /// A runtime key from `sites.toml` can be any TOML key; one that is not bare must come
    /// out quoted, or the file `yard init` writes would not parse.
    #[test]
    fn render_quotes_a_runtime_key_that_is_not_bare() {
        let mut runtimes = BTreeMap::new();
        runtimes.insert("my tool".to_string(), VersionSpec::parse("1").unwrap());
        runtimes.insert("composer".to_string(), VersionSpec::parse("2.2").unwrap());
        let d = Detected { php: None, docroot: ".".into(), secure: None, node: None, runtimes };
        for text in [render(&d), render_managed("ee", Path::new("/code/ee"), &d)] {
            assert!(text.contains("\ncomposer = \"2.2\"\n"), "{text}");
            let doc: toml::Table = text.parse().unwrap_or_else(|e| panic!("{e}\n{text}"));
            assert_eq!(doc["runtimes"]["my tool"].as_str(), Some("1"), "{text}");
        }
    }

    #[test]
    fn detect_takes_node_from_the_site_only() {
        let is_dir = |_: &Path| false;
        let entry = SiteEntry { node: Some(NodeSpec::Major(16)), ..Default::default() };
        let d = detect(Some(&entry), Path::new("/p"), None, &[], false, &is_dir).unwrap();
        assert_eq!(d.node, Some(NodeSpec::Major(16)));
        assert_eq!(detect(None, Path::new("/p"), None, &[], false, &is_dir).unwrap().node, None);
    }

    #[test]
    fn rewrite_keeps_extensions_and_comments() {
        let existing = "# ours\nphp = \"7.1\" # legacy\nextensions = [\"redis\"]\ndocroot = \"web\"\n";
        let d = Detected {
            php: Some(v("7.3")),
            docroot: "public".into(),
            secure: None,
            node: None,
            runtimes: BTreeMap::new(),
        };
        let out = rewrite(existing, &d).unwrap();
        let f = parse(&out, Path::new(FILE)).unwrap();
        assert_eq!((f.php.clone(), f.docroot.as_deref()), (Some(v("7.3")), Some(Path::new("public"))));
        assert_eq!(modules(&f), ["redis"]);
        assert!(out.starts_with("# ours\n"), "{out}");
        // A key detection does not produce is kept.
        let kept = rewrite(
            "php = \"7.1\"\nsecure = true\n",
            &Detected { php: None, docroot: ".".into(), secure: None, node: None, runtimes: BTreeMap::new() },
        )
        .unwrap();
        let f = parse(&kept, Path::new(FILE)).unwrap();
        assert_eq!((f.php, f.secure), (Some(v("7.1")), Some(true)));
        let off = Detected {
            php: None,
            docroot: ".".into(),
            secure: Some(false),
            node: None,
            runtimes: BTreeMap::new(),
        };
        let f = parse(&rewrite("secure = true\n", &off).unwrap(), Path::new(FILE)).unwrap();
        assert_eq!(f.secure, Some(false));
        assert_eq!(rewrite("php = [", &d).unwrap_err().code, ErrorCode::ProjectFileInvalid);
    }

    #[test]
    fn load_reads_only_linked_sites() {
        let sites = parse_sites(
            Some(
                "[sites.api]\nproxy = \"http://127.0.0.1:3000\"\n[sites.bare]\npath = \"/code/bare\"\n[sites.ee]\npath = \"/code/ee\"\n",
            ),
            Path::new("/r/sites.toml"),
        )
        .unwrap();
        let files = BTreeMap::from([
            (PathBuf::from("/code/ee/.yard"), "php = \"7.3\"\n".to_string()),
            (PathBuf::from("/code/.yard"), "php = \"7.1\"\n".to_string()),
        ]);
        let (projects, ignored) = load(&sites, &Paths::new("/r"), &|p: &Path| files.get(p).cloned().map(Ok));
        assert_eq!(projects.keys().collect::<Vec<_>>(), ["ee"]);
        assert_eq!(projects["ee"].ok().unwrap().php, Some("7.3".parse().unwrap()));
        assert!(ignored.is_empty());
    }

    const MANAGED: &str = "/r/sites/ee/.yard";

    #[test]
    fn project_key_is_only_for_a_managed_file() {
        let e = parse("project = \"/code/ee\"\n", Path::new(FILE)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert_eq!(e.data.as_ref().unwrap()["line"], 1);
        assert!(e.message.contains("project is only for a managed .yard"), "{}", e.message);
        let (f, project) =
            parse_managed("php = \"7.3\"\nproject = \"/code/ee\"\n", Path::new(MANAGED)).unwrap();
        assert_eq!((f.php, project), (Some(v("7.3")), Some(PathBuf::from("/code/ee"))));
        let (_, none) = parse_managed("php = \"7.3\"\n", Path::new(MANAGED)).unwrap();
        assert_eq!(none, None);
        let e = parse_managed("project = \"code/ee\"\n", Path::new(MANAGED)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert!(e.message.contains(MANAGED), "{}", e.message);
    }

    type Files = BTreeMap<PathBuf, Result<String, YardError>>;

    fn load_files(sites_toml: &str, files: &Files) -> (Projects, IgnoredFiles) {
        let sites = parse_sites(Some(sites_toml), Path::new("/r/sites.toml")).unwrap();
        load(&sites, &Paths::new("/r"), &|p: &Path| files.get(p).cloned())
    }

    fn managed(project: &str, php: &str) -> Result<String, YardError> {
        Ok(format!(
            "# .yard for x, kept by Yard outside the project.\nphp = {php:?}\nproject = {project:?}\n"
        ))
    }

    #[test]
    fn load_reads_no_managed_file_for_a_name_that_is_not_a_site_name() {
        let sites = "[sites.\"/etc\"]\npath = \"/code/x\"\n[sites.\"../up\"]\npath = \"/code/up\"\n";
        let files = Files::from([
            (PathBuf::from("/etc/.yard"), managed("/code/x", "7.3")),
            (PathBuf::from("/r/up/.yard"), managed("/code/up", "7.3")),
        ]);
        let (projects, ignored) = load_files(sites, &files);
        assert!(projects.is_empty() && ignored.is_empty(), "{projects:?} {ignored:?}");
    }

    #[test]
    fn load_picks_committed_then_a_matching_managed_file() {
        let sites = "[sites.ee]\npath = \"/code/ee\"\n[sites.app]\npath = \"/code/app\"\n\
            [sites.other]\npath = \"/code/other\"\n[sites.broken]\npath = \"/code/broken\"\n\
            [sites.api]\nproxy = \"http://127.0.0.1:3000\"\n[sites.bare]\npath = \"/code/bare\"\n";
        let dangling =
            YardError::new(ErrorCode::ProjectFileInvalid, "/code/broken/.yard is a symlink to nothing");
        let files: Files = BTreeMap::from([
            (PathBuf::from("/code/ee/.yard"), Ok("php = \"7.3\"\n".to_string())),
            (PathBuf::from("/r/sites/ee/.yard"), managed("/code/ee", "7.4")),
            (PathBuf::from("/r/sites/app/.yard"), managed("/code/app", "7.4")),
            (PathBuf::from("/r/sites/other/.yard"), managed("/code/elsewhere", "7.4")),
            (PathBuf::from("/code/broken/.yard"), Err(dangling)),
            (PathBuf::from("/r/sites/broken/.yard"), managed("/code/broken", "7.4")),
            (PathBuf::from("/r/sites/api/.yard"), managed("/code/api", "7.4")),
        ]);
        let (p, ignored) = load_files(sites, &files);
        assert_eq!(p.keys().collect::<Vec<_>>(), ["app", "broken", "ee"]);
        assert_eq!((p["ee"].kind, p["ee"].ok().unwrap().php.clone()), (FileKind::Committed, Some(v("7.3"))));
        assert_eq!(p["ee"].file, PathBuf::from("/code/ee/.yard"));
        assert_eq!(ignored["ee"].file, PathBuf::from("/r/sites/ee/.yard"));
        assert_eq!(ignored["ee"].because, IgnoredBecause::Committed);
        assert_eq!(
            (p["app"].kind, p["app"].file.as_path()),
            (FileKind::Managed, Path::new("/r/sites/app/.yard"))
        );
        assert_eq!(p["app"].ok().unwrap().php, Some(v("7.4")));
        assert!(!ignored.contains_key("app"));
        // Another project's file is not used: the site resolves as if it had none.
        assert_eq!(ignored["other"].because, IgnoredBecause::OtherProject(Some("/code/elsewhere".into())));
        // An unusable committed file never falls through to the managed one.
        assert_eq!(p["broken"].kind, FileKind::Committed);
        assert!(p["broken"].ok().is_none() && p["broken"].parsed.is_err());
        assert_eq!(ignored["broken"].because, IgnoredBecause::Committed);
        // A proxy has no project, so its managed file is never read.
        assert!(!p.contains_key("api") && !ignored.contains_key("api"));
    }

    #[test]
    fn a_managed_file_without_project_is_not_used() {
        let files: Files =
            BTreeMap::from([(PathBuf::from("/r/sites/ee/.yard"), Ok("php = \"7.4\"\n".to_string()))]);
        let (p, ignored) = load_files("[sites.ee]\npath = \"/code/ee\"\n", &files);
        assert!(p.is_empty());
        assert_eq!(ignored["ee"].because, IgnoredBecause::OtherProject(None));
    }

    #[test]
    fn a_broken_managed_file_is_the_sites_error() {
        let files: Files =
            BTreeMap::from([(PathBuf::from("/r/sites/ee/.yard"), Ok("php = 7.3\n".to_string()))]);
        let (p, _) = load_files("[sites.ee]\npath = \"/code/ee\"\n", &files);
        assert_eq!(p["ee"].kind, FileKind::Managed);
        let e = p["ee"].parsed.as_ref().unwrap_err();
        assert_eq!(e.code, ErrorCode::ProjectFileInvalid);
        assert!(e.message.contains(MANAGED), "{}", e.message);
    }

    fn eepower() -> Detected {
        Detected {
            php: Some(v("7.3")),
            docroot: "public".into(),
            secure: None,
            node: None,
            runtimes: BTreeMap::new(),
        }
    }

    #[test]
    fn render_managed_names_the_site_and_its_project() {
        let text = render_managed("ee", Path::new("/code/ee"), &eepower());
        assert!(text.starts_with("# .yard for ee, kept by Yard outside the project.\n"), "{text}");
        assert!(text.starts_with(&managed_header("ee")));
        assert!(text.contains("\n# [services]\n"), "{text}");
        let (f, project) = parse_managed(&text, Path::new(MANAGED)).unwrap();
        assert_eq!((f.php, f.docroot), (Some(v("7.3")), Some(PathBuf::from("public"))));
        assert_eq!(project, Some(PathBuf::from("/code/ee")));
        // The project's own .yard cannot say `project`.
        assert!(parse(&text, Path::new(FILE)).is_err());
    }

    #[test]
    fn set_project_sets_or_replaces_it_and_keeps_the_rest() {
        let text = "# mine\nphp = \"7.3\"\n\n[services]\nredis = true\n";
        let set = set_project(text, Path::new("/code/ee")).unwrap();
        assert!(set.starts_with("# mine\nphp = \"7.3\"\n"), "{set}");
        let (f, project) = parse_managed(&set, Path::new(MANAGED)).unwrap();
        assert_eq!((f.services.len(), project), (1, Some(PathBuf::from("/code/ee"))));
        let moved = set_project(&set, Path::new("/code/ee2")).unwrap();
        assert_eq!(parse_managed(&moved, Path::new(MANAGED)).unwrap().1, Some(PathBuf::from("/code/ee2")));
        assert_eq!(moved.matches("project =").count(), 1, "{moved}");
        assert_eq!(set_project("php = \n", Path::new("/x")).unwrap_err().code, ErrorCode::ProjectFileInvalid);
    }

    #[test]
    fn to_committed_drops_project_and_swaps_the_header() {
        let managed = render_managed("ee", Path::new("/code/ee"), &eepower())
            .replace("docroot", "# keep me\ndocroot")
            .replace("# [services]\n", "[services]\nredis = true\n# [services]\n");
        let committed = to_committed(&managed).unwrap();
        assert!(committed.starts_with(HEADER), "{committed}");
        assert!(!committed.contains(MANAGED_HEADER_PREFIX), "{committed}");
        assert!(committed.contains("# keep me\n"), "{committed}");
        let f = parse(&committed, Path::new(FILE)).unwrap();
        assert_eq!((f.php, f.services.len()), (Some(v("7.3")), 1));
        // A file without the managed header gets the committed one on top.
        let bare = to_committed("php = \"7.4\"\nproject = \"/code/ee\"\n").unwrap();
        assert_eq!(bare, format!("{HEADER}php = \"7.4\"\n"));
    }
}
