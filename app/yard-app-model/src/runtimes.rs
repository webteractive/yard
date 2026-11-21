//! The Runtimes screen's decisions (runtimes spec §13): each runtime's row, and what its
//! selected item offers. PHP and Node have screens of their own; a recipe runtime is installed,
//! made the default and uninstalled here.

use yard_proto::RuntimeSummary;

/// A screen another runtime's row opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenScreen {
    Php,
    Node,
}

/// What the selected runtime offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeControl {
    /// PHP's and Node's own screen.
    Open(OpenScreen),
    /// Install a version: `listed` are the recipe's versions not installed yet, for a picker;
    /// `free` offers a spec field too (a recipe with an index lists only its pinned versions).
    Install {
        listed: Vec<String>,
        free: bool,
    },
    MakeDefault(String),
    /// Only for a version Yard installed, never a path the user did.
    Uninstall(String),
}

/// One row of the table: the runtime, where it comes from, its installed versions and default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeRow {
    pub key: String,
    pub name: String,
    pub from: String,
    pub installed: String,
    pub default: String,
}

pub fn row(s: &RuntimeSummary) -> RuntimeRow {
    RuntimeRow {
        key: s.key.clone(),
        name: s.name.clone(),
        from: s.file.clone().unwrap_or_else(|| s.origin.clone()),
        installed: if s.installed.is_empty() { "none".into() } else { s.installed.join(", ") },
        default: s.default.clone().unwrap_or_default(),
    }
}

fn open(s: &RuntimeSummary) -> Option<OpenScreen> {
    match s.kind.as_deref() {
        Some("php") => Some(OpenScreen::Php),
        Some("node") => Some(OpenScreen::Node),
        Some(_) => None,
        // An older yardd sends no kind: its php and node are the ones it carries.
        None => match s.key.as_str() {
            "php" => Some(OpenScreen::Php),
            "node" => Some(OpenScreen::Node),
            _ => None,
        },
    }
}

pub fn controls(s: &RuntimeSummary) -> Vec<RuntimeControl> {
    if let Some(screen) = open(s) {
        return vec![RuntimeControl::Open(screen)];
    }
    let listed: Vec<String> = s.listed.iter().filter(|v| !s.installed.contains(v)).rev().cloned().collect();
    // Composer's carried recipe lists only its pinned LTS and installs any channel from its index.
    let free = s.listed.is_empty() || s.origin == "carried";
    let mut out = vec![RuntimeControl::Install { listed, free }];
    for v in &s.installed {
        if s.default.as_deref() != Some(v.as_str()) {
            out.push(RuntimeControl::MakeDefault(v.clone()));
        }
        if !s.paths.contains(v) {
            out.push(RuntimeControl::Uninstall(v.clone()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn summary(v: serde_json::Value) -> RuntimeSummary {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn php_and_node_rows_open_their_screens() {
        let php = summary(
            json!({"key": "php", "name": "PHP", "origin": "carried", "shims": ["php"], "installed": ["8.4"], "default": "8.4", "kind": "php"}),
        );
        assert_eq!(controls(&php), [RuntimeControl::Open(OpenScreen::Php)]);
        let node = summary(
            json!({"key": "node", "name": "Node", "origin": "carried", "shims": ["node"], "installed": [], "default": null}),
        );
        assert_eq!(controls(&node), [RuntimeControl::Open(OpenScreen::Node)], "an older yardd sends no kind");
    }

    #[test]
    fn a_recipe_row_offers_its_listed_versions() {
        let bun = summary(json!({
            "key": "bun", "name": "Bun", "origin": "user", "file": "/Users/me/.yard/runtimes/bun.toml",
            "shims": ["bun", "bunx"], "installed": ["1.2.4"], "default": "1.2.4", "kind": "recipe",
            "listed": ["1.1.0", "1.2.4", "1.3.0"]
        }));
        assert_eq!(row(&bun).from, "/Users/me/.yard/runtimes/bun.toml");
        assert_eq!(
            controls(&bun),
            [
                RuntimeControl::Install { listed: vec!["1.3.0".into(), "1.1.0".into()], free: false },
                RuntimeControl::Uninstall("1.2.4".into()),
            ]
        );
        let composer = summary(
            json!({"key": "composer", "name": "Composer", "origin": "carried", "shims": ["composer"], "installed": [], "default": null, "kind": "recipe", "listed": ["2.2.32"]}),
        );
        assert!(matches!(&controls(&composer)[0], RuntimeControl::Install { free: true, .. }));
    }

    #[test]
    fn a_path_version_offers_no_uninstall() {
        let py = summary(json!({
            "key": "py", "name": "Python", "origin": "user", "shims": ["py"], "installed": ["3.9", "3.12"],
            "default": "3.12", "kind": "recipe", "listed": ["3.9", "3.12"], "paths": ["3.9"]
        }));
        assert_eq!(
            controls(&py),
            [
                RuntimeControl::Install { listed: vec![], free: false },
                RuntimeControl::MakeDefault("3.9".into()),
                RuntimeControl::Uninstall("3.12".into()),
            ]
        );
    }
}
