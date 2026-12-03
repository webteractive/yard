//! `state/shares.json`: what yardd last heard from each share, for doctor when yardd is down.
//! It never holds a sign-in link or node state. Written user-only.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use yard_core::Paths;
use yard_proto::{ShareInfo, ShareState};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub device: String,
    pub dns_name: Option<String>,
    pub key_expiry: Option<String>,
    pub state: ShareState,
}

pub fn from_infos(infos: &[ShareInfo]) -> BTreeMap<String, Saved> {
    infos
        .iter()
        .map(|i| {
            let saved = Saved {
                device: i.device.clone(),
                dns_name: i.dns_name.clone(),
                key_expiry: i.key_expiry.clone(),
                state: i.state,
            };
            (i.site.clone(), saved)
        })
        .collect()
}

/// Writes beside the file and renames it into place, `0600` from the start.
pub fn write(paths: &Paths, shares: &BTreeMap<String, Saved>) -> std::io::Result<()> {
    let file = paths.shares_state();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(shares).map_err(std::io::Error::other)?;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, &file)
}

/// What the file says; empty when it is missing or does not read.
pub fn read(paths: &Paths) -> BTreeMap<String, Saved> {
    std::fs::read_to_string(paths.shares_state())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}
