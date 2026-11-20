//! Which PHP builds are installed and where each one's prefix is (runtimes spec §10): the two
//! questions every caller used to ask brew directly. Plain and variant builds are brew's kegs; a
//! `path` build is a user's file in `runtimes/php/`, whose prefix yardd checks and records in
//! `state/php-builds.json`, which is all this reads (the shims run without yardd).

use crate::brew::Brew;
use crate::config::located_error;
use crate::php::BuildKind;
use crate::{Paths, PhpBuild};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use toml::Spanned;
use yard_proto::{ErrorCode, Need, YardError};

/// What a build's prefix holds, every one of which Yard runs by absolute path.
pub const PROGRAMS: [&str; 4] = ["bin/php", "sbin/php-fpm", "bin/php-config", "bin/phpize"];

/// A loaded `runtimes/php/<build>.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildFile {
    pub name: PhpBuild,
    pub description: String,
    pub prefix: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    schema: Spanned<u32>,
    name: Spanned<String>,
    #[serde(default)]
    description: String,
    source: Spanned<RawSource>,
}

/// Not `deny_unknown_fields`: a later kind's keys are refused by its kind, naming §10.6.
#[derive(Deserialize)]
struct RawSource {
    kind: Spanned<String>,
    prefix: Option<Spanned<PathBuf>>,
}

/// Parses `file`'s text: `CONFIG_INVALID` (or `PATH_NOT_ALLOWED`) naming the file and line.
/// `home` places Herd's and DBngin's folders, whose PHPs Yard never runs.
pub fn parse_build_file(text: &str, file: &Path, home: &Path) -> Result<BuildFile, YardError> {
    let hint = || format!("edit {}", file.display());
    let invalid = |span: Option<std::ops::Range<usize>>, message: &str| {
        located_error(ErrorCode::ConfigInvalid, file, text, span, message, hint())
    };
    let raw: RawFile = toml::from_str(text).map_err(|e| invalid(e.span(), e.message()))?;
    if *raw.schema.get_ref() != 1 {
        let message = format!("schema {} is not one Yard reads; write schema = 1", raw.schema.get_ref());
        return Err(invalid(Some(raw.schema.span()), &message));
    }
    let span = Some(raw.name.span());
    let name: PhpBuild =
        raw.name.get_ref().parse().map_err(|e: YardError| invalid(span.clone(), &e.message))?;
    match (&name.label, name.kind()) {
        (None, _) => {
            return Err(invalid(span, &format!("{name} is brew's plain build; name yours {name}-<label>")));
        }
        (Some(label), BuildKind::Variant) => {
            let message = format!(
                "{} is reserved for brew's variant {name}; name yours {}-<label>",
                label.as_str(),
                name.version
            );
            return Err(invalid(span, &message));
        }
        _ => {}
    }
    let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    if name.to_string() != stem {
        return Err(invalid(span, &format!("name must be the file's name, {stem:?}")));
    }
    let source = raw.source.get_ref();
    if source.kind.get_ref() != "path" {
        let message = format!(
            "kind {:?} is not one Yard runs yet: a PHP build Yard downloads or compiles is a later \
             design (runtimes spec §10.6); write kind = \"path\"",
            source.kind.get_ref()
        );
        return Err(invalid(Some(source.kind.span()), &message));
    }
    let Some(prefix) = &source.prefix else {
        return Err(invalid(Some(raw.source.span()), "[source] needs prefix, the build's install prefix"));
    };
    let span = Some(prefix.span());
    let prefix = prefix.get_ref().clone();
    if !prefix.is_absolute() {
        return Err(invalid(span, &format!("prefix {:?} must be an absolute path", prefix)));
    }
    crate::services::engines::recipe::path_allowed(&prefix, home).map_err(|e| {
        located_error(ErrorCode::PathNotAllowed, file, text, span.clone(), &e.message, hint())
    })?;
    if let Some(bin) = PROGRAMS.iter().find(|bin| !prefix.join(bin).is_file()) {
        let message =
            format!("{} has no {bin}: a build's prefix holds {}", prefix.display(), PROGRAMS.join(", "));
        return Err(invalid(span, &message));
    }
    Ok(BuildFile { name, description: raw.description, prefix })
}

/// Every build file in `runtimes/php/`, by name, and the ones that did not load.
pub fn load_build_files(paths: &Paths, home: &Path) -> (Vec<BuildFile>, Vec<YardError>) {
    let Ok(dir) = std::fs::read_dir(paths.php_build_files_dir()) else { return (vec![], vec![]) };
    let mut files: Vec<PathBuf> =
        dir.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "toml")).collect();
    files.sort();
    let (mut loaded, mut errors) = (vec![], vec![]);
    for file in files {
        let parsed = std::fs::read_to_string(&file)
            .map_err(|e| {
                YardError::new(ErrorCode::ConfigInvalid, format!("cannot read {}: {e}", file.display()))
            })
            .and_then(|text| parse_build_file(&text, &file, home));
        match parsed {
            Ok(b) => loaded.push(b),
            Err(e) => errors.push(e),
        }
    }
    (loaded, errors)
}

/// What yardd found when it checked a build's prefix: `bin/php`'s mtime then, `php-config`'s
/// full version and `--ini-dir`, or what failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checked {
    pub prefix: PathBuf,
    pub mtime: i64,
    /// `bin/php-config`'s and the build file's mtimes then: a fix to either is checked again.
    #[serde(default)]
    pub config_mtime: Option<i64>,
    #[serde(default)]
    pub file_mtime: Option<i64>,
    pub full: Option<String>,
    pub ini_dir: Option<PathBuf>,
    pub error: Option<String>,
}

/// A file's modification time in nanoseconds, so a rebuild within a second still differs.
pub fn mtime(file: &Path) -> Option<i64> {
    let modified = std::fs::metadata(file).ok()?.modified().ok()?;
    i64::try_from(modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos()).ok()
}

/// `state/php-builds.json`, by build name; empty when missing or unreadable.
pub fn read_state(paths: &Paths) -> BTreeMap<String, Checked> {
    std::fs::read_to_string(paths.php_builds_state())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Writes the record whole, through a temporary file renamed over it. yardd alone writes it.
pub fn write_state(paths: &Paths, state: &BTreeMap<String, Checked>) -> std::io::Result<()> {
    let file = paths.php_builds_state();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(state).unwrap_or_default())?;
    std::fs::rename(&tmp, &file)
}

/// The record for a path build while it holds: checked without error, its file still there and
/// its `bin/php` unchanged since.
fn usable(paths: &Paths, b: &PhpBuild) -> Option<Checked> {
    let checked = read_state(paths).remove(&b.to_string())?;
    let file = paths.php_build_files_dir().join(format!("{b}.toml"));
    (checked.error.is_none()
        && file.is_file()
        && mtime(&checked.prefix.join("bin/php")) == Some(checked.mtime))
    .then_some(checked)
}

/// What a site needs when build `b` is not installed: brew's install, or for a build of the
/// user's own the file to write, or doctor's word on why the one that is there failed its check.
pub fn need(paths: &Paths, b: &PhpBuild) -> Need {
    match b.kind() {
        BuildKind::Path if paths.php_build_files_dir().join(format!("{b}.toml")).is_file() => Need::Manual {
            what: format!("PHP {b}, whose build failed Yard's check,"),
            command: "yard doctor".to_string(),
        },
        BuildKind::Path => {
            Need::Manual { what: format!("PHP {b}"), command: format!("write ~/.yard/runtimes/php/{b}.toml") }
        }
        BuildKind::Plain | BuildKind::Variant => Need::Php { php: b.to_string() },
    }
}

/// The full version and `php-config --ini-dir` recorded for a path build that holds.
pub fn recorded(paths: &Paths, b: &PhpBuild) -> Option<Checked> {
    (b.kind() == BuildKind::Path).then(|| usable(paths, b)).flatten()
}

/// Every installed build, oldest first.
pub fn installed(
    paths: &Paths,
    brew: &Brew,
    exists: &dyn Fn(&Path) -> bool,
    read_link: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Vec<PhpBuild> {
    let mut builds = brew.installed_php_builds(exists, read_link);
    builds.extend(
        read_state(paths)
            .keys()
            .filter_map(|name| name.parse::<PhpBuild>().ok())
            .filter(|b| b.kind() == BuildKind::Path && usable(paths, b).is_some()),
    );
    builds.sort();
    builds
}

/// The build's prefix, holding `bin/php`, `sbin/php-fpm`, `bin/phpize` and `bin/php-config`;
/// `PHP_NOT_INSTALLED` with the command that installs it, or for a path build the check to
/// read (`yard doctor`) or the file to write.
pub fn prefix(
    paths: &Paths,
    brew: &Brew,
    b: &PhpBuild,
    exists: &dyn Fn(&Path) -> bool,
    read_link: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Result<PathBuf, YardError> {
    if b.kind() != BuildKind::Path {
        return brew.php_opt(b, exists, read_link);
    }
    if let Some(checked) = usable(paths, b) {
        return Ok(checked.prefix);
    }
    let file = paths.php_build_files_dir().join(format!("{b}.toml"));
    let hint = if file.is_file() { "yard doctor".to_string() } else { format!("write {}", file.display()) };
    Err(YardError::new(ErrorCode::PhpNotInstalled, format!("PHP {b} is not installed")).with_hint(hint))
}

/// The mtimes a check is keyed on: the build's `bin/php` and `bin/php-config`, and its file.
pub fn check_key(paths: &Paths, b: &BuildFile) -> [Option<i64>; 3] {
    [
        mtime(&b.prefix.join("bin/php")),
        mtime(&b.prefix.join("bin/php-config")),
        mtime(&paths.php_build_files_dir().join(format!("{}.toml", b.name))),
    ]
}

/// Each build file's name and its check key (empty when it does not load), so the periodic
/// scan sees a build file added, removed, edited or its prefix rebuilt without running
/// `php-config`.
pub fn fingerprint(paths: &Paths, home: &Path) -> BTreeMap<String, Vec<Option<i64>>> {
    let (loaded, errors) = load_build_files(paths, home);
    let mut out: BTreeMap<String, Vec<Option<i64>>> =
        loaded.iter().map(|b| (b.name.to_string(), check_key(paths, b).to_vec())).collect();
    for e in errors {
        let file = e.data.as_ref().and_then(|d| d["file"].as_str().map(str::to_string));
        out.insert(file.unwrap_or(e.message), vec![]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A prefix holding the four programs a build needs.
    fn prefix_dir(dir: &Path, missing: &[&str]) -> PathBuf {
        let prefix = dir.join("builds/8.4-asan");
        for bin in ["bin/php", "sbin/php-fpm", "bin/php-config", "bin/phpize"] {
            if !missing.contains(&bin) {
                std::fs::create_dir_all(prefix.join(bin).parent().unwrap()).unwrap();
                std::fs::write(prefix.join(bin), "").unwrap();
            }
        }
        prefix
    }

    fn file_text(name: &str, prefix: &Path) -> String {
        format!(
            "schema = 1\nname = \"{name}\"\ndescription = \"8.4 with AddressSanitizer\"\n[source]\nkind = \"path\"\nprefix = \"{}\"\n",
            prefix.display()
        )
    }

    #[test]
    fn a_build_file_parses() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = prefix_dir(dir.path(), &[]);
        let file = dir.path().join("runtimes/php/8.4-asan.toml");
        let b = parse_build_file(&file_text("8.4-asan", &prefix), &file, Path::new("/Users/me")).unwrap();
        assert_eq!(b.name.to_string(), "8.4-asan");
        assert_eq!(b.prefix, prefix);
        assert_eq!(b.description, "8.4 with AddressSanitizer");
    }

    /// Review Focus 4: a build file that would shadow another build, or run another tool's PHP,
    /// fails to load with its reason.
    #[test]
    fn build_files_that_would_shadow_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let prefix = prefix_dir(dir.path(), &[]);
        let at = |stem: &str| dir.path().join(format!("runtimes/php/{stem}.toml"));
        let refused = |stem: &str, text: &str| parse_build_file(text, &at(stem), &home).unwrap_err();
        let e = refused("8.4-zts", &file_text("8.4-zts", &prefix));
        assert!(e.message.contains("zts is reserved for brew's variant"), "{}", e.message);
        let e = refused("8.4-asan", &file_text("8.4-other", &prefix));
        assert!(e.message.contains("name must be the file's name"), "{}", e.message);
        let e = refused("8.4-asan", &file_text("8.4-asan", &prefix).replace("\"path\"", "\"download\""));
        assert!(e.message.contains("§10.6"), "{}", e.message);
        let herd = prefix_dir(&home.join("Herd"), &[]);
        let e = refused("8.4-asan", &file_text("8.4-asan", &herd));
        assert_eq!(e.code, ErrorCode::PathNotAllowed, "{}", e.message);
        let e = refused("8.4-asan", &file_text("8.4-asan", Path::new("builds/8.4-asan")));
        assert!(e.message.contains("absolute"), "{}", e.message);
        let e = refused("8.4-asan", &file_text("8.4-asan", &prefix).replace("schema = 1", "schema = 2"));
        assert!(e.message.contains("schema"), "{}", e.message);
        let short = prefix_dir(&dir.path().join("short"), &["sbin/php-fpm"]);
        let e = refused("8.4-asan", &file_text("8.4-asan", &short));
        assert!(e.message.contains("sbin/php-fpm"), "{}", e.message);
        let e = refused("6.9-x", &file_text("6.9-x", &prefix));
        assert!(e.message.contains("7.0"), "{}", e.message);
        for e in [
            refused("8.4-zts", &file_text("8.4-zts", &prefix)),
            refused("6.9-x", &file_text("6.9-x", &prefix)),
        ] {
            assert_eq!(
                e.data.as_ref().unwrap()["file"],
                at(if e.message.contains("6.9") { "6.9-x" } else { "8.4-zts" }).display().to_string()
            );
        }
    }

    #[test]
    fn a_checked_build_is_installed_while_its_file_and_binary_are_as_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("root"));
        let built = prefix_dir(dir.path(), &[]);
        std::fs::create_dir_all(paths.php_build_files_dir()).unwrap();
        std::fs::write(paths.php_build_files_dir().join("8.4-asan.toml"), file_text("8.4-asan", &built))
            .unwrap();
        let checked = Checked {
            prefix: built.clone(),
            mtime: mtime(&built.join("bin/php")).unwrap(),
            config_mtime: None,
            file_mtime: None,
            full: Some("8.4.3".into()),
            ini_dir: None,
            error: None,
        };
        write_state(&paths, &BTreeMap::from([("8.4-asan".to_string(), checked.clone())])).unwrap();
        let brew = Brew::new(dir.path().join("brew"));
        let (exists, read_link) = (|p: &Path| p.exists(), |_: &Path| None);
        let asan: PhpBuild = "8.4-asan".parse().unwrap();
        assert!(installed(&paths, &brew, &exists, &read_link).contains(&asan));
        assert_eq!(prefix(&paths, &brew, &asan, &exists, &read_link).unwrap(), built);
        // A failed check, or a binary rebuilt since, is not installed; the hint is doctor's.
        let failed = Checked { error: Some("bin/php-config says 8.3.14".into()), ..checked.clone() };
        write_state(&paths, &BTreeMap::from([("8.4-asan".to_string(), failed)])).unwrap();
        assert!(!installed(&paths, &brew, &exists, &read_link).contains(&asan));
        let e = prefix(&paths, &brew, &asan, &exists, &read_link).unwrap_err();
        assert_eq!((e.code, e.hint.as_deref()), (ErrorCode::PhpNotInstalled, Some("yard doctor")));
        // With the file gone, the hint is the file to write.
        std::fs::remove_file(paths.php_build_files_dir().join("8.4-asan.toml")).unwrap();
        let e = prefix(&paths, &brew, &asan, &exists, &read_link).unwrap_err();
        assert!(e.hint.as_deref().unwrap().starts_with("write "), "{e:?}");
        assert!(e.hint.as_deref().unwrap().ends_with("runtimes/php/8.4-asan.toml"), "{e:?}");
    }

    #[test]
    fn plain_kegs_are_installed_builds_and_a_missing_one_names_its_install() {
        let kegs = ["/b/opt/php@7.1", "/b/opt/php@8.4"];
        let exists = |p: &Path| kegs.iter().any(|k| Path::new(k) == p);
        let read_link = |_: &Path| None;
        let (paths, brew) = (Paths::new("/r"), Brew::new("/b"));
        let names: Vec<String> =
            installed(&paths, &brew, &exists, &read_link).iter().map(ToString::to_string).collect();
        assert_eq!(names, ["7.1", "8.4"]);
        let b = |s: &str| s.parse::<PhpBuild>().unwrap();
        assert_eq!(
            prefix(&paths, &brew, &b("8.4"), &exists, &read_link).unwrap(),
            Path::new("/b/opt/php@8.4")
        );
        let e = prefix(&paths, &brew, &b("8.4-zts"), &exists, &read_link).unwrap_err();
        assert_eq!(e.code, ErrorCode::PhpNotInstalled);
        assert_eq!(e.hint.as_deref(), Some("yard php install 8.4-zts"));
    }
}
