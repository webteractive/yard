//! The shim running the commands of the user's runtime recipes (runtimes spec §5.3, §8): a temp
//! data root whose `runtimes/bun.toml` names two versions by path, each a `bin/bun` script.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const SHIM: &str = env!("CARGO_BIN_EXE_yard-shim");

fn script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct Setup {
    tmp: TempDir,
    base: PathBuf,
    root: PathBuf,
    project: PathBuf,
}

impl Setup {
    fn recipe(&self, key: &str, text: &str) {
        std::fs::create_dir_all(self.root.join("runtimes")).unwrap();
        std::fs::write(self.root.join("runtimes").join(format!("{key}.toml")), text).unwrap();
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let p = self.project.join(name);
        std::fs::write(&p, text).unwrap();
        p
    }
}

fn bun_recipe(base: &Path, extra: &str) -> String {
    format!(
        "schema = 1\nkey = \"bun\"\nname = \"Bun\"\npin_files = [\".bun-version\"]\n\n[shims.bun]\nexec = [\"{{home}}/bin/bun\"]\n{extra}\n\
         [versions.\"1.1\"]\npath = \"{}\"\n\n[versions.\"1.2\"]\npath = \"{}\"\n",
        base.join("bun-1.1").display(),
        base.join("bun-1.2").display()
    )
}

fn setup() -> Setup {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let (root, project) = (base.join("root"), base.join("code/app"));
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("yard.toml"), "default_php = \"8.4\"\ndefault_node = \"22.1.0\"\n").unwrap();
    for v in ["1.1", "1.2"] {
        script(&base.join(format!("bun-{v}/bin/bun")), &format!("echo \"{v} $*\""));
    }
    let s = Setup { tmp, base: base.clone(), root, project };
    s.recipe("bun", &bun_recipe(&base, ""));
    s
}

fn run(s: &Setup, name: &str, args: &[&str], env: &[(&str, &str)]) -> Output {
    let link = s.tmp.path().join("shims").join(name);
    if !link.exists() {
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(SHIM, &link).unwrap();
    }
    Command::new(&link)
        .args(args)
        .current_dir(&s.project)
        .env("YARD_ROOT", &s.root)
        .env("HOME", &s.base)
        .env("PATH", "/usr/bin:/bin")
        .env_remove("YARD_SHIM_DEBUG")
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

fn texts(out: &Output) -> (String, String) {
    (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn a_recipe_shim_runs_the_pinned_version() {
    let s = setup();
    s.file(".bun-version", "1.1\n");
    let out = run(&s, "bun", &["x", "y"], &[]);
    let (stdout, stderr) = texts(&out);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(stdout, "1.1 x y\n");
    s.file(".yard", "[runtimes]\nbun = \"1.2\"\n");
    let (stdout, stderr) = texts(&run(&s, "bun", &["x", "y"], &[]));
    assert_eq!(stdout, "1.2 x y\n", "{stderr}");
}

#[test]
fn a_recipe_shim_with_no_version_names_the_install() {
    let s = setup();
    let pin = s.file(".bun-version", "1.3\n");
    let out = run(&s, "bun", &[], &[]);
    let (_, stderr) = texts(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains(&format!("Bun 1.3 is not installed ({})", pin.display())), "{stderr}");
    assert!(stderr.contains("hint: yard runtime install bun 1.3"), "{stderr}");
}

#[test]
fn refuse_and_debug() {
    let s = setup();
    s.recipe(
        "bun",
        &bun_recipe(&s.base, "refuse = [{ args = [\"upgrade\"], hint = \"edit the recipe\" }]\n"),
    );
    let pin = s.file(".bun-version", "1.1\n");
    let out = run(&s, "bun", &["upgrade"], &[]);
    let (_, stderr) = texts(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("yard: bun upgrade is managed by Yard"), "{stderr}");
    assert!(stderr.contains("hint: edit the recipe"), "{stderr}");
    let out = run(&s, "bun", &["run"], &[("YARD_SHIM_DEBUG", "1")]);
    let (stdout, stderr) = texts(&out);
    assert_eq!(stdout, "1.1 run\n");
    assert!(
        stderr.contains(&format!("yard-shim: bun runs Bun 1.1 (1.1 from {})", pin.display())),
        "{stderr}"
    );
}

#[test]
fn runs_on_node_gets_its_node() {
    let s = setup();
    script(&s.root.join("node/node-versions/v22.1.0/installation/bin/node"), "echo \"node $*\"");
    let home = s.base.join("cli-2.0");
    std::fs::create_dir_all(&home).unwrap();
    s.recipe(
        "cli",
        &format!(
            "schema = 1\nkey = \"cli\"\nname = \"Cli\"\nruns_on = \"node\"\n\n[shims.cli]\nexec = [\"{{node}}\", \"{{home}}/cli.js\"]\n\n\
             [versions.\"2.0\"]\npath = \"{}\"\n",
            home.display()
        ),
    );
    s.file(".yard", "[runtimes]\ncli = \"2\"\n");
    let out = run(&s, "cli", &["a"], &[]);
    let (stdout, stderr) = texts(&out);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(stdout, format!("node {}/cli.js a\n", home.display()));
}

#[test]
fn a_leftover_link_names_yard_runtimes() {
    let s = setup();
    let out = run(&s, "gone", &[], &[]);
    let (_, stderr) = texts(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("no runtime recipe defines gone"), "{stderr}");
    assert!(stderr.contains("hint: yard runtimes"), "{stderr}");
    s.recipe("gone", "schema = 1\nkey = \"gone\"\nname = \n");
    let (_, stderr) = texts(&run(&s, "gone", &[], &[]));
    assert!(stderr.contains("gone.toml:3:"), "{stderr}");
}
