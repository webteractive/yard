use super::recipe::{RecipeError, RuntimeRecipe, parse_runtime_recipe};
use super::*;
use crate::services::engines::LoadOptions;
use crate::shim::{NODE_SHIMS, PHP_SHIMS, SHIMS, WAKE_SHIMS};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const HASH: &str = "241a3d13b7c6d35d970b1f69a000298b66943541302148a438a932f5dd44a9fc";

fn bun() -> String {
    format!(
        r#"schema = 1
key = "bun"
name = "Bun"
pin_files = [".bun-version"]
uses_when = ["bun.lock"]

[shims.bun]
exec = ["{{home}}/bin/bun"]

[source]
kind = "download"
url = "https://example.com/bun-{{version}}.zip"
strip = 1

[versions."1.2.4"]
sha256 = "{HASH}"
"#
    )
}

fn user(text: &str) -> Result<RuntimeRecipe, RecipeError> {
    user_named(text, "bun.toml")
}

fn user_named(text: &str, file: &str) -> Result<RuntimeRecipe, RecipeError> {
    let file = PathBuf::from("/Users/me/.yard/runtimes").join(file);
    parse_runtime_recipe(text, &file, Origin::User(file.clone()), &LoadOptions::default())
}

fn err(text: &str) -> String {
    user(text).unwrap_err().message
}

#[test]
fn every_carried_recipe_loads() {
    for (key, text) in carried::texts() {
        parse_runtime_recipe(
            text,
            Path::new(&format!("{key}.toml")),
            Origin::Carried,
            &LoadOptions::default(),
        )
        .unwrap_or_else(|e| panic!("{key}: {e:?}"));
    }
    let all = Runtimes::carried();
    let keys: Vec<&str> = all.iter().map(|r| r.key()).collect();
    assert_eq!(keys, ["composer", "node", "php"]);
    assert_eq!(all.get("php").unwrap().kind(), RuntimeKind::Php);
    assert_eq!(all.get("node").unwrap().kind(), RuntimeKind::Node);
    assert_eq!(all.get("composer").unwrap().kind(), RuntimeKind::Recipe);
    assert_eq!(all.by_shim("npx").unwrap().key(), "node");
    assert_eq!(all.by_shim("composer").unwrap().key(), "composer");
    assert!(all.by_shim("bun").is_none());
    assert_eq!(all.get("node").unwrap().pin_key(), PinKey::TopLevel("node"));
    assert_eq!(all.get("composer").unwrap().pin_key(), PinKey::Runtimes("composer".into()));
}

#[test]
fn carried_shims_match_the_shim_constants() {
    let all = Runtimes::carried();
    let union: BTreeSet<String> = all.iter().flat_map(|r| r.shims()).collect();
    let want: BTreeSet<String> = SHIMS.iter().map(|s| s.to_string()).collect();
    assert_eq!(union, want);
    let php: BTreeSet<String> = all.get("php").unwrap().shims().into_iter().collect();
    let want: BTreeSet<String> =
        PHP_SHIMS.iter().filter(|s| **s != "composer").map(|s| s.to_string()).collect();
    assert_eq!(php, want);
    let node: BTreeSet<String> = all.get("node").unwrap().shims().into_iter().collect();
    assert_eq!(node, NODE_SHIMS.iter().map(|s| s.to_string()).collect());
    let waking: BTreeSet<String> =
        all.iter().flat_map(|r| r.shims().into_iter().filter(|s| r.wakes(s)).collect::<Vec<_>>()).collect();
    assert_eq!(waking, WAKE_SHIMS.iter().map(|s| s.to_string()).collect());
}

#[test]
fn a_user_recipe_cannot_name_a_driver() {
    let text = bun().replace("name = \"Bun\"", "name = \"Bun\"\ndriver = \"php\"");
    assert!(err(&text).contains("driver"), "{}", err(&text));
}

#[test]
fn a_user_recipe_cannot_have_an_index() {
    let (_, text) = carried::texts().into_iter().find(|(k, _)| *k == "composer").unwrap();
    let e = user_named(text, "composer.toml").unwrap_err().message;
    assert!(e.contains("index"), "{e}");
}

#[test]
fn fnm_and_brew_sources_are_carried_only() {
    for kind in ["fnm", "brew"] {
        let text = bun().replace(
            "kind = \"download\"\nurl = \"https://example.com/bun-{version}.zip\"\nstrip = 1",
            &format!("kind = \"{kind}\""),
        );
        let text = text.split("[versions").next().unwrap().to_string();
        assert!(err(&text).contains(kind), "{}", err(&text));
    }
}

#[test]
fn unknown_fields_fail_with_their_line() {
    let text = bun().replace("name = \"Bun\"\n", "name = \"Bun\"\ncolour = \"red\"\n");
    let e = user(&text).unwrap_err();
    assert_eq!(e.line, Some(4), "{e:?}");
    assert!(e.message.contains("colour"), "{e:?}");
}

#[test]
fn a_bad_placeholder_fails_at_load() {
    let e = user(&bun().replace("{home}/bin/bun", "{hoem}/bin/bun")).unwrap_err();
    assert!(e.message.contains("{hoem}"), "{e:?}");
    assert_eq!(e.line, Some(8));
    // {php} has no value without runs_on = "php".
    assert!(err(&bun().replace("[\"{home}/bin/bun\"]", "[\"{php}\", \"{home}/x\"]")).contains("{php}"));
}

#[test]
fn exec_must_start_under_home_or_at_php() {
    let text = bun().replace("[\"{home}/bin/bun\"]", "[\"/bin/sh\", \"-c\", \"x\"]");
    assert!(err(&text).contains("exec"), "{}", err(&text));
    let text = bun().replace("[\"{home}/bin/bun\"]", "[\"{home}/../../bin/sh\"]");
    assert!(user(&text).is_err());
    let ok = bun()
        .replace("name = \"Bun\"", "name = \"Bun\"\nruns_on = \"php\"")
        .replace("[\"{home}/bin/bun\"]", "[\"{php}\", \"{home}/bun.phar\"]");
    user(&ok).unwrap();
}

#[test]
fn requires_needs_runs_on() {
    let req = bun().replace("[shims.bun]", "[[requires]]\nfrom = \"1.1.0\"\nphp = \"7.2.5\"\n\n[shims.bun]");
    assert!(err(&req).contains("runs_on"), "{}", err(&req));
    let both = req.replace("name = \"Bun\"", "name = \"Bun\"\nruns_on = \"php\"");
    let r = user(&both).unwrap();
    assert_eq!(r.requires[0].php.to_string(), "7.2.5");
}

#[test]
fn a_recipe_with_a_default_table_is_refused() {
    let plain = bun().replace("[shims.bun]", "[[default]]\nspec = \"1\"\n\n[shims.bun]");
    assert!(err(&plain).contains("[[default]] is no longer read"), "{}", err(&plain));
}

#[test]
fn a_versions_entry_needs_a_hash_or_a_path() {
    assert!(err(&bun().replace(HASH, "abc")).contains("sha256"));
    user(&bun()).unwrap();
    let path = bun().replace(&format!("sha256 = \"{HASH}\""), "path = \"relative\"");
    assert!(err(&path).contains("absolute"), "{}", err(&path));
    let path = bun().replace(&format!("sha256 = \"{HASH}\""), "path = \"/opt/bun/1.2.4\"");
    assert!(matches!(user(&path).unwrap().versions.values().next(), Some(recipe::VersionEntry::Path(_))));
    let neither = bun().replace(&format!("sha256 = \"{HASH}\""), "");
    assert!(user(&neither).is_err());
    let bad_key = bun().replace("[versions.\"1.2.4\"]", "[versions.\"latest\"]");
    assert!(user(&bad_key).is_err());
}

#[test]
fn http_urls_are_refused_and_file_urls_only_when_allowed() {
    let http = bun().replace("https://example.com", "http://example.com");
    assert!(err(&http).contains("https://"), "{}", err(&http));
    let file = bun().replace("https://example.com", "file:///tmp/fixtures");
    assert!(user(&file).is_err());
    let path = PathBuf::from("bun.toml");
    parse_runtime_recipe(&file, &path, Origin::User(path.clone()), &LoadOptions { allow_file_urls: true })
        .unwrap();
}

#[test]
fn the_stem_must_be_the_key() {
    let e = user_named(&bun(), "bunx.toml").unwrap_err().message;
    assert!(e.contains("bun.toml"), "{e}");
}

#[test]
fn php_and_node_keys_are_reserved_for_user_recipes() {
    for key in ["php", "node"] {
        let text = bun().replace("key = \"bun\"", &format!("key = \"{key}\""));
        let e = user_named(&text, &format!("{key}.toml")).unwrap_err().message;
        assert!(e.contains(key) && e.contains("reserved"), "{e}");
    }
}

#[test]
fn shim_names_are_checked() {
    let bad = bun().replace("[shims.bun]", "[shims.\"Bad Name\"]");
    assert!(err(&bad).contains("Bad Name"), "{}", err(&bad));
    for name in ["yard", "yardd", "yard-shim", "npm", "composer"] {
        let text = bun().replace("[shims.bun]", &format!("[shims.{name}]"));
        assert!(user(&text).is_err(), "{name}");
    }
}

#[test]
fn a_shims_wake_overrides_the_recipes() {
    let php = Runtimes::carried();
    let php = php.get("php").unwrap();
    assert!(php.wakes("php"));
    assert!(!php.wakes("pecl"));
}

/// `[[insecure]]` names ranges Yard never installs, each with the advisory it reports.
#[test]
fn insecure_ranges_parse_and_match() {
    let text = bun()
        + "\n[[insecure]]\nbelow = \"1.1.0\"\nadvisory = \"CVE-0000-1\"\n\n[[insecure]]\nfrom = \"1.2.0\"\nbelow = \"1.2.5\"\nadvisory = \"CVE-0000-2\"\n";
    let r = user(&text).unwrap();
    let flaw = |v: &str| r.insecure_for(&v.parse().unwrap()).map(|i| i.advisory.clone());
    assert_eq!(flaw("1.0.9").as_deref(), Some("CVE-0000-1"));
    assert_eq!(flaw("1.1.0"), None);
    assert_eq!(flaw("1.2.0").as_deref(), Some("CVE-0000-2"));
    assert_eq!(flaw("1.2.4").as_deref(), Some("CVE-0000-2"));
    assert_eq!(flaw("1.2.5"), None);
    let backwards = bun() + "\n[[insecure]]\nfrom = \"1.2.5\"\nbelow = \"1.2.0\"\nadvisory = \"x\"\n";
    assert!(err(&backwards).contains("below"), "{}", err(&backwards));
}

/// The carried Composer refuses every version a published composer/composer advisory covers:
/// as of 2026-11-10, everything below 2.2.32 and from 2.3.0 below 2.11.2.
#[test]
fn carried_composer_names_its_flawed_versions() {
    let r = Runtimes::carried();
    let composer = r.get("composer").unwrap().recipe().clone();
    for v in ["1.10.27", "2.0.0", "2.2.23", "2.2.31", "2.3.0", "2.7.7", "2.10.0", "2.11.1"] {
        assert!(composer.insecure_for(&v.parse().unwrap()).is_some(), "{v}");
    }
    for v in ["2.2.32", "2.2.33", "2.11.2", "2.12.0", "3.0.0"] {
        assert!(composer.insecure_for(&v.parse().unwrap()).is_none(), "{v}");
    }
}

// User recipes in the registry (runtimes spec §5.3, plan 3 Task 1).

fn composer_user() -> String {
    format!(
        r#"schema = 1
key = "composer"
name = "My Composer"
runs_on = "php"

[shims.composer]
exec = ["{{php}}", "{{home}}/composer.phar"]

[source]
kind = "download"
url = "https://example.com/{{version}}/composer.phar"
file = "composer.phar"

[versions."2.11.2"]
sha256 = "{HASH}"
"#
    )
}

#[test]
fn a_user_recipe_joins_the_carried_ones() {
    let rt = Runtimes::with_user(vec![user(&bun())], &mut Default::default());
    let b = rt.get("bun").unwrap();
    assert!(matches!(b.origin(), Origin::User(_)));
    assert_eq!(rt.by_shim("bun").unwrap().key(), "bun");
    for key in ["php", "node", "composer"] {
        assert!(rt.get(key).is_some(), "{key}");
    }
    assert!(rt.errors().is_empty());
}

#[test]
fn a_user_composer_replaces_the_carried_one() {
    let rt =
        Runtimes::with_user(vec![user_named(&composer_user(), "composer.toml")], &mut Default::default());
    assert_eq!(rt.get("composer").unwrap().display(), "My Composer");
    assert!(matches!(rt.get("composer").unwrap().origin(), Origin::User(_)));
}

#[test]
fn a_broken_user_composer_keeps_the_carried_one() {
    let broken = user_named("schema = 1\nkey = \"composer\"\n", "composer.toml");
    let rt = Runtimes::with_user(vec![broken], &mut Default::default());
    assert_eq!(rt.get("composer").unwrap().origin(), &Origin::Carried);
    assert!(rt.stale("composer").is_some());
    assert!(rt.errors().is_empty());
}

#[test]
fn a_broken_recipe_keeps_its_last_good_version() {
    let mut last_good = std::collections::BTreeMap::new();
    let _ = Runtimes::with_user(vec![user(&bun())], &mut last_good);
    let broken = user(&bun().replace("name = \"Bun\"", "name = \"Bun\"\nbogus = 1"));
    let rt = Runtimes::with_user(vec![broken], &mut last_good);
    assert_eq!(rt.get("bun").unwrap().display(), "Bun");
    let stale = rt.stale("bun").unwrap();
    assert!(stale.line.is_some(), "{stale:?}");
    let rt = Runtimes::with_user(vec![], &mut last_good);
    assert!(rt.get("bun").is_none());
    assert!(last_good.is_empty());
}

#[test]
fn a_broken_recipe_with_no_last_good_version_is_an_error() {
    let rt = Runtimes::with_user(vec![user("schema = 1\nkey = \"bun\"\n")], &mut Default::default());
    assert!(rt.get("bun").is_none());
    assert_eq!(rt.errors().len(), 1);
}

#[test]
fn a_second_recipe_claiming_a_shim_fails_naming_the_first() {
    let a = user_named(&bun().replace("key = \"bun\"", "key = \"a-bun\""), "a-bun.toml");
    let b = user_named(&bun().replace("key = \"bun\"", "key = \"b-bun\""), "b-bun.toml");
    let rt = Runtimes::with_user(vec![a, b], &mut Default::default());
    assert!(rt.get("a-bun").is_some());
    assert!(rt.get("b-bun").is_none());
    let e = &rt.errors()[0];
    assert!(e.file.ends_with("b-bun.toml"), "{e:?}");
    assert!(e.message.contains("a-bun"), "{}", e.message);
}

#[test]
fn a_paths_only_recipe_needs_no_source() {
    let text = "schema = 1\nkey = \"py\"\nname = \"Python\"\n\n[shims.py]\nexec = [\"{home}/bin/python3\"]\n\n[versions.\"3.9\"]\npath = \"/usr\"\n";
    let r = user_named(text, "py.toml").unwrap();
    assert_eq!(r.source, recipe::SourceDef::Paths);
    let with_hash = format!("{text}\n[versions.\"3.10\"]\nsha256 = \"{HASH}\"\n");
    let e = user_named(&with_hash, "py.toml").unwrap_err();
    assert!(e.line.is_some(), "{e:?}");
    assert!(e.message.contains("kind = \"download\""), "{}", e.message);
}

#[test]
fn only_top_level_tomls_are_recipes() {
    let paths = crate::Paths::new(PathBuf::from("/r"));
    let list = |dir: &Path| {
        assert_eq!(dir, Path::new("/r/runtimes"));
        vec!["bun.toml".to_string(), "php".to_string(), "notes.txt".to_string(), "php.toml".to_string()]
    };
    let text = bun();
    let read = |p: &Path| -> Option<Result<String, yard_proto::YardError>> {
        match p.file_name().and_then(|n| n.to_str()) {
            Some("bun.toml") => Some(Ok(text.clone())),
            Some("php.toml") => Some(Ok(text.replace("key = \"bun\"", "key = \"php\""))),
            other => panic!("read {other:?}"),
        }
    };
    let got = user::read(&paths, &list, &read, &LoadOptions::default());
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].as_ref().unwrap().key, "bun");
    assert!(got[1].as_ref().unwrap_err().message.contains("reserved"));
}
