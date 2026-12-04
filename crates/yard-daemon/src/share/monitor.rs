//! Asks each running share's `yard-tailnet` how its device is, over its control socket: sends
//! `init` with the node state from the Keychain once per process, saves every node state it
//! reports back to the Keychain before acknowledging it, publishes `share_changed`, and keeps
//! `state/shares.json`. A sign-in link is checked again here and never written anywhere.

use super::keychain::NodeStore;
use super::{Live, info, state};
use crate::daemon::Context;
use base64::Engine;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use yard_core::Paths;
use yard_core::share::control::{NodeStatus, Reply, Request};
use yard_core::share::{unit, valid_login_url};
use yard_proto::{Event, ShareInfo, UnitState};

/// How long one question may take; `init` starts tsnet, which takes longer.
const ASK_TIMEOUT: Duration = Duration::from_secs(2);
const INIT_TIMEOUT: Duration = Duration::from_secs(15);

/// The most of one answer read: a status with its node state is a few KB.
const MAX_ANSWER: u64 = 256 * 1024;

/// One control exchange's outcome: the status, and whether `init` was sent and accepted.
pub struct Answer {
    pub status: NodeStatus,
    pub inited: bool,
    /// Why the node state it reported was not saved; the status stands either way.
    pub save_error: Option<String>,
}

fn ask(conn: &mut BufReader<UnixStream>, req: &Request, timeout: Duration) -> Result<Reply, String> {
    let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    line.push('\n');
    conn.get_ref().set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    conn.get_mut()
        .write_all(line.as_bytes())
        .map_err(|e| format!("yard-tailnet did not take the request: {e}"))?;
    let mut answer = String::new();
    Read::by_ref(conn)
        .take(MAX_ANSWER)
        .read_line(&mut answer)
        .map_err(|e| format!("yard-tailnet did not answer: {e}"))?;
    serde_json::from_str(&answer).map_err(|_| "yard-tailnet's answer does not read".to_string())
}

fn ok(reply: Reply) -> Result<(), String> {
    match reply {
        Reply::Ok => Ok(()),
        Reply::Error { message } => Err(message),
        Reply::Status(_) => Err("yard-tailnet answered out of turn".into()),
    }
}

/// One exchange with `site`'s `yard-tailnet`: `init` first when `init` (the node state the
/// Keychain holds, or none), then `status`; node state it reports is saved to `store` and
/// only then acknowledged with `saved`. A save that fails (a locked Keychain, or a dialog nobody
/// has answered yet) is `save_error` beside the status, so it never hides a sign-in link; the
/// state is offered again on the next exchange. Blocks.
pub fn exchange(paths: &Paths, store: &dyn NodeStore, site: &str, init: bool) -> Result<Answer, String> {
    let stream = UnixStream::connect(paths.share_socket(site))
        .map_err(|e| format!("yard-tailnet does not answer: {e}"))?;
    stream.set_write_timeout(Some(ASK_TIMEOUT)).map_err(|e| e.to_string())?;
    let mut conn = BufReader::new(stream);
    if init {
        let state = store
            .read(site)
            .map_err(|e| crate::describe(&e))?
            .map(|blob| base64::engine::general_purpose::STANDARD.encode(blob));
        ok(ask(&mut conn, &Request::Init { state }, INIT_TIMEOUT)?)?;
    }
    let Reply::Status(mut status) = ask(&mut conn, &Request::Status, ASK_TIMEOUT)? else {
        return Err("yard-tailnet did not report its status".into());
    };
    status.login_url = status.login_url.filter(|u| valid_login_url(u));
    let mut save_error = None;
    if let Some(persist) = status.persist.take() {
        let blob = base64::engine::general_purpose::STANDARD
            .decode(&persist.state)
            .map_err(|_| "yard-tailnet's node state is not base64".to_string())?;
        match store.write(site, &blob) {
            Ok(()) => ok(ask(&mut conn, &Request::Saved { seq: persist.seq }, ASK_TIMEOUT)?)?,
            Err(e) => save_error = Some(crate::describe(&e)),
        }
    }
    Ok(Answer { status, inited: init, save_error })
}

/// How long a sign-out may take: the binding gives tsnet's logout 10 s.
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(15);

/// Asks `site`'s `yard-tailnet` to sign its device out; it exits after answering. Blocks.
pub fn logout(paths: &Paths, site: &str) -> Result<(), String> {
    let stream = UnixStream::connect(paths.share_socket(site))
        .map_err(|e| format!("yard-tailnet does not answer: {e}"))?;
    stream.set_write_timeout(Some(ASK_TIMEOUT)).map_err(|e| e.to_string())?;
    ok(ask(&mut BufReader::new(stream), &Request::Logout, LOGOUT_TIMEOUT)?)
}

/// Whether two infos differ in what `share_changed` reports.
fn changed(old: Option<&ShareInfo>, new: &ShareInfo) -> bool {
    old.is_none_or(|o| {
        o.state != new.state
            || o.url != new.url
            || o.login_url != new.login_url
            || o.last_error != new.last_error
    })
}

pub fn spawn(ctx: Arc<Context>, every: Duration) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut emitted: BTreeMap<String, ShareInfo> = BTreeMap::new();
        let mut written: Option<BTreeMap<String, state::Saved>> = None;
        loop {
            tick.tick().await;
            let infos = pass(&ctx, true).await;
            emitted.retain(|site, _| infos.iter().any(|i| &i.site == site));
            for share in &infos {
                if changed(emitted.get(&share.site), share) {
                    emitted.insert(share.site.clone(), share.clone());
                    ctx.bus.emit(Event::ShareChanged { share: Box::new(share.clone()) });
                }
            }
            let saved = state::from_infos(&infos);
            if written.as_ref() != Some(&saved) {
                match state::write(&ctx.paths, &saved) {
                    Ok(()) => written = Some(saved),
                    Err(e) => tracing::warn!("cannot write {}: {e}", ctx.paths.shares_state().display()),
                }
            }
        }
    })
}

/// Asks every running share once (sending `init` to a new process when `init`) and returns
/// every settled share's info.
pub async fn pass(ctx: &Arc<Context>, init: bool) -> Vec<ShareInfo> {
    let _busy = ctx.shares.busy.lock().await;
    let Some(snapshot) = ctx.reconciler.snapshot().await else { return vec![] };
    let units = ctx.supervisor().list();
    let mut asks = vec![];
    {
        let mut live = ctx.shares.live.lock().unwrap_or_else(PoisonError::into_inner);
        let mut inited = ctx.shares.inited.lock().unwrap_or_else(PoisonError::into_inner);
        live.retain(|site, _| snapshot.shares.get(site).is_some_and(|s| !s.stopped));
        inited.retain(|site, _| snapshot.shares.get(site).is_some_and(|s| !s.stopped));
        for (site, planned) in snapshot.shares.iter().filter(|(_, s)| !s.stopped) {
            let u = units.iter().find(|u| u.name == unit(site));
            match u.filter(|u| u.state == UnitState::Running).and_then(|u| u.pid) {
                Some(pid) => {
                    let needs_init = init && inited.get(site) != Some(&pid);
                    asks.push((site.clone(), pid, needs_init));
                }
                None if u.is_none_or(|u| u.state != UnitState::Starting) => {
                    live.remove(site);
                    inited.remove(site);
                }
                None => {}
            }
            let _ = planned;
        }
    }
    let (paths, store) = (ctx.paths.clone(), ctx.node_store.clone());
    let answers = tokio::task::spawn_blocking(move || {
        asks.into_iter()
            .map(|(site, pid, init)| {
                let answer = exchange(&paths, &*store, &site, init);
                (site, pid, answer)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let mut live = ctx.shares.live.lock().unwrap_or_else(PoisonError::into_inner);
    let mut inited = ctx.shares.inited.lock().unwrap_or_else(PoisonError::into_inner);
    for (site, pid, answer) in answers {
        match answer {
            Ok(Answer { status, inited: sent, save_error }) => {
                if sent {
                    inited.insert(site.clone(), pid);
                }
                live.insert(site, Live { status: Some(status), error: save_error });
            }
            Err(e) => live.entry(site).or_default().error = Some(e),
        }
    }
    snapshot
        .shares
        .iter()
        .map(|(site, planned)| {
            info(site, planned, units.iter().find(|u| u.name == unit(site)), live.get(site))
        })
        .collect()
}
