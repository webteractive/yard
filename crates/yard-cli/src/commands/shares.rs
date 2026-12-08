//! `yard share`, `unshare` and `shares` (sharing spec §5, §7): a site on the tailnet, private.
//! The words here are a share's, never a tunnel's: on your tailnet only, never public.

use super::sites::containing;
use super::tunnels::{Done, result};
use super::{Ctx, Outcome, cwd, interactive};
use crate::client::Client;
use crate::output::{for_agents, print_error, table};
use serde_json::Value;
use std::time::{Duration, Instant};
use yard_core::present::wire_name;
use yard_core::share::{MAX_PREFIX, valid_login_url, valid_prefix};
use yard_proto::methods::{self, ShareAddParams, ShareRemoveParams};
use yard_proto::{ErrorCode, ShareInfo, ShareRemoved, ShareState, SiteInfo, SiteKind, YardError};

/// How long `yard share` waits for a sign-in (spec §7).
const SIGN_IN_WAIT: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_secs(1);

/// Who reaches a share, in the words every share's output uses.
const REACH: &str = "On your tailnet only: the devices your tailnet's access rules allow reach it; the internet and your local network do not.";

async fn sites(client: &mut Client) -> Result<Vec<SiteInfo>, YardError> {
    client.call(methods::SITES_LIST, Value::Null).await
}

async fn shares(client: &mut Client) -> Result<Vec<ShareInfo>, YardError> {
    client.call(methods::SHARES_LIST, Value::Null).await
}

pub async fn share(ctx: &Ctx, site: Option<String>, name: Option<String>) -> Outcome {
    if let Some(name) = name.as_deref().filter(|n| !valid_prefix(n)) {
        let e = YardError::new(
            ErrorCode::InvalidArgument,
            format!(
                "--name {name:?}: use lowercase letters, digits and -, 1 to {MAX_PREFIX} characters, not starting or ending with -"
            ),
        )
        .with_hint("yard share <site> --name blog");
        print_error(ctx.json, &e);
        return Ok(2);
    }
    let mut client = ctx.client().await?;
    let all = sites(&mut client).await?;
    let site = match site {
        Some(s) => s,
        None => containing(&all, &cwd()?, "yard share <site>")?,
    };
    let proxied = all.iter().any(|s| s.name == site && matches!(s.kind, SiteKind::Proxy { .. }));
    let existed = shares(&mut client).await?.iter().any(|s| s.site == site);
    let info: ShareInfo =
        client.call(methods::SHARES_ADD, ShareAddParams { site: site.clone(), name: name.clone() }).await?;
    if ctx.json {
        ctx.emit(&info, String::new);
        return Ok(0);
    }
    if let (Some(name), false) = (&name, existed) {
        eprintln!(
            "note: {name}-… goes into the public certificate logs (crt.sh) when the device gets its certificate; the site itself stays on your tailnet."
        );
    }
    follow(ctx, &mut client, info, proxied).await
}

/// Prints each state the share reaches once, opening the sign-in link in a terminal, until it
/// runs, fails, or [`SIGN_IN_WAIT`] passes. Ctrl-C leaves the share as it is.
async fn follow(ctx: &Ctx, client: &mut Client, mut info: ShareInfo, proxied: bool) -> Outcome {
    let deadline = Instant::now() + SIGN_IN_WAIT;
    let mut said: Option<(ShareState, Option<String>)> = None;
    let mut noted: Option<String> = None;
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .map_err(|e| YardError::internal(format!("cannot listen for Ctrl-C: {e}")))?;
    loop {
        let now = (info.state, info.login_url.clone());
        if said.as_ref() != Some(&now) {
            match info.state {
                ShareState::Running => {
                    print!("{}", shared(&info, proxied));
                    return Ok(0);
                }
                ShareState::Failed => {
                    let why = info
                        .last_error
                        .as_deref()
                        .map_or_else(|| format!("{} is not running", info.unit), printable);
                    return Err(YardError::new(
                        ErrorCode::JobFailed,
                        format!("{} could not start: {why}", info.device),
                    )
                    .with_hint(format!(
                        "it keeps trying, and yard shares shows when it runs; yard doctor says what to fix, and yard unshare {} stops it",
                        info.site
                    ))
                    .into());
                }
                ShareState::NeedsLogin => match info.login_url.as_deref().filter(|u| valid_login_url(u)) {
                    Some(link) => {
                        println!("Sign {} in to your tailnet: {link}", info.device);
                        if interactive(ctx) {
                            let _ = std::process::Command::new("/usr/bin/open").arg(link).status();
                        }
                    }
                    None => println!("{} waits for its sign-in link…", info.device),
                },
                ShareState::NeedsApproval => println!(
                    "{} is signed in and waits for approval under Machines in the Tailscale admin console.",
                    info.device
                ),
                ShareState::Starting | ShareState::Stopped | ShareState::Other => {
                    println!("Starting {} for {}…", info.device, info.site)
                }
            }
            said = Some(now);
        }
        // A problem that does not stop the share (yardd waiting on a Keychain dialog, say), once.
        if info.last_error.is_some() && info.last_error != noted {
            if let Some(e) = &info.last_error {
                eprintln!("note: {}", printable(e));
            }
            noted = info.last_error.clone();
        }
        if Instant::now() >= deadline {
            println!("Still waiting for {}. yard shares shows the sign-in link again.", info.device);
            return Ok(0);
        }
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            _ = interrupt.recv() => {
                println!("\nLeft {} as it is. yard shares shows the sign-in link again.", info.device);
                return Ok(130);
            }
        }
        let site = info.site.clone();
        match shares(client).await?.into_iter().find(|s| s.site == site) {
            Some(next) => info = next,
            None => {
                return Err(YardError::new(ErrorCode::ShareNotFound, format!("{site} is no longer shared"))
                    .with_hint(format!("yard share {site}"))
                    .into());
            }
        }
    }
}

/// A share's error as one line for the terminal: it can carry text from tsnet and Tailscale's
/// servers, so control characters are escaped rather than sent to the terminal.
fn printable(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { c.escape_debug().to_string() } else { c.to_string() }).collect()
}

/// What `yard share` prints once the device runs.
fn shared(info: &ShareInfo, proxied: bool) -> String {
    let url = info.url.clone().unwrap_or_default();
    let mut out = format!("Shared {} → {url}\n  {REACH}\n", info.site);
    let named = info.dns_name.as_deref().and_then(|d| d.split('.').next()).filter(|d| *d != info.device);
    if let Some(real) = named {
        out.push_str(&format!("  Tailscale named the device {real}, since {} was taken.\n", info.device));
    }
    if proxied {
        out.push_str(
            "  Vite and similar dev servers refuse unknown hosts: add .ts.net to server.allowedHosts.\n",
        );
    }
    out
}

pub async fn unshare(ctx: &Ctx, site: Option<String>, keep_device: bool) -> Outcome {
    let mut client = ctx.client().await?;
    let site = match site {
        Some(s) => s,
        None => containing(&sites(&mut client).await?, &cwd()?, "yard unshare <site>")?,
    };
    let device = shares(&mut client).await?.into_iter().find(|s| s.site == site).map(|s| s.device);
    let removed: ShareRemoved =
        match result(ctx, methods::SHARES_REMOVE, ShareRemoveParams { site: site.clone(), keep_device })
            .await?
        {
            Done::Made(removed) => removed,
            Done::Printed => return Ok(0),
            Done::Abandoned(code) => return Ok(code),
        };
    let device = device.unwrap_or_else(|| "its device".into());
    if keep_device {
        println!("Stopped sharing {site}; {device} stays signed in. yard share {site} starts it again.");
    } else if removed.left_in_console {
        println!(
            "Stopped sharing {site}. {device} could not be signed out: remove it under Machines in the Tailscale admin console."
        );
    } else {
        println!("Stopped sharing {site}; {device} is signed out of your tailnet and its name is forgotten.");
    }
    Ok(0)
}

pub async fn list(ctx: &Ctx) -> Outcome {
    let shares = shares(&mut ctx.client().await?).await?;
    ctx.emit(&shares, || {
        let mut out = if shares.is_empty() {
            "No shares. Share a site on your tailnet with yard share, run inside it.\n".to_string()
        } else {
            let rows: Vec<Vec<String>> = shares
                .iter()
                .map(|s| {
                    vec![
                        s.site.clone(),
                        s.url.clone().unwrap_or_else(|| "-".into()),
                        wire_name(&s.state),
                        s.device.clone(),
                        s.key_expiry.as_deref().map_or_else(|| "-".into(), |e| e.chars().take(10).collect()),
                    ]
                })
                .collect();
            let mut out = table(&["SITE", "URL", "STATE", "DEVICE", "KEY EXPIRES"], &rows);
            for s in shares.iter().filter(|s| s.state == ShareState::NeedsLogin) {
                if let Some(link) = s.login_url.as_deref().filter(|u| valid_login_url(u)) {
                    out.push_str(&format!("\nSign {} in ({}): {link}\n", s.device, s.site));
                }
            }
            out.push_str("\nShares are on your tailnet only.\n");
            out
        };
        out.push('\n');
        out.push_str(&for_agents("yard shares"));
        out
    });
    Ok(0)
}
