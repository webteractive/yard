//! All runtimes (runtimes spec §13): every runtime Yard knows, PHP, Node, Composer and the
//! user's own from `~/.yard/runtimes`, with the recipes that did not load above the table. The
//! selected recipe runtime is installed, made the default and uninstalled here; PHP and Node open
//! their own screens.

use super::{errors, job, quick};
use crate::env::AppEnv;
use crate::widgets::button::{Button, ButtonStyle};
use crate::widgets::picker::Picker;
use crate::widgets::table::{Column, Row, Table};
use crate::widgets::theme::{Theme, Typography};
use gpui::{AnyElement, App, IntoElement, ParentElement, SharedString, Styled, Window, div, prelude::*, px};
use yard_app_model::hint::Screen;
use yard_app_model::runtimes::{OpenScreen, RuntimeControl, controls, row};
use yard_client::api;
use yard_proto::RuntimeSummary;
use yard_proto::methods::{RuntimeInstallParams, RuntimeSpecParams, RuntimeVersionParams};

/// The table's columns, with their widths; each title is read out by VoiceOver.
pub fn columns() -> Vec<Column> {
    vec![
        Column::fixed("Runtime", 120.),
        Column::flex("From").grow(2.),
        Column::flex("Installed"),
        Column::fixed("Default", 100.).pill(),
    ]
}

/// The selected runtime's controls (the app rule: not repeated on every row).
fn runtime_controls(env: &AppEnv, s: &RuntimeSummary) -> Vec<AnyElement> {
    let key = s.key.clone();
    controls(s)
        .into_iter()
        .map(|c| match c {
            RuntimeControl::Open(screen) => {
                let (label, target) = match screen {
                    OpenScreen::Php => ("Open PHP", Screen::Php),
                    OpenScreen::Node => ("Open Node", Screen::Node),
                };
                let e = env.clone();
                Button::new(format!("runtime:{key}:open"), label)
                    .small()
                    .on_click(move |_, _, cx| crate::window::main::open(&e, target.clone(), cx))
                    .into_any_element()
            }
            RuntimeControl::Install { listed, free } => {
                let mut bar = crate::widgets::bar();
                if !listed.is_empty() {
                    let options: Vec<SharedString> =
                        listed.iter().map(|v| SharedString::from(v.clone())).collect();
                    let (e, k, name) = (env.clone(), key.clone(), s.name.clone());
                    bar = bar.child(
                        Picker::new(format!("runtime:{key}:version"), "Install version…", options, None)
                            .placeholder("Install version…")
                            .on_select(move |i, _, cx| {
                                let v = listed[i].clone();
                                job(
                                    &e,
                                    format!("runtime:{k}:install"),
                                    api::RUNTIME_INSTALL,
                                    RuntimeInstallParams {
                                        key: k.clone(),
                                        spec: Some(v.clone()),
                                        path: None,
                                    },
                                    format!("Install {name} {v}"),
                                    cx,
                                )
                            }),
                    );
                }
                if free {
                    let (e, k) = (env.clone(), key.clone());
                    bar = bar.child(
                        Button::new(format!("runtime:{key}:install:open"), "Install…").small().on_click(
                            move |_, _, cx| {
                                // The sheet installs the runtime shown here, which is the first
                                // one until a row is clicked.
                                e.nav.update(cx, |n, _| n.runtime_key = Some(k.clone()));
                                super::forms::open(&e, super::forms::Inline::RuntimeInstall, cx)
                            },
                        ),
                    );
                }
                bar.into_any_element()
            }
            RuntimeControl::MakeDefault(v) => {
                let (e, k) = (env.clone(), key.clone());
                Button::new(format!("runtime:{key}:{v}:default"), format!("Make {v} default"))
                    .small()
                    .on_click(move |_, _, cx| {
                        quick(
                            &e,
                            format!("runtime:{k}:default"),
                            api::RUNTIME_DEFAULT,
                            RuntimeSpecParams { key: k.clone(), spec: v.clone() },
                            cx,
                        )
                    })
                    .into_any_element()
            }
            RuntimeControl::Uninstall(v) => {
                let (e, k, name) = (env.clone(), key.clone(), s.name.clone());
                Button::new(format!("runtime:{key}:{v}:uninstall"), format!("Uninstall {v}"))
                    .small()
                    .style(ButtonStyle::Destructive)
                    .on_click(move |_, _, cx| {
                        job(
                            &e,
                            format!("runtime:{k}:uninstall"),
                            api::RUNTIME_UNINSTALL,
                            RuntimeVersionParams { key: k.clone(), version: v.clone() },
                            format!("Uninstall {name} {v}"),
                            cx,
                        )
                    })
                    .into_any_element()
            }
        })
        .collect()
}

pub fn runtimes(env: &AppEnv, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = Theme::of(window);
    let list = env
        .state
        .read(cx)
        .runtimes
        .value
        .clone()
        .unwrap_or(yard_proto::RuntimesList { runtimes: vec![], errors: vec![] });
    let shown = env
        .nav
        .read(cx)
        .runtime_key
        .clone()
        .filter(|k| list.runtimes.iter().any(|r| &r.key == k))
        .or_else(|| list.runtimes.first().map(|r| r.key.clone()));
    let rows = list.runtimes.iter().map(|s| {
        let r = row(s);
        Row::new(r.key.clone(), vec![r.name.into(), r.from.into(), r.installed.into(), r.default.into()])
    });
    let pick = env.clone();
    let table = div().debug_selector(|| "runtimes:table".into()).child(
        Table::new("runtimes", columns(), rows.collect())
            .selected(shown.clone().map(SharedString::from))
            .on_select(move |key, _, cx| {
                pick.nav.update(cx, |n, cx| {
                    n.runtime_key = Some(key.to_string());
                    cx.notify();
                });
            })
            .empty("No runtimes.", None),
    );
    let mut page = div().flex().flex_col().gap(px(12.)).children(errors(env, "runtime:", cx));
    if !list.errors.is_empty() {
        page = page.child(
            div().debug_selector(|| "runtimes:errors".into()).flex().flex_col().gap(px(4.)).children(
                list.errors.iter().enumerate().map(|(i, e)| {
                    div()
                        .type_secondary()
                        .text_color(t.c.text_secondary)
                        .child(crate::widgets::text(format!("runtimes:error:{i}"), e.message.clone()))
                }),
            ),
        );
    }
    page = page.child(table);
    if let Some(s) = shown.as_ref().and_then(|k| list.runtimes.iter().find(|r| &r.key == k)) {
        page = page.child(
            // Named for the runtime, so its controls read as that runtime's.
            div()
                .id("runtime:selected")
                .role(gpui::Role::Group)
                .aria_label(SharedString::from(s.name.clone()))
                .debug_selector(|| "runtime:selected".into())
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .type_section()
                        .child(crate::widgets::text("runtime:selected:title", s.name.clone())),
                )
                .child(crate::widgets::bar().children(runtime_controls(env, s))),
        );
    }
    page.into_any_element()
}
