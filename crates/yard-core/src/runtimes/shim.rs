//! What a recipe runtime's shim runs (runtimes spec §8, §9): the version a project gets,
//! the command for it, and the arguments Yard refuses.

use super::recipe::{Refuse, RuntimeRecipe, ShimDef, Vars, expand};
use super::resolve::PinSource;
use super::select::{Installed, fill_candidate, fitting, needs_pin, offer_spec, requires_php};
use super::version::{RuntimeVersion, VersionSpec, pick};
use crate::Paths;
use crate::shim::{ShimCommand, child_path};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use yard_proto::{ErrorCode, YardError};

/// The shortest abbreviation of a refused command matched outside the command's place: `sel` is
/// the shortest Composer resolves to `self-update` (`se` is also `search`).
const SHORTEST: usize = 3;

/// How many times the shim decodes a word's escapes while `global` is named; a word still
/// changing after that is refused. Composer decodes once per nested `global`, and no one nests
/// sixteen by mistake.
const MAX_DECODES: usize = 16;

/// `word` split at whitespace and `=`, with quotes and backslashes dropped: the words a parse
/// that unquotes may find in it.
fn split_unquoted(word: &str) -> impl Iterator<Item = String> + '_ {
    word.split(|c: char| c.is_whitespace() || c == '=')
        .map(|p| p.chars().filter(|c| !matches!(c, '\'' | '"' | '\\')).collect::<String>())
}

/// `text` with every run of `g`, `gl`, … `global` (any case) removed, as Composer's `global`
/// removes the first such word it finds in the line it rebuilds, even from inside a word.
fn without_global(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let (bytes, mut out, mut i) = (lower.as_bytes(), String::with_capacity(text.len()), 0);
    while i < text.len() {
        let run = b"global".iter().zip(&bytes[i..]).take_while(|(a, b)| a == b).count();
        if run > 0 {
            i += run;
            continue;
        }
        let c = text[i..].chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8().max(1);
    }
    out
}

/// Whether `word`, read as Composer's parses after `global` may read it, abbreviates `name` to
/// at least SHORTEST letters: as written and after each PHP `stripcslashes` (once per nested
/// `global`), each also without its `global` runs, unquoted and split. A word still changing
/// after MAX_DECODES rounds counts as a match. Only the latest round is kept, so a long word
/// costs MAX_DECODES passes over it.
fn read_as(word: &str, name: &dyn Fn(&str) -> bool) -> bool {
    let hit = |text: &str| {
        [text.to_string(), without_global(text)]
            .iter()
            .flat_map(|t| split_unquoted(t).collect::<Vec<_>>())
            .any(|p| p.chars().count() >= SHORTEST && name(&p))
    };
    let mut current = word.to_string();
    for _ in 0..MAX_DECODES {
        if hit(&current) {
            return true;
        }
        let next = stripcslashes(&current);
        if next == current {
            return false;
        }
        current = next;
    }
    true
}

/// PHP's `stripcslashes`: `\n`-style escapes, `\xH`/`\xHH` hex and `\O`–`\OOO` octal bytes, and a
/// backslash before anything else dropped. Bytes that are not UTF-8 come out as U+FFFD.
fn stripcslashes(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 == b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        let digits = |i: usize, max: usize, radix: u32| {
            b[i..].iter().take(max).take_while(|c| (**c as char).is_digit(radix)).count()
        };
        let named = match b[i] {
            b'n' => Some(b'\n'),
            b't' => Some(b'\t'),
            b'r' => Some(b'\r'),
            b'a' => Some(7),
            b'v' => Some(11),
            b'b' => Some(8),
            b'f' => Some(12),
            _ => None,
        };
        if let Some(c) = named {
            out.push(c);
            i += 1;
            continue;
        }
        match b[i] {
            b'x' if digits(i + 1, 2, 16) > 0 => {
                let n = digits(i + 1, 2, 16);
                let text = std::str::from_utf8(&b[i + 1..i + 1 + n]).unwrap_or("0");
                out.push(u8::from_str_radix(text, 16).unwrap_or(0));
                i += 1 + n;
            }
            c if (c as char).is_digit(8) => {
                let n = digits(i, 3, 8);
                let text = std::str::from_utf8(&b[i..i + n]).unwrap_or("0");
                out.push(u32::from_str_radix(text, 8).unwrap_or(0) as u8);
                i += n;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether an option word may take the next word as its value: `--working-dir`, or a
/// short-option word ending in `d` (`-d`, Composer's working directory). Symfony's console
/// skips the next word when it equals the value bound to the word's last letter, wherever that
/// value came from (`-nd x`, and `-dd d`, whose `-d` binds the cluster's `d`), so the shim skips
/// it whenever it might: skipping too much only refuses too much.
fn takes_next(word: &str) -> bool {
    word == "--working-dir" || (!word.starts_with("--") && word.len() > 1 && word.ends_with('d'))
}

/// The `refuse` entry `args` meet. The command is the first argument that is neither an
/// option nor an option's value (`-d <dir>`), past `global`, which runs any command again;
/// it matches a refused word it abbreviates, as Composer's console accepts `self-u` or
/// `SELF-UPDATE`. Any further words of the entry follow it exactly. A word taken as `-d`'s
/// value that names a refused command is refused too: when an option Composer does not bind
/// globally (`-r`, `--rollback`) makes its first pass fail, that word is the command after all.
/// After `global`, an option word is split at whitespace, as Composer's second parse splits it.
/// Since each review of that parsing found another spelling, when a word names `global` a
/// one-word entry is also refused when any word, its escapes decoded, unquoted and split at
/// whitespace and `=`, abbreviates it to SHORTEST letters or more, wherever it stands. This
/// guards against a mistake, not a hostile project: a `composer.json` script can run anything as
/// the user, `chmod` the phar included.
/// The install root is read-only besides, so a spelling this misses still cannot replace the phar.
pub fn refused<'a>(def: &'a ShimDef, args: &[OsString]) -> Option<&'a Refuse> {
    let mut words: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let names = |word: &str, r: &Refuse| {
        let word = word.to_lowercase();
        r.args.first().is_some_and(|first| !word.is_empty() && first.to_lowercase().starts_with(&word))
    };
    // With `global` among them, Composer reads the words a second time from one string (an
    // option word before `global` written as typed), unquoting them, decoding their escapes once
    // per `global` and deleting the first `g`…`global` run it finds, and a skipped option value
    // can be `global` itself. So once a word names `global`, any word that `read_as` finds
    // abbreviating a one-word refused command is refused wherever it stands; refusing too much
    // there is safe. Without one, a word is a command only where the parse below finds one.
    let names_global = words
        .iter()
        .any(|w| split_unquoted(w).any(|p| !p.is_empty() && "global".starts_with(p.to_lowercase().as_str())));
    if names_global
        && let Some(r) = def
            .refuse
            .iter()
            .filter(|r| r.args.len() == 1)
            .find(|r| words.iter().any(|w| read_as(w, &|p: &str| names(p, r))))
    {
        return Some(r);
    }
    let mut at = 0;
    loop {
        while at < words.len() && words[at].starts_with('-') {
            if takes_next(&words[at]) {
                let value = words.get(at + 1).map(String::as_str).unwrap_or_default();
                if let Some(r) = def.refuse.iter().find(|r| names(value, r)) {
                    return Some(r);
                }
                at += 2;
            } else {
                at += 1;
            }
        }
        let command = words.get(at)?.to_lowercase();
        if !command.is_empty() && "global".starts_with(&command) && at + 1 < words.len() {
            // `global` runs the rest again from one string, in which Symfony writes an option
            // word unquoted up to its first `=`, so `"-n self-update"` comes back as two words.
            let rest: Vec<String> = words
                .drain(at + 1..)
                .flat_map(|w| match w.starts_with('-') {
                    true => w.split_whitespace().map(String::from).collect(),
                    false => vec![w],
                })
                .collect();
            words.extend(rest);
            at += 1;
            continue;
        }
        let rest = &words[at + 1..];
        return def.refuse.iter().find(|r| names(&command, r) && rest.starts_with(&r.args[1..]));
    }
}

/// The command shim `shim` of `recipe` runs for `version`, installed at `home`: its `exec`
/// expanded, then the caller's arguments. With `runs_on = "php"`, `php` is the `php` shim's
/// command for the project: `{php}` is its program and its `PHPRC` and `PHP_INI_SCAN_DIR`
/// carry over. With `runs_on = "node"`, `node` is the project's Node binary, `{node}`.
/// PATH is the version's `path` dirs, the PHP keg's or Node's `bin`, Yard's `bin`, then
/// `inherited` without Herd's directories.
#[allow(clippy::too_many_arguments)]
pub fn recipe_command(
    recipe: &RuntimeRecipe,
    shim: &str,
    home: &Path,
    version: &RuntimeVersion,
    php: Option<&ShimCommand>,
    node: Option<&Path>,
    paths: &Paths,
    inherited: &OsStr,
) -> Result<ShimCommand, YardError> {
    let def = recipe.shims.get(shim).ok_or_else(|| {
        YardError::new(ErrorCode::InvalidArgument, format!("{} has no {shim} command", recipe.name))
    })?;
    let version_text = version.to_string();
    let cache = paths.runtime_cache(&recipe.key);
    let vars = Vars {
        home,
        version: &version_text,
        cache: &cache,
        root: paths.root(),
        php: php.map(|(program, ..)| program.as_path()),
        node,
    };
    let mut words = def.exec.iter().map(|w| expand(w, &vars));
    let program = PathBuf::from(words.next().unwrap_or_default());
    let pre: Vec<OsString> = words.map(OsString::from).collect();

    let mut env: Vec<(String, String)> =
        php.map(|(.., env)| env.iter().filter(|(k, _)| k != "PATH").cloned().collect()).unwrap_or_default();
    env.extend(recipe.env.iter().map(|(k, v)| (k.clone(), expand(v, &vars))));

    let mut first: Vec<PathBuf> = recipe.path.iter().map(|d| home.join(d)).collect();
    if let Some(keg_bin) = php.and_then(|(program, ..)| program.parent()) {
        first.push(keg_bin.to_path_buf());
    }
    if let Some(node_bin) = node.and_then(Path::parent) {
        first.push(node_bin.to_path_buf());
    }
    first.push(paths.bin_dir());
    let rest: Vec<PathBuf> =
        std::env::split_paths(&child_path(None, inherited)).filter(|p| !first.contains(p)).collect();
    let path = std::env::join_paths(first.into_iter().chain(rest)).unwrap_or_default();
    env.push(("PATH".to_string(), path.to_string_lossy().into_owned()));
    Ok((program, pre, env))
}

/// What the `composer` shim runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// A Yard-installed version and its install root.
    Run(RuntimeVersion, PathBuf),
    /// Brew's `bin/composer`, for one release, while Yard has no Composer at all
    /// (runtimes spec §9.3).
    BrewComposer(PathBuf),
}

/// The version of `recipe` a project runs (runtimes spec §8, §9.2, explicit-defaults spec
/// §2). A pin (`[runtimes] <key>`, the site's setting, a pin file, or `yard.toml`'s default
/// passed as [`PinSource::Default`]) is a prefix, and an exact one is itself; the newest
/// installed match runs from its own `home`. With `php` (Composer's project PHP, its full
/// version and where it came from), a match that needs a newer PHP is `INVALID_ARGUMENT`
/// naming the version that fits. With no pin nothing is picked by rule: while Yard has no
/// version installed at all, brew's `bin/composer` (`brew_composer`) runs where the
/// project's PHP can run it; otherwise it is `RUNTIME_MISSING`.
pub fn pick_runtime(
    recipe: &RuntimeRecipe,
    pin: Option<(VersionSpec, PinSource)>,
    php: Option<(&RuntimeVersion, &str)>,
    installed: &[Installed],
    brew_composer: Option<PathBuf>,
) -> Result<Pick, YardError> {
    let versions: Vec<RuntimeVersion> = installed.iter().map(|i| i.version.clone()).collect();
    let key = &recipe.key;
    let Some((spec, source)) = pin else {
        let newest_needs = recipe.requires.iter().map(|r| &r.php).max();
        if let Some((php_full, _)) = php
            && installed.is_empty()
            && let Some(brew) = brew_composer
            && newest_needs.is_none_or(|needs| php_full >= needs)
        {
            return Ok(Pick::BrewComposer(brew));
        }
        let (message, hint) = match php {
            Some((php_full, php_from)) if needs_pin(recipe, None, &versions, php_full) => (
                format!(
                    "{} has no pin for this project, whose PHP {php_full} ({php_from}) is older than its default needs",
                    recipe.name
                ),
                fit_hint(recipe, &versions, php_full),
            ),
            _ => {
                let message = format!("no {} default is written in yard.toml", recipe.name);
                let hint = match fill_candidate(recipe, &versions) {
                    Some(v) => format!("yard runtime default {key} {v}"),
                    None => format!("yard runtime install {key}"),
                };
                (message, hint)
            }
        };
        return Err(YardError::new(ErrorCode::RuntimeMissing, message).with_hint(hint));
    };
    if let Some(v) = pick(&spec, &versions) {
        let entry = installed.iter().find(|i| i.version == v);
        if let Some((php_full, php_from)) = php {
            let needs = entry
                .and_then(|i| i.record.as_ref())
                .and_then(|r| r.requires_php.clone())
                .or_else(|| requires_php(recipe, &v));
            if let Some(needs) = needs.filter(|needs| php_full < needs) {
                return Err(YardError::new(
                    ErrorCode::InvalidArgument,
                    format!(
                        "{} {v} needs PHP {needs} or later; this project runs PHP {php_full} ({php_from})",
                        recipe.name
                    ),
                )
                .with_hint(fit_hint(recipe, &versions, php_full))
                .with_data(serde_json::json!({ "version": v.to_string(), "needs_php": needs.to_string() })));
            }
        }
        let home = entry.map(|i| i.home.clone()).unwrap_or_default();
        return Ok(Pick::Run(v.clone(), home));
    }
    Err(missing(recipe, &spec, &source))
}

/// What a project on `php_full` should run instead: `yard runtime use` of the newest
/// installed version that runs on it, else the install of the one Yard offers it.
pub fn fit_hint(recipe: &RuntimeRecipe, installed: &[RuntimeVersion], php_full: &RuntimeVersion) -> String {
    let key = &recipe.key;
    match fitting(recipe, installed, php_full) {
        Some(v) => format!("yard runtime use {key} {v}"),
        None => match offer_spec(recipe, php_full, true) {
            Some(spec) => format!("yard runtime install {key} {spec}"),
            None => format!("yard runtime install {key}"),
        },
    }
}

/// `RUNTIME_MISSING`: `<Name> <spec> is not installed (<where the spec came from>)`.
pub fn missing(recipe: &RuntimeRecipe, spec: &VersionSpec, source: &PinSource) -> YardError {
    YardError::new(ErrorCode::RuntimeMissing, format!("{} {spec} is not installed ({source})", recipe.name))
        .with_hint(format!("yard runtime install {} {spec}", recipe.key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtimes::Runtimes;

    #[test]
    fn stripcslashes_decodes_as_php_does() {
        assert_eq!(stripcslashes(r"\x73elf"), "self");
        assert_eq!(stripcslashes(r"\123ELF"), "SELF");
        assert_eq!(stripcslashes(r"\x5cx73"), r"\x73");
        assert_eq!(stripcslashes(r"\q\x\\"), r"qx\");
        assert_eq!(stripcslashes(r"a\tb\"), "a\tb\\");
        assert_eq!(without_global("selgf-uGLOBpdate glo"), "self-update ");
    }
    use crate::runtimes::select::InstallRecord;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use yard_proto::ErrorCode;

    fn v(s: &str) -> RuntimeVersion {
        s.parse().unwrap()
    }

    fn spec(s: &str) -> VersionSpec {
        VersionSpec::parse(s).unwrap()
    }

    fn composer() -> RuntimeRecipe {
        Runtimes::carried().get("composer").unwrap().recipe().clone()
    }

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn installs(versions: &[&str]) -> Vec<Installed> {
        let r = composer();
        versions
            .iter()
            .map(|s| {
                let version = v(s);
                let record = InstallRecord {
                    requires_php: crate::runtimes::select::requires_php(&r, &version),
                    version: version.clone(),
                    url: String::new(),
                    sha256: "a".repeat(64),
                    installed_at: String::new(),
                };
                Installed {
                    home: PathBuf::from(format!("/r/installs/composer/{version}")),
                    version,
                    record: Some(record),
                }
            })
            .collect()
    }

    fn pick(
        pin: Option<(&str, PinSource)>,
        php: &str,
        installed: &[&str],
        brew: Option<&str>,
    ) -> Result<Pick, YardError> {
        pick_runtime(
            &composer(),
            pin.map(|(s, src)| (spec(s), src)),
            Some((&v(php), "the default")),
            &installs(installed),
            brew.map(PathBuf::from),
        )
    }

    /// A short-option cluster ending in `d` takes the next word as `-d`'s directory, as
    /// Symfony's console reads it, so `-nd /tmp self-update` is still `self-update`; one with
    /// `d` before its end carries the directory itself (`-d/tmp`, `-dn`).
    #[test]
    fn a_cluster_ending_in_d_takes_the_next_word() {
        let r = composer();
        let def = &r.shims["composer"];
        for refused_args in [
            &["-nd", "/tmp", "self-update"][..],
            &["-qnd", "/tmp", "selfupdate"],
            &["-d/tmp", "self-update"],
            &["-dn", "self-update"],
        ] {
            assert!(refused(def, &args(refused_args)).is_some(), "{refused_args:?}");
        }
        // Composer binds only its global options first, and when another option (`-r`, a
        // self-update one) makes that fail, the word after `-d` is the command after all.
        for refused_args in [
            &["-rd", "self-update"][..],
            &["--rollback", "-nd", "self-update"],
            &["--stable", "-nd", "SELF-UPDATE", "--set-channel-only"],
            &["--working-dir", "selfupdate"],
        ] {
            assert!(refused(def, &args(refused_args)).is_some(), "{refused_args:?}");
        }
        assert!(refused(def, &args(&["-d", "/code/self-update", "install"])).is_none());
    }

    #[test]
    fn refuse_matches_the_first_non_option_argument() {
        let r = composer();
        let def = &r.shims["composer"];
        for refused_args in
            [&["self-update"][..], &["-n", "self-update"], &["--no-ansi", "selfupdate", "--2.2"]]
        {
            let got = refused(def, &args(refused_args));
            assert_eq!(
                got.map(|r| r.hint.as_str()),
                Some("yard runtime install composer <version>"),
                "{refused_args:?}"
            );
        }
        for ok in [&["install"][..], &["require", "self-update/x"], &[]] {
            assert!(refused(def, &args(ok)).is_none(), "{ok:?}");
        }
    }

    #[test]
    fn the_phar_runs_under_the_projects_php() {
        let paths = Paths::new("/r");
        let opt = Path::new("/b/opt/php@7.1");
        let ini = paths.php_ini(&"7.1".parse().unwrap());
        let exists = |p: &Path| p == ini;
        let inherited = "/x/Herd/bin:/usr/bin:/r/bin";
        let php =
            crate::shim::command("php", &"7.1".parse().unwrap(), opt, &paths, inherited.as_ref(), &exists)
                .unwrap();
        let home = paths.install_root("composer", "2.2.32");
        let (program, pre, env) = recipe_command(
            &composer(),
            "composer",
            &home,
            &v("2.2.32"),
            Some(&php),
            None,
            &paths,
            inherited.as_ref(),
        )
        .unwrap();
        assert_eq!(program, Path::new("/b/opt/php@7.1/bin/php"));
        assert_eq!(pre, [OsString::from("/r/installs/composer/2.2.32/composer.phar")]);
        let get = |k: &str| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        assert_eq!(get("PHPRC").as_deref(), Some("/r/php/7.1"));
        assert!(get("PHP_INI_SCAN_DIR").is_some());
        assert_eq!(
            get("PATH").as_deref(),
            Some("/r/installs/composer/2.2.32/bin:/b/opt/php@7.1/bin:/r/bin:/usr/bin")
        );
        assert!(!get("PATH").unwrap().contains("Herd"));
        let e = recipe_command(
            &composer(),
            "npm",
            &home,
            &v("2.2.32"),
            Some(&php),
            None,
            &paths,
            inherited.as_ref(),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn pick_composer_with_no_pin_and_installs_is_missing_not_a_rule() {
        let e = pick(None, "8.4.27", &["2.11.2"], None).unwrap_err();
        assert_eq!(e.code, ErrorCode::RuntimeMissing);
        assert_eq!(e.message, "no Composer default is written in yard.toml");
        assert_eq!(e.hint.as_deref(), Some("yard runtime default composer 2.11.2"));
        let e = pick(None, "8.4.27", &["2.2.32"], None).unwrap_err();
        assert_eq!(e.hint.as_deref(), Some("yard runtime install composer"));
        let e = pick(None, "7.1.33", &["2.2.32", "2.11.2"], None).unwrap_err();
        assert_eq!(e.hint.as_deref(), Some("yard runtime use composer 2.2.32"));
    }

    #[test]
    fn the_written_default_runs_exactly() {
        let default = Some(("2.11.2", PinSource::Default));
        assert_eq!(
            pick(default, "8.4.27", &["2.2.32", "2.11.2", "2.12.0"], None).unwrap(),
            Pick::Run(v("2.11.2"), PathBuf::from("/r/installs/composer/2.11.2"))
        );
    }

    #[test]
    fn a_pin_beats_the_default() {
        let pin = Some(("2.2", PinSource::Project("/code/shop/.yard".into())));
        assert_eq!(
            pick(pin, "8.4.27", &["2.2.32", "2.11.2"], None).unwrap(),
            Pick::Run(v("2.2.32"), PathBuf::from("/r/installs/composer/2.2.32"))
        );
        let pin = Some(("2.11", PinSource::Project("/code/shop/.yard".into())));
        let e = pick(pin, "8.4.27", &["2.2.32"], None).unwrap_err();
        assert_eq!(e.message, "Composer 2.11 is not installed (/code/shop/.yard)");
    }

    #[test]
    fn a_pin_too_new_for_the_php_is_refused() {
        let pin = Some(("2", PinSource::Project("/code/old/.yard".into())));
        let e = pick(pin, "7.1.33", &["2.11.2"], None).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        assert_eq!(
            e.message,
            "Composer 2.11.2 needs PHP 7.2.5 or later; this project runs PHP 7.1.33 (the default)"
        );
        assert_eq!(e.hint.as_deref(), Some("yard runtime install composer 2.2"));
        let pin = Some(("2.11.2", PinSource::Default));
        let e = pick(pin, "7.1.33", &["2.2.32", "2.11.2"], None).unwrap_err();
        assert_eq!(e.hint.as_deref(), Some("yard runtime use composer 2.2.32"));
    }

    #[test]
    fn brews_composer_runs_only_when_yard_has_none() {
        let brew = Some("/b/bin/composer");
        assert_eq!(
            pick(None, "8.4.27", &[], brew).unwrap(),
            Pick::BrewComposer(PathBuf::from("/b/bin/composer"))
        );
        let e = pick(None, "7.1.33", &[], brew).unwrap_err();
        assert_eq!(e.code, ErrorCode::RuntimeMissing);
        assert_eq!(e.hint.as_deref(), Some("yard runtime install composer 2.2"));
        assert_eq!(pick(None, "8.4.27", &["2.2.32"], brew).unwrap_err().code, ErrorCode::RuntimeMissing);
    }

    fn py() -> RuntimeRecipe {
        let text = "schema = 1\nkey = \"py\"\nname = \"Python\"\n\n[shims.py]\nexec = [\"{home}/bin/python3\"]\n\n[versions.\"3.9\"]\npath = \"/usr\"\n";
        let file = PathBuf::from("/h/.yard/runtimes/py.toml");
        crate::runtimes::recipe::parse_runtime_recipe(
            text,
            &file,
            crate::runtimes::Origin::User(file.clone()),
            &crate::services::engines::LoadOptions::default(),
        )
        .unwrap()
    }

    #[test]
    fn pick_runtime_runs_a_path_version_from_its_path() {
        let installed = vec![Installed { version: v("3.9"), home: PathBuf::from("/usr"), record: None }];
        let got = pick_runtime(&py(), Some((spec("3"), PinSource::Default)), None, &installed, None).unwrap();
        assert_eq!(got, Pick::Run(v("3.9"), PathBuf::from("/usr")));
    }

    #[test]
    fn pick_runtime_without_php_never_names_php() {
        let e = pick_runtime(&py(), None, None, &[], None).unwrap_err();
        assert_eq!(e.code, ErrorCode::RuntimeMissing);
        assert!(!e.message.contains("PHP"), "{}", e.message);
        assert_eq!(e.hint.as_deref(), Some("yard runtime install py"));
    }
}
