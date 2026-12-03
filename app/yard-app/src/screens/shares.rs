//! Shares (sharing spec §5.1): sites on the tailnet, private, each its own device. Every word
//! here is a share's: on your tailnet only, never public.

use super::{errors, quick};
use crate::env::AppEnv;
use crate::platform::open::Opener;
use crate::runner::ActionId;
use crate::widgets::button::{Button, ButtonStyle};
use crate::widgets::table::{Column, Row, Table};
use gpui::{AnyElement, App, IntoElement, ParentElement, PromptLevel, Styled, Window, div, px};
use yard_client::api;
use yard_core::share::valid_login_url;
use yard_proto::methods::{ShareAddParams, ShareRemoveParams};
use yard_proto::{ShareInfo, ShareState};

/// The link Sign in… opens: only while the share needs login, and only Tailscale's own.
pub fn sign_in_link(share: &ShareInfo) -> Option<String> {
    share.login_url.clone().filter(|u| share.state == ShareState::NeedsLogin && valid_login_url(u))
}

/// Shares `site` on the tailnet; `name` is the device name's first part, used when the device
/// is made. Its sign-in link arrives with `share_changed`.
pub fn share(env: &AppEnv, site: String, name: Option<String>, cx: &mut App) {
    quick(env, format!("share:{site}:share"), api::SHARES_ADD, ShareAddParams { site, name }, cx);
}

/// Stops sharing `site`: signs its device out and forgets it, or with `keep_device` keeps it
/// signed in and stopped.
pub fn unshare(env: &AppEnv, site: String, keep_device: bool, cx: &mut App) {
    let title = if keep_device {
        format!("Stop sharing {site}, keeping its device")
    } else {
        format!("Stop sharing {site}")
    };
    env.runner.update(cx, |r, cx| {
        r.run_job(
            ActionId(format!("share:{site}:unshare")),
            api::SHARES_REMOVE,
            ShareRemoveParams { site, keep_device },
            title,
            cx,
        )
        .detach()
    });
}

/// The table's columns, with their widths.
pub fn columns() -> Vec<Column> {
    vec![
        Column::flex("Site"),
        Column::flex("URL").grow(3.),
        Column::fixed("State", 110.).pill(),
        Column::flex("Device"),
    ]
}

pub fn shares(env: &AppEnv, _window: &mut Window, cx: &mut App) -> AnyElement {
    let shares = env.state.read(cx).shares.value.clone().unwrap_or_default();
    let rows = shares.iter().map(|s| {
        let mut actions = div().flex().gap(px(4.));
        if let Some(link) = sign_in_link(s) {
            actions = actions.child(
                Button::new(format!("share:{}:sign-in", s.site), "Sign in…")
                    .small()
                    .style(ButtonStyle::Primary)
                    .on_click(move |_, _, cx| Opener::open_url(cx, &link)),
            );
        }
        if let Some(url) = s.url.clone().filter(|_| s.state == ShareState::Running) {
            let copied = url.clone();
            actions = actions
                .child(
                    Button::new(format!("share:{}:copy", s.site), "Copy URL")
                        .small()
                        .on_click(move |_, _, cx| Opener::copy(cx, &copied)),
                )
                .child(
                    Button::new(format!("share:{}:open", s.site), "Open")
                        .small()
                        .on_click(move |_, _, cx| Opener::open_url(cx, &url)),
                );
        }
        let (env, site, device) = (env.clone(), s.site.clone(), s.device.clone());
        actions = actions.child(
            Button::new(format!("share:{}:unshare", s.site), "Unshare").small().style(ButtonStyle::Destructive).on_click(
                move |_, window, cx| {
                    let answer = window.prompt(
                        PromptLevel::Warning,
                        &format!("Stop sharing {site}?"),
                        Some(&format!(
                            "Yard signs {device} out of your tailnet and forgets it, so the next share is a new device. Keep the device to start it again without signing in."
                        )),
                        &["Unshare", "Keep the device", "Cancel"],
                        cx,
                    );
                    let (env, site) = (env.clone(), site.clone());
                    cx.spawn(async move |cx| {
                        let keep = match answer.await {
                            Ok(0) => false,
                            Ok(1) => true,
                            _ => return,
                        };
                        cx.update(|cx| unshare(&env, site, keep, cx));
                    })
                    .detach();
                },
            ),
        );
        Row::new(
            s.site.clone(),
            vec![
                s.site.clone().into(),
                s.url.clone().unwrap_or_default().into(),
                yard_core::present::wire_name(&s.state).into(),
                s.device.clone().into(),
            ],
        )
        .extra(actions)
    });
    let table = Table::new("shares", columns(), rows.collect())
        .actions(260.)
        .empty("No shares. Share a site to open it from your other devices, on your tailnet only.", None);
    div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .children(errors(env, "share:", cx))
        .child(table)
        .child(crate::widgets::text(
            "shares:note",
            "Shares are on your tailnet only: the devices your tailnet's access rules allow reach them; the internet does not.",
        ))
        .into_any_element()
}

/// The Shares toolbar's button.
pub fn actions(env: &AppEnv) -> Vec<AnyElement> {
    let env = env.clone();
    vec![
        Button::new("shares:share", "Share…")
            .style(ButtonStyle::Primary)
            .on_click(move |_, _, cx| super::forms::open(&env, super::forms::Inline::Share, cx))
            .into_any_element(),
    ]
}
