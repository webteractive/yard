//! The installed PHP builds and their prefixes as yardd sees them: `yard_core::php_builds` on
//! the real filesystem (runtimes spec §10).

use std::path::{Path, PathBuf};
use yard_core::brew::Brew;
use yard_core::{Paths, PhpBuild};
use yard_proto::YardError;

fn read_link(p: &Path) -> Option<PathBuf> {
    std::fs::read_link(p).ok()
}

/// Every installed build, oldest first.
pub fn installed(paths: &Paths, brew: &Brew) -> Vec<PhpBuild> {
    yard_core::php_builds::installed(paths, brew, &|p: &Path| p.exists(), &read_link)
}

/// The build's prefix, or `PHP_NOT_INSTALLED` naming the install.
pub fn prefix(paths: &Paths, brew: &Brew, b: &PhpBuild) -> Result<PathBuf, YardError> {
    yard_core::php_builds::prefix(paths, brew, b, &|p: &Path| p.exists(), &read_link)
}
