//! Where Homebrew keeps what Yard runs. Yard reads these paths and never writes under them.

use crate::php::BuildKind;
use crate::{PhpBuild, PhpVersion};
use std::path::{Path, PathBuf};
use yard_proto::{ErrorCode, YardError};

pub const DEFAULT_PREFIX: &str = "/opt/homebrew";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brew {
    pub prefix: PathBuf,
}

impl Brew {
    pub fn new(prefix: impl Into<PathBuf>) -> Self {
        Self { prefix: prefix.into() }
    }

    /// `YARD_BREW_PREFIX` if set, which tests use to point Yard at a fake brew, else
    /// [`Brew::detect`].
    pub fn from_env(exists: &dyn Fn(&Path) -> bool) -> Result<Brew, YardError> {
        Self::from_var(std::env::var_os("YARD_BREW_PREFIX").map(PathBuf::from), exists)
    }

    pub fn from_var(prefix: Option<PathBuf>, exists: &dyn Fn(&Path) -> bool) -> Result<Brew, YardError> {
        match prefix {
            Some(prefix) => Ok(Brew::new(prefix)),
            None => Self::detect(exists),
        }
    }

    pub fn detect(exists: &dyn Fn(&Path) -> bool) -> Result<Brew, YardError> {
        let brew = Brew::new(DEFAULT_PREFIX);
        if exists(&brew.brew_bin()) {
            Ok(brew)
        } else {
            Err(YardError::new(ErrorCode::BrewMissing, "Homebrew is not installed at /opt/homebrew")
                .with_hint("install Homebrew from https://brew.sh"))
        }
    }

    /// The environment every `brew` job runs with: no sweep of the formulae that depend on
    /// the one being installed or removed, which can rebuild unrelated ones for minutes.
    pub fn job_env() -> Vec<(String, String)> {
        vec![("HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK".into(), "1".into())]
    }

    /// `brew` itself, run by absolute path like every other binary Yard starts.
    pub fn brew_bin(&self) -> PathBuf {
        self.prefix.join("bin/brew")
    }

    /// brew's `fnm`, which installs Node versions into Yard's `node/` (M4c spec §3).
    pub fn fnm_bin(&self) -> PathBuf {
        self.prefix.join("bin/fnm")
    }

    /// The public roots brew's `ca-certificates` keeps, which every `openssl@<n>/cert.pem`
    /// links to: what brew's PHP trusts by default.
    pub fn ca_certificates(&self) -> PathBuf {
        self.prefix.join("etc/ca-certificates/cert.pem")
    }

    pub fn nginx_bin(&self) -> PathBuf {
        self.prefix.join("opt/nginx/bin/nginx")
    }

    /// brew's cloudflared, which runs every tunnel (tunnels spec §7).
    pub fn cloudflared_bin(&self) -> PathBuf {
        self.prefix.join("opt/cloudflared/bin/cloudflared")
    }

    pub fn dnsmasq_bin(&self) -> PathBuf {
        self.prefix.join("opt/dnsmasq/sbin/dnsmasq")
    }

    pub fn nginx_mime_types(&self) -> PathBuf {
        self.prefix.join("etc/nginx/mime.types")
    }

    pub fn nginx_fastcgi_params(&self) -> PathBuf {
        self.prefix.join("etc/nginx/fastcgi_params")
    }

    pub fn php_conf_d(&self, b: &PhpBuild) -> PathBuf {
        self.prefix.join(format!("etc/php/{b}/conf.d"))
    }

    /// The keg for `b`: `opt/php@<b>` (`php@8.4`, `php@8.4-zts`), else the unversioned keg
    /// (`opt/php` for a plain build, `opt/php-<label>` for a variant) when its Cellar version has
    /// the build's line, which is how the tap ships 8.5. A user build is never a keg.
    pub fn php_opt(
        &self,
        b: &PhpBuild,
        exists: &dyn Fn(&Path) -> bool,
        read_link: &dyn Fn(&Path) -> Option<PathBuf>,
    ) -> Result<PathBuf, YardError> {
        let missing = || {
            YardError::new(ErrorCode::PhpNotInstalled, format!("PHP {b} is not installed"))
                .with_hint(format!("yard php install {b}"))
        };
        if b.kind() == BuildKind::Path {
            return Err(missing());
        }
        let versioned = self.prefix.join(format!("opt/php@{b}"));
        if exists(&versioned) {
            return Ok(versioned);
        }
        let unversioned = match &b.label {
            None => self.prefix.join("opt/php"),
            Some(label) => self.prefix.join(format!("opt/php-{}", label.as_str())),
        };
        let line = read_link(&unversioned)
            .and_then(|target| target.file_name().map(|n| n.to_string_lossy().into_owned()))
            .and_then(|full| {
                let mut parts = full.split('.');
                Some(format!("{}.{}", parts.next()?, parts.next()?))
            });
        if exists(&unversioned) && line.as_deref() == Some(b.version.to_string().as_str()) {
            return Ok(unversioned);
        }
        Err(missing())
    }

    /// Every plain and variant build of a supported line whose keg `php_opt` finds, oldest
    /// first, a line's plain build before its variants.
    pub fn installed_php_builds(
        &self,
        exists: &dyn Fn(&Path) -> bool,
        read_link: &dyn Fn(&Path) -> Option<PathBuf>,
    ) -> Vec<PhpBuild> {
        crate::php::SUPPORTED
            .into_iter()
            .flat_map(|v| std::iter::once(PhpBuild::from(v)).chain(PhpBuild::variants(v)))
            .filter(|b| self.php_opt(b, exists, read_link).is_ok())
            .collect()
    }

    /// Every supported version whose keg `php_opt` finds, oldest first. Read from brew
    /// rather than recorded, so a version installed with brew directly counts too.
    pub fn installed_php(
        &self,
        exists: &dyn Fn(&Path) -> bool,
        read_link: &dyn Fn(&Path) -> Option<PathBuf>,
    ) -> Vec<PhpVersion> {
        crate::php::SUPPORTED
            .into_iter()
            .filter(|v| self.php_opt(&(*v).into(), exists, read_link).is_ok())
            .collect()
    }

    /// A binary in a version's keg: `php`, `pecl`, `phpize`, `php-config`.
    pub fn php_bin(opt: &Path, name: &str) -> PathBuf {
        opt.join("bin").join(name)
    }

    pub fn php_fpm(opt: &Path) -> PathBuf {
        opt.join("sbin/php-fpm")
    }

    /// `FORMULA_MISSING` when `bin` is absent. A Cellar directory without the binary
    /// is a broken install, which `brew install` would skip, so its hint is reinstall.
    pub fn require_formula(
        &self,
        name: &str,
        bin: &Path,
        exists: &dyn Fn(&Path) -> bool,
    ) -> Result<(), YardError> {
        if exists(bin) {
            return Ok(());
        }
        let verb = if exists(&self.prefix.join("Cellar").join(name)) { "reinstall" } else { "install" };
        Err(YardError::new(
            ErrorCode::FormulaMissing,
            format!("{name} is not installed ({} is missing)", bin.display()),
        )
        .with_hint(format!("brew {verb} {name}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PhpBuild, PhpVersion};
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use yard_proto::ErrorCode;

    fn v(s: &str) -> PhpVersion {
        s.parse().unwrap()
    }

    fn exists_in(set: &[&str]) -> impl Fn(&Path) -> bool {
        let set: HashSet<PathBuf> = set.iter().map(PathBuf::from).collect();
        move |p| set.contains(p)
    }

    fn links(map: &[(&str, &str)]) -> impl Fn(&Path) -> Option<PathBuf> {
        let map: HashMap<PathBuf, PathBuf> =
            map.iter().map(|(a, b)| (PathBuf::from(a), PathBuf::from(b))).collect();
        move |p| map.get(p).cloned()
    }

    fn brew() -> Brew {
        Brew::new("/opt/homebrew")
    }

    #[test]
    fn fixed_paths() {
        let b = brew();
        assert_eq!(b.nginx_bin(), Path::new("/opt/homebrew/opt/nginx/bin/nginx"));
        assert_eq!(b.dnsmasq_bin(), Path::new("/opt/homebrew/opt/dnsmasq/sbin/dnsmasq"));
        assert_eq!(b.nginx_mime_types(), Path::new("/opt/homebrew/etc/nginx/mime.types"));
        assert_eq!(b.nginx_fastcgi_params(), Path::new("/opt/homebrew/etc/nginx/fastcgi_params"));
        assert_eq!(b.php_conf_d(&v("8.4").into()), Path::new("/opt/homebrew/etc/php/8.4/conf.d"));
    }

    #[test]
    fn ca_certificates_is_the_formulas_bundle() {
        assert_eq!(brew().ca_certificates(), Path::new("/opt/homebrew/etc/ca-certificates/cert.pem"));
    }

    #[test]
    fn installed_php_lists_resolvable_kegs() {
        let ex = exists_in(&["/opt/homebrew/opt/php@7.1", "/opt/homebrew/opt/php"]);
        let ln = links(&[("/opt/homebrew/opt/php", "../Cellar/php/8.5.1")]);
        assert_eq!(brew().installed_php(&ex, &ln), vec![v("7.1"), v("8.5")]);
        assert_eq!(Brew::php_bin(Path::new("/o/php@7.1"), "pecl"), Path::new("/o/php@7.1/bin/pecl"));
    }

    #[test]
    fn missing_php_hint_is_yard_php_install() {
        let e = brew().php_opt(&v("7.3").into(), &exists_in(&[]), &links(&[])).unwrap_err();
        assert_eq!(e.code, ErrorCode::PhpNotInstalled);
        assert_eq!(e.hint.as_deref(), Some("yard php install 7.3"));
    }

    #[test]
    fn versioned_keg_wins() {
        let ex = exists_in(&["/opt/homebrew/opt/php@8.4"]);
        let opt = brew().php_opt(&v("8.4").into(), &ex, &links(&[])).unwrap();
        assert_eq!(opt, Path::new("/opt/homebrew/opt/php@8.4"));
        assert_eq!(Brew::php_fpm(&opt), Path::new("/opt/homebrew/opt/php@8.4/sbin/php-fpm"));
    }

    #[test]
    fn php_8_5_resolves_via_plain_php_keg() {
        let ex = exists_in(&["/opt/homebrew/opt/php"]);
        let ln = links(&[("/opt/homebrew/opt/php", "../Cellar/php/8.5.11")]);
        assert_eq!(brew().php_opt(&v("8.5").into(), &ex, &ln).unwrap(), Path::new("/opt/homebrew/opt/php"));
    }

    #[test]
    fn php_8_5_does_not_match_a_different_plain_keg() {
        let ex = exists_in(&["/opt/homebrew/opt/php"]);
        let ln = links(&[("/opt/homebrew/opt/php", "../Cellar/php/8.6.0")]);
        let e = brew().php_opt(&v("8.5").into(), &ex, &ln).unwrap_err();
        assert_eq!(e.code, ErrorCode::PhpNotInstalled);
        assert_eq!(e.hint.as_deref(), Some("yard php install 8.5"));
    }

    /// `opt/<keg>` paths that exist, and `opt/<keg>` links into the Cellar at a version.
    fn fake_kegs(
        kegs: &[&str],
        linked: &[(&str, &str)],
    ) -> (Brew, impl Fn(&Path) -> bool, impl Fn(&Path) -> Option<PathBuf>) {
        let root = Path::new("/opt/homebrew");
        let mut present: HashSet<PathBuf> = kegs.iter().map(|k| root.join(k)).collect();
        present.extend(linked.iter().map(|(k, _)| root.join(k)));
        let links: HashMap<PathBuf, PathBuf> = linked
            .iter()
            .map(|(k, v)| {
                let formula = k.trim_start_matches("opt/");
                (root.join(k), PathBuf::from(format!("../Cellar/{formula}/{v}")))
            })
            .collect();
        (brew(), move |p: &Path| present.contains(p), move |p: &Path| links.get(p).cloned())
    }

    #[test]
    fn variant_kegs_are_found_and_8_5_reads_its_cellar() {
        let (brew, exists, read_link) =
            fake_kegs(&["opt/php@8.4", "opt/php@8.4-zts"], &[("opt/php", "8.5.0"), ("opt/php-zts", "8.5.0")]);
        let b = |s: &str| s.parse::<PhpBuild>().unwrap();
        assert!(brew.php_opt(&b("8.4-zts"), &exists, &read_link).unwrap().ends_with("opt/php@8.4-zts"));
        assert!(brew.php_opt(&b("8.5"), &exists, &read_link).unwrap().ends_with("opt/php"));
        assert!(brew.php_opt(&b("8.5-zts"), &exists, &read_link).unwrap().ends_with("opt/php-zts"));
        assert!(brew.php_opt(&b("8.4-debug"), &exists, &read_link).is_err());
        let names: Vec<String> =
            brew.installed_php_builds(&exists, &read_link).iter().map(ToString::to_string).collect();
        assert_eq!(names, ["8.4", "8.4-zts", "8.5", "8.5-zts"]);
    }

    #[test]
    fn plain_8_5_is_not_its_zts_keg() {
        let (brew, exists, read_link) = fake_kegs(&[], &[("opt/php-zts", "8.5.0")]);
        assert!(brew.php_opt(&"8.5".parse().unwrap(), &exists, &read_link).is_err());
        assert!(brew.php_opt(&"8.5-zts".parse().unwrap(), &exists, &read_link).is_ok());
    }

    #[test]
    fn a_user_build_is_never_a_keg() {
        let (brew, exists, read_link) = fake_kegs(&["opt/php@8.4-asan"], &[]);
        assert!(brew.php_opt(&"8.4-asan".parse().unwrap(), &exists, &read_link).is_err());
    }

    #[test]
    fn yard_brew_prefix_overrides_detection() {
        let b = Brew::from_var(Some(PathBuf::from("/fake")), &exists_in(&[])).unwrap();
        assert_eq!(b.prefix, Path::new("/fake"));
        let e = Brew::from_var(None, &exists_in(&[])).unwrap_err();
        assert_eq!(e.code, ErrorCode::BrewMissing);
    }

    #[test]
    fn missing_brew_is_reported() {
        let e = Brew::detect(&exists_in(&[])).unwrap_err();
        assert_eq!(e.code, ErrorCode::BrewMissing);
        assert!(e.hint.unwrap().contains("https://brew.sh"));
        assert_eq!(
            Brew::detect(&exists_in(&["/opt/homebrew/bin/brew"])).unwrap().prefix,
            Path::new("/opt/homebrew")
        );
    }

    #[test]
    fn missing_formula_hint_says_install() {
        let b = brew();
        let e = b.require_formula("nginx", &b.nginx_bin(), &exists_in(&[])).unwrap_err();
        assert_eq!(e.code, ErrorCode::FormulaMissing);
        assert_eq!(e.hint.as_deref(), Some("brew install nginx"));
        assert!(
            b.require_formula("nginx", &b.nginx_bin(), &exists_in(&["/opt/homebrew/opt/nginx/bin/nginx"]))
                .is_ok()
        );
    }

    #[test]
    fn empty_keg_hint_says_reinstall() {
        let b = brew();
        let e = b
            .require_formula("dnsmasq", &b.dnsmasq_bin(), &exists_in(&["/opt/homebrew/Cellar/dnsmasq"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::FormulaMissing);
        assert_eq!(e.hint.as_deref(), Some("brew reinstall dnsmasq"));
    }
}
