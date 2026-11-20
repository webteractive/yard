//! Which PHP builds are installed and where each one's prefix is (runtimes spec §10): the two
//! questions every caller used to ask brew directly.

use crate::brew::Brew;
use crate::{Paths, PhpBuild};
use std::path::{Path, PathBuf};
use yard_proto::YardError;

/// Every installed build, oldest first.
pub fn installed(
    paths: &Paths,
    brew: &Brew,
    exists: &dyn Fn(&Path) -> bool,
    read_link: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Vec<PhpBuild> {
    let _ = paths;
    brew.installed_php(exists, read_link).into_iter().map(PhpBuild::from).collect()
}

/// The build's prefix, holding `bin/php`, `sbin/php-fpm`, `bin/phpize` and `bin/php-config`;
/// `PHP_NOT_INSTALLED` with the command that installs it.
pub fn prefix(
    paths: &Paths,
    brew: &Brew,
    b: &PhpBuild,
    exists: &dyn Fn(&Path) -> bool,
    read_link: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Result<PathBuf, YardError> {
    let _ = paths;
    brew.php_opt(b, exists, read_link)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yard_proto::ErrorCode;

    #[test]
    fn plain_kegs_are_installed_builds_and_a_missing_one_names_its_install() {
        let kegs = ["/b/opt/php@7.1", "/b/opt/php@8.4"];
        let exists = |p: &Path| kegs.iter().any(|k| Path::new(k) == p);
        let read_link = |_: &Path| None;
        let (paths, brew) = (Paths::new("/r"), Brew::new("/b"));
        let names: Vec<String> =
            installed(&paths, &brew, &exists, &read_link).iter().map(ToString::to_string).collect();
        assert_eq!(names, ["7.1", "8.4"]);
        let b = |s: &str| s.parse::<PhpBuild>().unwrap();
        assert_eq!(
            prefix(&paths, &brew, &b("8.4"), &exists, &read_link).unwrap(),
            Path::new("/b/opt/php@8.4")
        );
        let e = prefix(&paths, &brew, &b("8.4-zts"), &exists, &read_link).unwrap_err();
        assert_eq!(e.code, ErrorCode::PhpNotInstalled);
        assert_eq!(e.hint.as_deref(), Some("yard php install 8.4-zts"));
    }
}
