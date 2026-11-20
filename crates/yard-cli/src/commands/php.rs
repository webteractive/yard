//! `yard php`: list, install, uninstall and default.

use super::sources::with_trust;
use super::{Ctx, Outcome, run_job};
use crate::cli::ConfigAction;
use crate::client::protocol_version;
use crate::output::{for_agents, table};
use serde_json::Value;
use yard_proto::methods::{self, PhpConfigParams, PhpListParams, PhpParams};
use yard_proto::{ErrorCode, PhpInfo, YardError};

pub async fn list(ctx: &Ctx, available: bool) -> Outcome {
    // Without the flag the params stay null, which every yardd answers.
    let params = if available {
        serde_json::to_value(PhpListParams { available }).unwrap_or_default()
    } else {
        Value::Null
    };
    let mut client = ctx.client().await?;
    // A yardd before 2.11 ignores the params and would answer the installed versions alone.
    let protocol = &client.hello.protocol;
    if available && protocol_version(protocol) < Some((2, 11)) {
        return Err(YardError::new(
            ErrorCode::ProtocolMismatch,
            format!("yardd speaks protocol {protocol}, which lists only installed PHP versions"),
        )
        .with_hint("yard stop && yard start")
        .into());
    }
    let versions: Vec<PhpInfo> = client.call(methods::PHP_LIST, params).await?;
    ctx.emit(&versions, || {
        let rows: Vec<Vec<String>> = versions.iter().map(row).collect();
        let mut out = table(&["VERSION", "KIND", "DEFAULT", "SITES", "POOL"], &rows);
        // brew's thread-safe and debug builds of each line, which `yard php install` adds.
        let variants: Vec<String> = versions
            .iter()
            .filter(|p| !p.variants.is_empty())
            .map(|p| format!("Variants of {}: yard php install {}\n", p.version, p.variants.join(" | ")))
            .collect();
        if !variants.is_empty() {
            out.push('\n');
            out.push_str(&variants.concat());
        }
        out.push('\n');
        out.push_str(&for_agents("yard php list"));
        out
    });
    Ok(0)
}

fn row(php: &PhpInfo) -> Vec<String> {
    let sites = if php.sites.is_empty() { "-".to_string() } else { php.sites.join(", ") };
    let pool = match (&php.pool, php.installed) {
        (_, false) => format!("not installed → yard php install {}", php.version),
        (Some(state), true) => state.clone(),
        (None, true) => "-".into(),
    };
    // An older yardd sends no kind; its builds are all brew's plain ones.
    let kind = php.kind.clone().unwrap_or_else(|| "brew".into());
    vec![php.version.clone(), kind, if php.default { "yes" } else { "" }.into(), sites, pool]
}

pub async fn install(ctx: &Ctx, version: String) -> Outcome {
    let done = format!("Installed PHP {version}.\n");
    let params = PhpParams { php: version };
    with_trust(ctx, || run_job(ctx, methods::PHP_INSTALL, params.clone(), || done.clone())).await
}

pub async fn uninstall(ctx: &Ctx, version: String) -> Outcome {
    let done = format!("Removed PHP {version}.\n");
    run_job(ctx, methods::PHP_UNINSTALL, PhpParams { php: version }, || done).await
}

pub async fn set_default(ctx: &Ctx, version: String) -> Outcome {
    // runtime.default (protocol 2.14) says what the move made yardd write; php.default does not.
    let params = methods::RuntimeSpecParams { key: "php".into(), spec: version.clone() };
    let set: Option<yard_proto::RuntimeDefaultSet> =
        ctx.client().await?.call(methods::RUNTIME_DEFAULT, params).await?;
    let set = set.unwrap_or_default();
    ctx.emit(&set, || {
        let mut out = format!("PHP {version} is now the default.\n");
        for line in &set.written {
            out.push_str(&format!("Yard {line}\n"));
        }
        out
    });
    Ok(0)
}

pub async fn config(ctx: &Ctx, action: ConfigAction) -> Outcome {
    let mut client = ctx.client().await?;
    match action {
        ConfigAction::Get { key, php } => {
            let params = PhpConfigParams { php, key: key.clone(), value: None };
            let value: Option<String> = client.call(methods::PHP_CONFIG_GET, params).await?;
            ctx.emit(&value, || match &value {
                Some(v) => format!("{v}\n"),
                None => format!("{key} is not overridden; php.ini's default applies.\n"),
            });
        }
        ConfigAction::Set { key, value, php } => {
            let shown = php.clone().map_or_else(|| "the default PHP".to_string(), |v| format!("PHP {v}"));
            let params = PhpConfigParams { php, key: key.clone(), value: Some(value.clone()) };
            client.call::<_, ()>(methods::PHP_CONFIG_SET, params).await?;
            ctx.emit(&(), || format!("{key} = {value} for {shown}.\n"));
        }
        ConfigAction::Unset { key, php } => {
            let params = PhpConfigParams { php, key: key.clone(), value: None };
            let removed: bool = client.call(methods::PHP_CONFIG_UNSET, params).await?;
            ctx.emit(&removed, || match removed {
                true => format!("Removed the {key} override.\n"),
                false => format!("{key} was not overridden.\n"),
            });
        }
    }
    Ok(0)
}
