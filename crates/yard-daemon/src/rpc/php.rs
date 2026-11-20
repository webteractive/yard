//! `php.*`: the PHP versions brew has installed, installing and removing them as jobs,
//! and the global default (spec §4.1).

use super::handlers::{Target, not_found, project_file_target, reconcile, site, snapshot};
use crate::daemon::Context;
use crate::jobs::JobCtx;
use crate::managed::edit_managed;
use crate::reconcile::{USER_OWNED_INI, fpm_unit};
use crate::sources::require_trusted;
use std::path::PathBuf;
use toml_edit::value;
use yard_core::brew::Brew;
use yard_core::config::yard::ExtSource;
use yard_core::config::{TomlFile, load_sites, load_yard};
use yard_core::php::{BuildKind, SUPPORTED, formula};
use yard_core::{Paths, PhpBuild};
use yard_core::{generated, ini};
use yard_proto::methods::{IsolateParams, PhpConfigParams, PhpListParams, PhpParams};
use yard_proto::{ErrorCode, JobStarted, PhpInfo, SiteInfo, SiteKind, YardError};

fn installed(ctx: &Context) -> Vec<PhpBuild> {
    crate::php_builds::installed(&ctx.paths, &ctx.brew)
}

fn not_installed(v: &PhpBuild) -> YardError {
    YardError::new(ErrorCode::PhpNotInstalled, format!("PHP {v} is not installed"))
        .with_hint(format!("yard php install {v}"))
}

/// The installed versions and the default; with `available`, every supported version too, the
/// ones not installed with `installed: false` (protocol 2.11).
pub(super) async fn list(ctx: &Context, p: PhpListParams) -> Result<Vec<PhpInfo>, YardError> {
    let snap = snapshot(ctx).await?;
    let units = ctx.supervisor().list();
    let mut versions = installed(ctx);
    let default = snap.yard.default_php.clone();
    versions.extend(default.clone());
    if p.available {
        versions.extend(SUPPORTED.map(PhpBuild::from));
    }
    versions.sort();
    versions.dedup();
    let installed = installed(ctx);
    Ok(versions
        .into_iter()
        .map(|v| PhpInfo {
            version: v.to_string(),
            default: default.as_ref() == Some(&v),
            installed: installed.contains(&v),
            sites: snap
                .resolution
                .sites
                .iter()
                .filter(|s| matches!(&s.kind, SiteKind::Php { php, .. } if *php == v.to_string()))
                .map(|s| s.name.clone())
                .collect(),
            pool: units.iter().find(|u| u.name == fpm_unit(&v)).map(|u| u.state.name().to_string()),
            kind: Some(
                match v.kind() {
                    BuildKind::Plain => "brew",
                    BuildKind::Variant => "variant",
                    BuildKind::Path => "path",
                }
                .to_string(),
            ),
            // The picker of a client that installs: a plain line's variants not installed.
            variants: if p.available && v.is_plain() {
                PhpBuild::variants(v.version)
                    .into_iter()
                    .filter(|b| !installed.contains(b))
                    .map(|b| b.to_string())
                    .collect()
            } else {
                vec![]
            },
        })
        .collect())
}

pub(super) async fn install(ctx: &Context, p: PhpParams) -> Result<JobStarted, YardError> {
    let v: PhpBuild = p.php.parse()?;
    if v.kind() == BuildKind::Path {
        return install_path_build(ctx, v);
    }
    let formula = formula(&v).ok_or_else(|| own_build(&v))?;
    let already = installed(ctx).contains(&v);
    // Nothing is asked of brew for a version that is already there.
    if !already {
        require_trusted(&ctx.brew, &formula).await?;
    }
    let (brew, kegs, paths) = (ctx.brew.brew_bin(), ctx.brew.clone(), ctx.paths.clone());
    let reconciler = ctx.reconciler.clone();
    Ok(ctx.jobs.start("php-install", move |job: JobCtx| async move {
        if already {
            job.line(format!("PHP {v} is already installed"));
        } else if let Err(e) = job.run(&brew, &["install", &formula], &Brew::job_env()).await {
            // brew exits 1 when it pours a keg but cannot link it, as `php` (8.5) does while a
            // `php@<v>` keg owns `bin/php`. Yard runs PHP from the keg, never brew's links.
            if e.code == ErrorCode::JobCancelled || !crate::php_builds::installed(&paths, &kegs).contains(&v) {
                return Err(e);
            }
            job.line(format!(
                "brew installed PHP {v} but could not link it into its bin; Yard runs it from its keg, so that is fine"
            ));
        }
        reconciler.reconcile().await.map(|_| ())
    }))
}

/// A build of the user's own, which Yard installs nothing for.
fn own_build(v: &PhpBuild) -> YardError {
    YardError::new(ErrorCode::InvalidArgument, format!("Yard installed nothing for {v}"))
}

/// `yard php install <path build>` checks the build and installs nothing (runtimes spec §10.3):
/// the job reconciles, which checks its prefix, and says whether it passed.
fn install_path_build(ctx: &Context, v: PhpBuild) -> Result<JobStarted, YardError> {
    let file = ctx.paths.php_build_files_dir().join(format!("{v}.toml"));
    if !file.is_file() {
        return Err(not_installed(&v).with_hint(format!("write {}", file.display())));
    }
    let (paths, reconciler) = (ctx.paths.clone(), ctx.reconciler.clone());
    Ok(ctx.jobs.start("php-install", move |job: JobCtx| async move {
        // Asked to install it, check it afresh: a php-config that timed out once is tried again.
        let mut state = yard_core::php_builds::read_state(&paths);
        if state.remove(&v.to_string()).is_some()
            && let Err(e) = yard_core::php_builds::write_state(&paths, &state)
        {
            job.line(format!("cannot clear the last check of {v}: {e}"));
        }
        reconciler.reconcile().await?;
        match yard_core::php_builds::recorded(&paths, &v) {
            Some(c) => {
                let full = c.full.unwrap_or_default();
                job.line(format!("PHP {v} is ready: PHP {full} from {}", c.prefix.display()));
                Ok(())
            }
            None => {
                let why = yard_core::php_builds::read_state(&paths)
                    .remove(&v.to_string())
                    .and_then(|c| c.error)
                    .unwrap_or_else(|| "its build file does not load".to_string());
                Err(YardError::new(
                    ErrorCode::PhpNotInstalled,
                    format!("PHP {v} did not pass Yard's check: {why}"),
                )
                .with_hint(format!("edit {}, then yard doctor", file.display())))
            }
        }
    }))
}

/// Refused, before any brew runs, while the version is the default or a site's. The job
/// checks again when it starts: it may wait behind another, and isolating a site or
/// changing the default does not.
pub(super) async fn uninstall(ctx: &Context, p: PhpParams) -> Result<JobStarted, YardError> {
    let v: PhpBuild = p.php.parse()?;
    let versions = installed(ctx);
    if !versions.contains(&v) {
        return Err(not_installed(&v).with_hint("yard php list shows the installed versions"));
    }
    refuse_in_use(&ctx.paths, &v, &versions)?;
    let file = ctx.paths.php_build_files_dir().join(format!("{v}.toml"));
    let formula = formula(&v)
        .ok_or_else(|| own_build(&v).with_hint(format!("remove {} to stop using it", file.display())))?;
    let (paths, brew) = (ctx.paths.clone(), ctx.brew.clone());
    let reconciler = ctx.reconciler.clone();
    Ok(ctx.jobs.start("php-uninstall", move |job: JobCtx| async move {
        refuse_in_use(&paths, &v, &crate::php_builds::installed(&paths, &brew))?;
        job.run(&brew.brew_bin(), &["uninstall", &formula], &Brew::job_env()).await?;
        // Bundled toggles are all that can be left: they go with the version.
        TomlFile::edit(&paths.yard_toml(), |file| Ok(file.remove(&["php", &v.to_string()])))?;
        reconciler.reconcile().await.map(|_| ())
    }))
}

/// `PHP_IN_USE` while `v` is the default, a site runs it (its `.yard` names it, or it is
/// isolated to it), or an extension Yard installed for it is recorded.
fn refuse_in_use(paths: &Paths, v: &PhpBuild, versions: &[PhpBuild]) -> Result<(), YardError> {
    let (yard, _) = load_yard(paths)?;
    if yard.default_php.as_ref() == Some(v) {
        let hint = match versions.iter().rev().find(|o| *o != v) {
            Some(o) => format!("yard php default {o}"),
            None => {
                let other = SUPPORTED
                    .iter()
                    .rev()
                    .map(|o| PhpBuild::from(*o))
                    .find(|o| o != v)
                    .expect("Yard supports more than one PHP");
                format!("yard php install {other}")
            }
        };
        return Err(
            YardError::new(ErrorCode::PhpInUse, format!("PHP {v} is the default version")).with_hint(hint)
        );
    }
    let sites = load_sites(paths)?;
    // A site with a .yard runs the file's php; whatever sites.toml says is not served.
    let (projects, _) = crate::project::read_projects(&sites, paths);
    let from_files: Vec<(&String, PathBuf)> = projects
        .iter()
        .filter(|(_, p)| p.ok().is_some_and(|f| f.php.as_ref() == Some(v)))
        .map(|(name, p)| (name, p.file.clone()))
        .collect();
    if let Some((_, file)) = from_files.first() {
        let names: Vec<&str> = from_files.iter().map(|(n, _)| n.as_str()).collect();
        let message = format!("PHP {v} runs {}, from its .yard", names.join(", "));
        let other = yard
            .default_php
            .clone()
            .filter(|d| d != v)
            .or_else(|| versions.iter().rev().find(|o| *o != v).cloned());
        let hint = match other {
            Some(o) => format!("edit {}: php = \"{o}\"", file.display()),
            None => format!("edit {}: php", file.display()),
        };
        return Err(YardError::new(ErrorCode::PhpInUse, message).with_hint(hint));
    }
    let isolated: Vec<&String> = sites
        .sites
        .iter()
        .filter(|(name, e)| e.php.as_ref() == Some(v) && !projects.contains_key(*name))
        .map(|(name, _)| name)
        .collect();
    if let Some(first) = isolated.first() {
        let isolated: Vec<&str> = isolated.iter().map(|n| n.as_str()).collect();
        let message = format!("PHP {v} runs {}, isolated to it", isolated.join(", "));
        return Err(
            YardError::new(ErrorCode::PhpInUse, message).with_hint(format!("yard unisolate --site {first}"))
        );
    }
    let added: Vec<&String> = yard
        .extensions
        .get(v)
        .into_iter()
        .flatten()
        .filter(|(_, e)| e.source != ExtSource::Bundled)
        .map(|(name, _)| name)
        .collect();
    if let Some(first) = added.first() {
        let names: Vec<&str> = added.iter().map(|n| n.as_str()).collect();
        let message = format!("PHP {v} has extensions Yard added: {}", names.join(", "));
        return Err(YardError::new(ErrorCode::PhpInUse, message)
            .with_hint(format!("yard ext remove {first} --php {v}")));
    }
    Ok(())
}

pub(super) async fn set_default(ctx: &Context, p: PhpParams) -> Result<(), YardError> {
    let v: PhpBuild = p.php.parse()?;
    if !installed(ctx).contains(&v) {
        return Err(not_installed(&v));
    }
    TomlFile::edit(&ctx.paths.yard_toml(), |file| {
        file.set(&["default_php"], value(v.to_string()));
        Ok(())
    })?;
    reconcile(ctx).await
}

/// `yard isolate` and `unisolate`: a linked site's own version, or back to the default.
pub(super) async fn isolate(ctx: &Context, p: IsolateParams) -> Result<SiteInfo, YardError> {
    let change = match &p.php {
        Some(v) => format!("php = {v:?}"),
        None => "remove php".to_string(),
    };
    let target = project_file_target(ctx, &p.site, &change)?;
    let version = p.php.as_deref().map(str::parse::<PhpBuild>).transpose()?;
    if let Target::Managed(file) = target {
        if let Some(v) = &version
            && !installed(ctx).contains(v)
        {
            return Err(not_installed(v));
        }
        edit_managed(&file, |toml| {
            match &version {
                Some(v) => toml.set(&["php"], value(v.to_string())),
                None => {
                    toml.remove(&["php"]);
                }
            }
            Ok(())
        })?;
        reconcile(ctx).await?;
        return site(ctx, &p.site).await;
    }
    TomlFile::edit(&ctx.paths.sites_toml(), |file| {
        let entry = file.doc().get("sites").and_then(|s| s.get(&p.site));
        if entry.is_none() {
            return Err(not_found(&p.site));
        }
        if entry.and_then(|e| e.get("path")).is_none() {
            return Err(YardError::new(
                ErrorCode::InvalidArgument,
                format!("{} is a proxy, so no PHP runs it", p.site),
            )
            .with_hint("yard sites shows which sites run PHP"));
        }
        match &version {
            Some(v) if !installed(ctx).contains(v) => return Err(not_installed(v)),
            Some(v) => file.set(&["sites", &p.site, "php"], value(v.to_string())),
            None => {
                file.remove(&["sites", &p.site, "php"]);
            }
        }
        Ok(())
    })?;
    reconcile(ctx).await?;
    site(ctx, &p.site).await
}

/// The version a `php.config.*` call means: the one given, else the default. Installed.
pub(super) fn config_version(ctx: &Context, php: Option<&str>) -> Result<PhpBuild, YardError> {
    let v = match php {
        Some(v) => v.parse()?,
        None => load_yard(&ctx.paths)?.0.php_default()?,
    };
    if installed(ctx).contains(&v) { Ok(v) } else { Err(not_installed(&v)) }
}

fn bad(message: String) -> YardError {
    YardError::new(ErrorCode::InvalidArgument, message)
}

pub(super) fn config_get(ctx: &Context, p: PhpConfigParams) -> Result<Option<String>, YardError> {
    let v = config_version(ctx, p.php.as_deref())?;
    let text = std::fs::read_to_string(ctx.paths.php_overrides(&v)).unwrap_or_default();
    Ok(ini::get(&text, &p.key))
}

/// `set` (with `p.value`) or `unset` on `99-overrides.ini`, then a graceful reload of
/// the version's pool if it runs. The only place Yard writes that file. Whether it
/// changed: unsetting a key that is not set is `false`, and touches nothing.
pub(super) async fn config_edit(ctx: &Context, p: PhpConfigParams, set: bool) -> Result<bool, YardError> {
    if !ini::valid_key(&p.key) {
        return Err(bad(format!("{:?} is not a php.ini directive name", p.key))
            .with_hint("names are letters, digits, _ and ., e.g. memory_limit"));
    }
    let value = match (set, p.value.as_deref()) {
        (true, Some(value)) if !ini::valid_value(value) => {
            return Err(bad(format!("{value:?} cannot be a php.ini value: it holds a newline or a quote")));
        }
        (true, None) => return Err(bad("php.config.set needs a value".into())),
        (_, value) => value.unwrap_or_default(),
    };
    let v = config_version(ctx, p.php.as_deref())?;
    let file = ctx.paths.php_overrides(&v);
    let io = |e: std::io::Error| YardError::internal(format!("{}: {e}", file.display()));
    generated::ensure_user_file(&file, USER_OWNED_INI).map_err(io)?;
    let text = std::fs::read_to_string(&file).map_err(io)?;
    let edited = if set {
        ini::set(&text, &p.key, value)
    } else {
        match ini::unset(&text, &p.key) {
            (edited, true) => edited,
            (_, false) => return Ok(false),
        }
    };
    generated::write_preserving(&file, &edited).map_err(io)?;
    let unit = fpm_unit(&v);
    if ctx.supervisor().list().iter().any(|u| u.name == unit && u.pid.is_some()) {
        ctx.supervisor().reload(&unit).await?;
    }
    Ok(true)
}
