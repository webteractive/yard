//! `shares.*` (sharing spec §5): a site on the tailnet as its own device. `shares.add` answers
//! at once, so the sign-in link travels only in its answer and in `share_changed`; the CLI
//! follows `shares.list` while the user signs in. `shares.remove` is a job whose lines never
//! carry a link.

use super::handlers::{not_found, snapshot};
use crate::daemon::Context;
use crate::jobs::JobCtx;
use crate::share::monitor;
use std::sync::PoisonError;
use yard_core::config::{TomlFile, load_sites};
use yard_core::share::{MAX_PREFIX, generate, unit, valid_prefix};
use yard_proto::methods::{ShareAddParams, ShareRemoveParams};
use yard_proto::{ErrorCode, JobStarted, ShareInfo, ShareRemoved, YardError};

pub async fn list(ctx: &Context) -> Result<Vec<ShareInfo>, YardError> {
    Ok(infos(ctx).await)
}

/// Every settled share, as the monitor last heard it.
pub(super) async fn infos(ctx: &Context) -> Vec<ShareInfo> {
    let Some(snapshot) = ctx.reconciler.snapshot().await else { return vec![] };
    let units = ctx.supervisor().list();
    let live = ctx.shares.live.lock().unwrap_or_else(PoisonError::into_inner);
    snapshot
        .shares
        .iter()
        .map(|(site, planned)| {
            crate::share::info(site, planned, units.iter().find(|u| u.name == unit(site)), live.get(site))
        })
        .collect()
}

/// `site`'s share, when it has one settled.
pub(super) async fn info_for(ctx: &Context, site: &str) -> Option<ShareInfo> {
    infos(ctx).await.into_iter().find(|s| s.site == site)
}

const SHARE: [&str; 2] = ["share", "device"];

/// `shares.add`: makes the device name at the first share (from `name`, or two random words)
/// and writes it, drops `stopped` from a kept device, reconciles and answers the share. A
/// share that exists is answered as it is; a different `name` for it is refused.
pub async fn add(ctx: &Context, p: ShareAddParams) -> Result<ShareInfo, YardError> {
    let snap = snapshot(ctx).await?;
    if !snap.resolution.sites.iter().any(|s| s.name == p.site) {
        return Err(not_found(&p.site));
    }
    if let Some(name) = p.name.as_deref().filter(|n| !valid_prefix(n)) {
        return Err(YardError::new(
            ErrorCode::InvalidArgument,
            format!(
                "{name:?} cannot start a device name: use lowercase letters, digits and -, 1 to {MAX_PREFIX} characters, not starting or ending with -"
            ),
        )
        .with_hint(format!("yard share {} --name blog", p.site)));
    }
    if !crate::share::tailnet_present(ctx.tailnet.as_deref()) {
        return Err(crate::share::tailnet_missing(ctx.tailnet.as_deref()));
    }
    let site = p.site.clone();
    let existing = load_sites(&ctx.paths)?.sites.get(&site).and_then(|e| e.share.clone());
    if let (Some(share), Some(name)) = (&existing, &p.name)
        && share.device().rsplit_once('-').map(|(prefix, _)| prefix) != Some(name.as_str())
    {
        return Err(YardError::new(
            ErrorCode::InvalidArgument,
            format!("{site} is already shared as {}; a device keeps its name", share.device()),
        )
        .with_hint(format!("yard unshare {site}")));
    }
    let unchanged = existing.as_ref().is_some_and(|s| !s.stopped);
    if !unchanged {
        TomlFile::edit(&ctx.paths.sites_toml(), |file| {
            let keys = ["sites", site.as_str(), SHARE[0], SHARE[1]];
            if existing.is_none() {
                file.set(&keys, toml_edit::value(generate(p.name.as_deref())));
            }
            file.remove(&["sites", &site, "share", "stopped"]);
            Ok(())
        })?;
        ctx.reconciler.reconcile().await?;
    }
    info_for(ctx, &site).await.ok_or_else(|| {
        YardError::internal(format!("{site}'s share did not settle")).with_hint("yard doctor says why")
    })
}

/// `shares.remove`: a job that signs the device out (unless `keep_device`), takes the share out
/// of `sites.toml` (or marks it stopped), reconciles so its unit stops, and without
/// `keep_device` deletes the node state from the Keychain and the state directory. A device
/// that cannot be signed out is still forgotten here, and the job says it is left in the admin
/// console.
pub async fn remove(ctx: &Context, p: ShareRemoveParams) -> Result<JobStarted, YardError> {
    let site = p.site.clone();
    let Some(share) = load_sites(&ctx.paths)?.sites.get(&site).and_then(|e| e.share.clone()) else {
        return Err(YardError::new(ErrorCode::ShareNotFound, format!("{site} is not shared"))
            .with_hint(format!("yard share {site}")));
    };
    let device = share.device().to_string();
    let (reconciler, paths, runtime, store) =
        (ctx.reconciler.clone(), ctx.paths.clone(), ctx.shares.clone(), ctx.node_store.clone());
    Ok(ctx.jobs.start("share-remove", move |job: JobCtx| async move {
        let _busy = runtime.busy.write().await;
        if p.keep_device {
            job.line(format!("Stopping {site}'s share; {device} stays signed in on your tailnet…"));
            // Node state reported since the monitor's last pass is kept with the device.
            let (paths2, store2, site2) = (paths.clone(), store.clone(), site.clone());
            let _ = tokio::task::spawn_blocking(move || monitor::exchange(&paths2, &*store2, &site2, false)).await;
            TomlFile::edit(&paths.sites_toml(), |file| {
                file.set(&["sites", &site, "share", "stopped"], toml_edit::value(true));
                Ok(())
            })?;
            reconciler.reconcile().await?;
            runtime.forget(&site);
            job.line(format!("Stopped. yard share {site} starts {device} again without signing in."));
            let removed = ShareRemoved { site, logged_out: false, left_in_console: false };
            job.set_result(serde_json::to_value(removed).map_err(YardError::internal)?);
            return Ok(());
        }
        job.line(format!("Signing {device} out of your tailnet…"));
        let (paths2, site2) = (paths.clone(), site.clone());
        let signed_out = tokio::task::spawn_blocking(move || monitor::logout(&paths2, &site2))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        TomlFile::edit(&paths.sites_toml(), |file| {
            file.remove(&["sites", &site, "share"]);
            Ok(())
        })?;
        reconciler.reconcile().await?;
        runtime.forget(&site);
        let (store2, site2) = (store.clone(), site.clone());
        tokio::task::spawn_blocking(move || store2.delete(&site2))
            .await
            .map_err(YardError::internal)??;
        let dir = paths.tailnet_dir(&site);
        if let Err(e) = std::fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            job.line(format!("Could not remove {}: {e}", dir.display()));
        }
        match &signed_out {
            Ok(()) => job.line(format!("{device} is signed out; its name and key are forgotten.")),
            Err(why) => job.line(format!(
                "{device} could not be signed out ({why}); remove it under Machines in the Tailscale admin console. Its name and key are forgotten here."
            )),
        }
        let removed = ShareRemoved { site, logged_out: signed_out.is_ok(), left_in_console: signed_out.is_err() };
        job.set_result(serde_json::to_value(removed).map_err(YardError::internal)?);
        Ok(())
    }))
}
