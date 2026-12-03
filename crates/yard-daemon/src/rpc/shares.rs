//! `shares.*` (sharing spec §5): a site on the tailnet as its own device.

use crate::daemon::Context;
use std::sync::PoisonError;
use yard_core::share::unit;
use yard_proto::{ShareInfo, YardError};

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
