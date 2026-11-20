//! The installed PHP builds and their prefixes as yardd sees them: `yard_core::php_builds` on
//! the real filesystem, and the check of each path build's prefix that the record holds
//! (runtimes spec §10.3).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use yard_core::brew::Brew;
use yard_core::php_builds::{Checked, read_state, write_state};
use yard_core::{Paths, PhpBuild};
use yard_proto::YardError;

fn read_link(p: &Path) -> Option<PathBuf> {
    std::fs::read_link(p).ok()
}

/// Every installed build, oldest first.
pub fn installed(paths: &Paths, brew: &Brew) -> Vec<PhpBuild> {
    yard_core::php_builds::installed(paths, brew, &|p: &Path| p.exists(), &read_link)
}

/// The build's prefix, or `PHP_NOT_INSTALLED` naming the install.
pub fn prefix(paths: &Paths, brew: &Brew, b: &PhpBuild) -> Result<PathBuf, YardError> {
    yard_core::php_builds::prefix(paths, brew, b, &|p: &Path| p.exists(), &read_link)
}

/// How long `php-config` gets to answer.
const PHP_CONFIG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Checks every build file that loads, as reconcile's step 0b does before anything reads
/// what is installed: a record whose prefix and `bin/php` mtime still match is kept, else
/// `<prefix>/bin/php-config --version` and `--ini-dir` run by absolute path and their answer
/// (or what failed) is recorded. Writes `state/php-builds.json` when it changed, and answers it.
pub fn check(paths: &Paths, home: &Path) -> BTreeMap<String, Checked> {
    let (files, _) = yard_core::php_builds::load_build_files(paths, home);
    let old = read_state(paths);
    let mut now = BTreeMap::new();
    for file in files {
        let name = file.name.to_string();
        let [mtime, config_mtime, file_mtime] = yard_core::php_builds::check_key(paths, &file);
        let reused = old.get(&name).filter(|c| {
            c.prefix == file.prefix
                && Some(c.mtime) == mtime
                && c.config_mtime == config_mtime
                && c.file_mtime == file_mtime
        });
        let checked = match reused {
            Some(c) => c.clone(),
            None => Checked { config_mtime, file_mtime, ..check_one(&file.name, &file.prefix, mtime) },
        };
        now.insert(name, checked);
    }
    if now != old
        && let Err(e) = write_state(paths, &now)
    {
        tracing::warn!("cannot write {}: {e}", paths.php_builds_state().display());
    }
    now
}

fn check_one(name: &PhpBuild, prefix: &Path, mtime: Option<i64>) -> Checked {
    let mut checked = Checked {
        prefix: prefix.to_path_buf(),
        mtime: mtime.unwrap_or(0),
        config_mtime: None,
        file_mtime: None,
        full: None,
        ini_dir: None,
        error: None,
    };
    if mtime.is_none() {
        checked.error = Some(format!("{} cannot be read", prefix.join("bin/php").display()));
        return checked;
    }
    let config = prefix.join("bin/php-config");
    let full = match run(&config, "--version") {
        Ok(out) => out,
        Err(e) => {
            checked.error = Some(e);
            return checked;
        }
    };
    let line = full.split('.').take(2).collect::<Vec<_>>().join(".");
    if line != name.version.to_string() {
        checked.error =
            Some(format!("bin/php-config says {full}, but {name} is a PHP {} build", name.version));
        checked.full = Some(full);
        return checked;
    }
    checked.full = Some(full);
    checked.ini_dir = run(&config, "--ini-dir").ok().filter(|d| !d.is_empty()).map(PathBuf::from);
    checked
}

/// `program arg`'s first line, trimmed, within PHP_CONFIG_TIMEOUT.
fn run(program: &Path, arg: &str) -> Result<String, String> {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    cmd.arg(arg)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    // As every process yardd starts: no inherited socket reaches a user's script, and the fork
    // does not abort in a library's fork handler.
    // SAFETY: the hook makes only async-signal-safe calls.
    unsafe { cmd.pre_exec(crate::fds::cloexec_inherited) };
    crate::fds::settle_before_fork();
    let mut child = cmd.spawn().map_err(|e| format!("{} {arg} did not run: {e}", program.display()))?;
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => return Err(format!("{} {arg} failed ({status})", program.display())),
            Ok(None) if started.elapsed() > PHP_CONFIG_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} {arg} did not answer within 5 s", program.display()));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Err(e) => return Err(format!("{} {arg}: {e}", program.display())),
        }
    }
    let mut out = String::new();
    use std::io::Read;
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut out);
    }
    Ok(out.lines().next().unwrap_or_default().trim().to_string())
}

/// Where a build's own inis are, which Yard mirrors into `php/<build>/conf.d`: brew's
/// `etc/php/<build>/conf.d` for a keg, a path build's recorded `php-config --ini-dir` (none:
/// nothing). With the prefix it names the mirrored files: `10-brew-` or `10-build-`.
pub fn ini_source(paths: &Paths, brew: &Brew, b: &PhpBuild) -> Option<(PathBuf, &'static str)> {
    match b.kind() {
        yard_core::php::BuildKind::Path => {
            yard_core::php_builds::recorded(paths, b).and_then(|c| c.ini_dir).map(|d| (d, "10-build-"))
        }
        _ => Some((brew.php_conf_d(b), "10-brew-")),
    }
}
