//! Tunnels (M6 design §8.2): sites on the internet through Cloudflare, at public URLs, and the
//! domains for named tunnels.

use super::forms::{close, field};
use super::{errors, quick, value};
use crate::env::AppEnv;
use crate::platform::open::Opener;
use crate::runner::ActionId;
use crate::widgets::button::{Button, ButtonStyle};
use crate::widgets::form::Form;
use crate::widgets::table::{Column, Row, Table};
use crate::widgets::theme::Typography;
use gpui::{AnyElement, App, IntoElement, ParentElement, PromptLevel, Styled, Window, div, px};
use yard_app_model::jobs::JobPhase;
use yard_client::api;
use yard_proto::methods::{TunnelAddParams, TunnelDomainParams, TunnelRemoveParams};
use yard_proto::{ErrorCode, TunnelKind, TunnelRemoved, YardError};

/// What to delete in Cloudflare after a stop left DNS records, as `yard untunnel` says it.
pub fn dns_left_note(removed: &TunnelRemoved) -> Option<YardError> {
    if removed.dns_left.is_empty() {
        return None;
    }
    let records: Vec<String> = removed
        .dns_left
        .iter()
        .map(|r| {
            format!(
                "Delete the CNAME {} (→ {}) in the Cloudflare dashboard, under the zone's DNS records",
                r.host, r.target
            )
        })
        .collect();
    Some(
        YardError::new(
            ErrorCode::TunnelDnsFailed,
            format!(
                "The DNS record is still there. {}; until then visitors get a Cloudflare error page.",
                records.join("; ")
            ),
        )
        .with_hint("yard doctor"),
    )
}

/// Stops `site`'s tunnel (`keep_tunnel` keeps a named tunnel's Cloudflare tunnel); DNS records the
/// stop left stay beside the tunnels as what to delete (`tunnel:<site>:dns`).
pub fn stop(env: &AppEnv, site: String, keep_tunnel: bool, cx: &mut App) {
    let task = env.runner.update(cx, |r, cx| {
        r.run_job(
            ActionId(format!("tunnel:{site}:stop")),
            api::TUNNELS_REMOVE,
            TunnelRemoveParams { site: site.clone(), keep_tunnel },
            format!("Stop {site}'s tunnel"),
            cx,
        )
    });
    let runner = env.runner.clone();
    cx.spawn(async move |cx| {
        let JobPhase::Succeeded(Some(result)) = task.await else { return };
        let Ok(removed) = serde_json::from_value::<TunnelRemoved>(result) else { return };
        if let Some(note) = dns_left_note(&removed) {
            runner.update(cx, |r, cx| {
                r.errors.record(ActionId(format!("tunnel:{}:dns", removed.site)), note);
                cx.notify();
            });
        }
    })
    .detach();
}

/// Puts `site` on the internet: a quick tunnel, or a named one at `host` under a set-up domain. A
/// host that already has a DNS record (`TUNNEL_DNS_EXISTS`) asks whether to overwrite it, and
/// tries again with `overwrite_dns`.
pub fn start(
    env: &AppEnv,
    site: String,
    host: Option<String>,
    overwrite_dns: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let title = match &host {
        Some(h) => format!("Tunnel {site} as {h} (public)"),
        None => format!("Tunnel {site} (public)"),
    };
    let params = TunnelAddParams {
        site: site.clone(),
        provider: None,
        host: host.clone(),
        tunnel: None,
        overwrite_dns,
    };
    let task = env.runner.update(cx, |r, cx| {
        r.run_job(ActionId(format!("tunnel:{site}:start")), api::TUNNELS_ADD, params, title, cx)
    });
    let env = env.clone();
    window
        .spawn(cx, async move |cx| {
            let JobPhase::Failed(e) = task.await else { return };
            let Some(h) = host.clone().filter(|_| e.code == ErrorCode::TunnelDnsExists && !overwrite_dns)
            else {
                return;
            };
            let Ok(answer) = cx.update(|window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!("Overwrite the DNS record for {h}?"),
                    Some(&e.message),
                    &["Overwrite", "Cancel"],
                    cx,
                )
            }) else {
                return;
            };
            if answer.await == Ok(0) {
                let _ = cx.update(|window, cx| start(&env, site, host, true, window, cx));
            }
        })
        .detach();
}

/// The table's columns, with their widths.
pub fn columns() -> Vec<Column> {
    vec![
        Column::flex("Site"),
        Column::fixed("Kind", 70.),
        Column::flex("URL").grow(3.),
        Column::fixed("State", 100.).pill(),
    ]
}

pub fn tunnels(env: &AppEnv, _window: &mut Window, cx: &mut App) -> AnyElement {
    let s = env.state.read(cx);
    let tunnels = s.tunnels.value.clone().unwrap_or_default();
    let domains = s.tunnel_domains.value.clone().unwrap_or_default();
    let rows = tunnels.iter().map(|t| {
        let (e, site, named) = (env.clone(), t.site.clone(), t.kind == TunnelKind::Named);
        let url = t.url.clone().unwrap_or_default();
        let mut actions = div().flex().gap(px(4.));
        if let Some(u) = t.url.clone() {
            let copied = u.clone();
            actions = actions
                .child(
                    Button::new(format!("tunnel:{}:copy", t.site), "Copy URL").small()
                        .on_click(move |_, _, cx| Opener::copy(cx, &copied)),
                )
                .child(
                    Button::new(format!("tunnel:{}:open", t.site), "Open").small()
                        .on_click(move |_, _, cx| cx.open_url(&u)),
                );
        }
        actions = actions.child(
            Button::new(format!("tunnel:{}:stop", t.site), "Stop tunnel").small()
                .style(ButtonStyle::Destructive)
                .on_click(move |_, window, cx| {
                    if !named {
                        stop(&e, site.clone(), false, cx);
                        return;
                    }
                    let answer = window.prompt(
                        PromptLevel::Warning,
                        &format!("Stop the tunnel for {site}?"),
                        Some("Yard deletes the Cloudflare tunnel it made for it, unless you keep it for later."),
                        &["Stop tunnel", "Keep the Cloudflare tunnel", "Cancel"],
                        cx,
                    );
                    let (env, site) = (e.clone(), site.clone());
                    cx.spawn(async move |cx| {
                        let keep = match answer.await {
                            Ok(0) => false,
                            Ok(1) => true,
                            _ => return,
                        };
                        cx.update(|cx| stop(&env, site, keep, cx));
                    })
                    .detach();
                }),
        );
        Row::new(
            t.site.clone(),
            vec![
                t.site.clone().into(),
                yard_core::present::wire_name(&t.kind).into(),
                url.into(),
                yard_core::present::wire_name(&t.state).into(),
            ],
        )
        .extra(actions)
    });
    let table = Table::new("tunnels", columns(), rows.collect())
        .actions(250.)
        .empty("No tunnels. Tunnel a site to get a public URL.", None);
    let domain_rows = domains.iter().map(|d| {
        let (e, name) = (env.clone(), d.domain.clone());
        Row::new(
            d.domain.clone(),
            vec![d.domain.clone().into(), (if d.logged_in { "signed in" } else { "not signed in" }).into()],
        )
        .extra(Button::new(format!("domain:{}:remove", d.domain), "Remove").small().on_click(
            move |_, _, cx| {
                quick(
                    &e,
                    format!("domain:{name}:remove"),
                    api::TUNNELS_DOMAIN_REMOVE,
                    TunnelDomainParams { domain: name.clone() },
                    cx,
                )
            },
        ))
    });
    let domain_table =
        Table::new("domains", [Column::flex("Domain"), Column::flex("Cloudflare")], domain_rows.collect())
            .actions(90.)
            .empty("No domains for named tunnels.", None);
    div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .children(errors(env, "tunnel:", cx))
        .children(errors(env, "domain:", cx))
        .child(table)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .type_section()
                        .child(crate::widgets::text("domains:heading", "Domains for named tunnels")),
                )
                .child(Button::new("tunnels:add-domain", "Add domain…").on_click({
                    let env = env.clone();
                    move |_, _, cx| super::forms::open(&env, super::forms::Inline::AddDomain, cx)
                })),
        )
        .child(domain_table)
        .into_any_element()
}

/// The Tunnels toolbar's button.
pub fn actions(env: &AppEnv) -> Vec<AnyElement> {
    let env = env.clone();
    vec![
        Button::new("tunnels:new", "Tunnel…")
            .style(ButtonStyle::Primary)
            .on_click(move |_, _, cx| super::forms::open(&env, super::forms::Inline::Tunnel, cx))
            .into_any_element(),
    ]
}

/// Tunnel…'s sheet: a quick tunnel, or a host on a domain set up for named tunnels.
pub fn sheet(env: &AppEnv, cx: &mut App) -> Form {
    let site = field(env, "tunnel:new:site", "Site to put on the internet", "blog", cx);
    let host = field(env, "tunnel:new:host", "Host on your domain", "blog.example.com", cx);
    let (e1, s1) = (env.clone(), site.clone());
    let (e2, s2, h2) = (env.clone(), site.clone(), host.clone());
    Form::new("sheet:tunnel", "Put a site on the internet")
        .field(site)
        .field(host)
        .field(crate::widgets::bar().child(Button::new("tunnel:new:named", "Tunnel on my domain").on_click(
            move |_, window, cx| {
                if let (Some(site), Some(host)) = (value(&s2, cx), value(&h2, cx)) {
                    start(&e2, site, Some(host), false, window, cx);
                    close(&e2, cx);
                }
            },
        )))
        .submit("Start quick tunnel", false, move |_, window, cx| {
            if let Some(site) = value(&s1, cx) {
                start(&e1, site, None, false, window, cx);
                close(&e1, cx);
            }
        })
}
