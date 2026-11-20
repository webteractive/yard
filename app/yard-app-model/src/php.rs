//! The PHP screen's choices (runtimes spec §10): which variant builds a row offers, and how a
//! row names its build's kind.

use yard_proto::PhpInfo;

/// The variant builds a row's **Install variant…** picker lists: a plain line's that are not
/// installed. Nothing for a variant or a user build, or from a yardd older than protocol 2.16.
pub fn variant_choices(info: &PhpInfo) -> Vec<String> {
    match info.kind.as_deref() {
        Some("brew") => info.variants.clone(),
        _ => vec![],
    }
}

/// What a row's Kind column says: a variant's label (`zts`), `path` for a user build, nothing
/// for brew's plain build (or a row from an older yardd, which has only those).
pub fn kind_label(info: &PhpInfo) -> String {
    match info.kind.as_deref() {
        Some("variant") => info.version.split_once('-').map(|(_, l)| l.to_string()).unwrap_or_default(),
        Some("path") => "path".into(),
        _ => String::new(),
    }
}

/// Whether Yard installs and removes the build (brew's), so its row offers Install and
/// Uninstall…: a user build is the user's file, which Yard only checks.
pub fn yard_installs(info: &PhpInfo) -> bool {
    info.kind.as_deref() != Some("path")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(version: &str, kind: Option<&str>, variants: &[&str]) -> PhpInfo {
        PhpInfo {
            version: version.into(),
            default: false,
            installed: true,
            sites: vec![],
            pool: None,
            kind: kind.map(str::to_string),
            variants: variants.iter().map(|v| v.to_string()).collect(),
        }
    }

    #[test]
    fn a_plain_row_offers_its_variants_and_nothing_else_does() {
        let plain = row("8.4", Some("brew"), &["8.4-debug", "8.4-debug-zts"]);
        assert_eq!(variant_choices(&plain), ["8.4-debug", "8.4-debug-zts"]);
        assert!(variant_choices(&row("8.4-zts", Some("variant"), &[])).is_empty());
        assert!(variant_choices(&row("8.4-asan", Some("path"), &["8.4-zts"])).is_empty());
        // An older yardd sends neither kind nor variants.
        assert!(variant_choices(&row("8.4", None, &[])).is_empty());
    }

    #[test]
    fn a_rows_kind_is_its_label_or_path() {
        assert_eq!(kind_label(&row("8.4", Some("brew"), &[])), "");
        assert_eq!(kind_label(&row("8.4", None, &[])), "");
        assert_eq!(kind_label(&row("8.4-zts", Some("variant"), &[])), "zts");
        assert_eq!(kind_label(&row("8.4-debug-zts", Some("variant"), &[])), "debug-zts");
        assert_eq!(kind_label(&row("8.4-asan", Some("path"), &[])), "path");
    }

    #[test]
    fn only_brews_builds_are_installed_and_removed_by_yard() {
        assert!(yard_installs(&row("8.4", Some("brew"), &[])));
        assert!(yard_installs(&row("8.4-zts", Some("variant"), &[])));
        assert!(yard_installs(&row("8.4", None, &[])));
        assert!(!yard_installs(&row("8.4-asan", Some("path"), &[])));
    }
}
