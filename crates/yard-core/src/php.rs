//! PHP versions Yard supports (spec §4.1).

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;
use yard_proto::{ErrorCode, YardError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhpVersion {
    pub major: u8,
    pub minor: u8,
}

const fn v(major: u8, minor: u8) -> PhpVersion {
    PhpVersion { major, minor }
}

pub const SUPPORTED: [PhpVersion; 11] =
    [v(7, 0), v(7, 1), v(7, 2), v(7, 3), v(7, 4), v(8, 0), v(8, 1), v(8, 2), v(8, 3), v(8, 4), v(8, 5)];

impl PhpVersion {
    /// What yardd writes as `default_php` when none is written and it is installed
    /// (explicit-defaults spec §2.2), and what a site is offered while nothing is written.
    pub const FIRST_DEFAULT: PhpVersion = v(8, 4);
}

impl fmt::Display for PhpVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

impl FromStr for PhpVersion {
    type Err = YardError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let unsupported = || {
            YardError::new(
                ErrorCode::InvalidArgument,
                format!("PHP {s:?} is not supported; Yard supports 7.0–8.5"),
            )
        };
        let (major, minor) = s.split_once('.').ok_or_else(unsupported)?;
        let parsed = v(major.parse().map_err(|_| unsupported())?, minor.parse().map_err(|_| unsupported())?);
        if SUPPORTED.contains(&parsed) { Ok(parsed) } else { Err(unsupported()) }
    }
}

impl Serialize for PhpVersion {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PhpVersion {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(|e: YardError| serde::de::Error::custom(e.message))
    }
}

impl PhpVersion {
    /// Any `major.minor` from 7.0 to 9.x, written as it prints: a user build's line (runtimes
    /// spec §10.1), which may be one brew does not carry (`8.6`). Below 7.0 is refused.
    pub fn parse_line(s: &str) -> Result<PhpVersion, YardError> {
        let bad =
            || YardError::new(ErrorCode::InvalidArgument, format!("{s:?} is not a PHP version such as 8.4"));
        let (major, minor) = s.split_once('.').ok_or_else(bad)?;
        let parsed = v(major.parse().map_err(|_| bad())?, minor.parse().map_err(|_| bad())?);
        if parsed.to_string() != s {
            return Err(bad());
        }
        match parsed.major {
            ..7 => Err(YardError::new(
                ErrorCode::InvalidArgument,
                format!("PHP {s} is not supported: PHP builds below 7.0 are not supported"),
            )),
            10.. => Err(bad()),
            _ => Ok(parsed),
        }
    }
}

/// The labels shivammathur's tap builds as variants of every line (runtimes spec §10.1); any
/// other label names a build the user made.
pub const VARIANTS: [&str; 3] = ["zts", "debug", "debug-zts"];

/// The part of a build's name after its line: `[a-z][a-z0-9-]*`, at most 32 characters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BuildLabel(String);

impl BuildLabel {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is one of brew's variants rather than a user build.
    pub fn is_variant(&self) -> bool {
        VARIANTS.contains(&self.0.as_str())
    }
}

impl FromStr for BuildLabel {
    type Err = YardError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let ok = s.len() <= 32
            && s.starts_with(|c: char| c.is_ascii_lowercase())
            && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if ok {
            Ok(BuildLabel(s.to_string()))
        } else {
            Err(YardError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "{s:?} is not a PHP build label: lowercase letters, digits and -, starting with a letter, at most 32 characters"
                ),
            ))
        }
    }
}

/// Where a build comes from (runtimes spec §10.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildKind {
    /// brew's `php@<line>`.
    Plain,
    /// brew's `php@<line>-zts`, `-debug` or `-debug-zts`.
    Variant,
    /// A prefix the user compiled, named by `~/.yard/runtimes/php/<build>.toml`.
    Path,
}

/// A PHP as Yard names it: a line and, for anything but brew's plain build, a label (`8.4`,
/// `8.4-zts`, `8.4-asan`). A plain build reads, prints and names its files as its line did.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhpBuild {
    pub version: PhpVersion,
    pub label: Option<BuildLabel>,
}

impl PhpBuild {
    pub fn kind(&self) -> BuildKind {
        match &self.label {
            None => BuildKind::Plain,
            Some(l) if l.is_variant() => BuildKind::Variant,
            Some(_) => BuildKind::Path,
        }
    }

    pub fn is_plain(&self) -> bool {
        self.label.is_none()
    }

    /// The line's three variant builds, in `VARIANTS`' order.
    pub fn variants(v: PhpVersion) -> [PhpBuild; 3] {
        VARIANTS.map(|l| PhpBuild { version: v, label: Some(BuildLabel(l.to_string())) })
    }
}

impl From<PhpVersion> for PhpBuild {
    fn from(version: PhpVersion) -> Self {
        PhpBuild { version, label: None }
    }
}

impl fmt::Display for PhpBuild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.label {
            None => write!(f, "{}", self.version),
            Some(l) => write!(f, "{}-{}", self.version, l.as_str()),
        }
    }
}

impl FromStr for PhpBuild {
    type Err = YardError;

    /// A plain or variant build's line must be one Yard supports; a user build's may be any
    /// line from 7.0 on.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let Some((line, label)) = s.split_once('-') else {
            return Ok(PhpBuild::from(s.parse::<PhpVersion>()?));
        };
        let label: BuildLabel = label.parse()?;
        let version = if label.is_variant() { line.parse()? } else { PhpVersion::parse_line(line)? };
        Ok(PhpBuild { version, label: Some(label) })
    }
}

impl Serialize for PhpBuild {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PhpBuild {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(|e: YardError| serde::de::Error::custom(e.message))
    }
}

/// The Homebrew formula for a plain or variant build; `None` for a user build. In the tap 8.5
/// is the plain `php` formula (and `php-zts`, …), but its `php@8.5` aliases install them, so
/// one form works for every line.
pub fn formula(b: &PhpBuild) -> Option<String> {
    (b.kind() != BuildKind::Path).then(|| format!("shivammathur/php/php@{b}"))
}

/// The IANA zone `/etc/localtime` links to, for php.ini's `date.timezone`; `UTC` otherwise.
pub fn system_timezone(localtime_link: Option<&std::path::Path>) -> String {
    localtime_link
        .and_then(|p| p.to_str())
        .and_then(|s| s.split_once("zoneinfo/"))
        .map(|(_, zone)| zone.to_string())
        .filter(|z| !z.is_empty())
        .unwrap_or_else(|| "UTC".to_string())
}

/// The full version a keg runs, from its Cellar directory name or the path a keg's `opt`
/// link resolves to (`../Cellar/php@7.3/7.3.33_8`): `7.3.33`, without brew's `_N` revision.
/// `None` for a name that is not a dotted version.
pub fn full_version(cellar: &str) -> Option<String> {
    let name = cellar.trim_end_matches('/').rsplit('/').next()?;
    let version = match name.rsplit_once('_') {
        Some((version, revision)) if !revision.is_empty() && revision.bytes().all(|b| b.is_ascii_digit()) => {
            version
        }
        _ => name,
    };
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    (version.split('.').count() >= 2 && version.split('.').all(numeric)).then(|| version.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yard_proto::ErrorCode;

    #[test]
    fn full_version_strips_revision() {
        assert_eq!(full_version("7.3.33_8").as_deref(), Some("7.3.33"));
        assert_eq!(full_version("8.4.3").as_deref(), Some("8.4.3"));
        assert_eq!(full_version("../Cellar/php@7.3/7.3.33_8").as_deref(), Some("7.3.33"));
        assert_eq!(full_version("/opt/homebrew/Cellar/php/8.5.0_1/").as_deref(), Some("8.5.0"));
        assert_eq!(full_version("8.4.3_12").as_deref(), Some("8.4.3"), "a revision of two digits");
        for bad in ["", "HEAD-abc123", "php@7.3", "7", "7.3.x", "_8", "../Cellar/php@7.3/"] {
            assert_eq!(full_version(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn supported_php_range_is_7_0_to_8_5() {
        for bad in ["6.9", "8.6", "5.6", "8", "8.x", ""] {
            let e = bad.parse::<PhpVersion>().unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidArgument, "{bad}");
        }
        assert!("8.6".parse::<PhpVersion>().unwrap_err().message.contains("7.0–8.5"));
        assert_eq!("7.0".parse::<PhpVersion>().unwrap().to_string(), "7.0");
        assert_eq!("8.5".parse::<PhpVersion>().unwrap().to_string(), "8.5");
        assert_eq!(SUPPORTED.len(), 11);
        assert_eq!(PhpVersion::FIRST_DEFAULT.to_string(), "8.4");
        assert!("7.4".parse::<PhpVersion>().unwrap() < "8.0".parse().unwrap());
    }

    #[test]
    fn formula_names() {
        assert_eq!(formula(&"7.1".parse().unwrap()).as_deref(), Some("shivammathur/php/php@7.1"));
        assert_eq!(formula(&"8.5".parse().unwrap()).as_deref(), Some("shivammathur/php/php@8.5"));
    }

    #[test]
    fn build_names_parse_and_print() {
        for s in ["8.4", "7.0", "8.5-zts", "8.4-debug", "8.4-debug-zts", "8.4-asan", "8.6-dev", "9.0-x1"] {
            assert_eq!(s.parse::<PhpBuild>().unwrap().to_string(), s);
        }
        assert_eq!("8.4".parse::<PhpBuild>().unwrap(), PhpBuild::from("8.4".parse::<PhpVersion>().unwrap()));
        assert_eq!("8.4".parse::<PhpBuild>().unwrap().kind(), BuildKind::Plain);
        assert_eq!("8.4-zts".parse::<PhpBuild>().unwrap().kind(), BuildKind::Variant);
        assert_eq!("8.6-dev".parse::<PhpBuild>().unwrap().kind(), BuildKind::Path);
        for bad in [
            "8.6", "8.6-zts", "6.9-asan", "5.6", "8.4-", "8.4-Zts", "8.4-1x", "8.4 zts", "8.4-a_b", "8",
            "08.4-x",
        ] {
            assert_eq!(bad.parse::<PhpBuild>().unwrap_err().code, ErrorCode::InvalidArgument, "{bad}");
        }
        assert!("6.9-asan".parse::<PhpBuild>().unwrap_err().message.contains("7.0"));
        let long = format!("8.4-{}", "a".repeat(33));
        assert!(long.parse::<PhpBuild>().is_err());
        assert!(format!("8.4-{}", "a".repeat(32)).parse::<PhpBuild>().is_ok());
        let v: PhpBuild = serde_json::from_str("\"8.4-zts\"").unwrap();
        assert_eq!(serde_json::to_string(&v).unwrap(), "\"8.4-zts\"");
        let variants: Vec<String> =
            PhpBuild::variants("8.4".parse().unwrap()).iter().map(ToString::to_string).collect();
        assert_eq!(variants, ["8.4-zts", "8.4-debug", "8.4-debug-zts"]);
        assert!("8.4".parse::<PhpBuild>().unwrap().is_plain());
    }

    #[test]
    fn build_formulas() {
        let f = |s: &str| formula(&s.parse().unwrap());
        assert_eq!(f("8.4").as_deref(), Some("shivammathur/php/php@8.4"));
        assert_eq!(f("8.5-debug-zts").as_deref(), Some("shivammathur/php/php@8.5-debug-zts"));
        assert_eq!(f("8.4-asan"), None);
    }

    #[test]
    fn builds_order_by_version_then_label() {
        let mut v: Vec<PhpBuild> =
            ["8.4-zts", "7.4", "8.4", "8.4-debug"].iter().map(|s| s.parse().unwrap()).collect();
        v.sort();
        let names: Vec<String> = v.iter().map(ToString::to_string).collect();
        assert_eq!(names, ["7.4", "8.4", "8.4-debug", "8.4-zts"]);
    }

    #[test]
    fn timezone_from_localtime_link() {
        let link = std::path::Path::new("/var/db/timezone/zoneinfo/Asia/Manila");
        assert_eq!(system_timezone(Some(link)), "Asia/Manila");
        assert_eq!(system_timezone(Some(std::path::Path::new("/usr/share/zoneinfo/UTC"))), "UTC");
        assert_eq!(system_timezone(Some(std::path::Path::new("/weird"))), "UTC");
        assert_eq!(system_timezone(None), "UTC");
    }

    #[test]
    fn serde_as_string() {
        let v: PhpVersion = serde_json::from_str("\"7.1\"").unwrap();
        assert_eq!(serde_json::to_string(&v).unwrap(), "\"7.1\"");
    }
}
