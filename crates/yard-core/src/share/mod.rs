//! Shares (tailnet sharing spec): device names, the names of a share's unit and port entries.

pub mod control;
pub mod words;

/// Every share unit's name starts with this; it is also the WireGuard port entry's prefix.
pub const UNIT_PREFIX: &str = "share-";

/// The Keychain service holding each share's node state, one item per site (spec §6).
pub const KEYCHAIN_SERVICE: &str = "dev.more.yard.tailnet";

/// A device name's hash characters: `a-z` and `2-9` without the ones that read alike.
pub const HASH_CHARS: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";

/// The longest `--name` prefix, so `<prefix>-<6>` fits a DNS label.
pub const MAX_PREFIX: usize = 56;

/// The unit running a site's share, and its `ports.toml` entry for the WireGuard UDP port.
pub fn unit(site: &str) -> String {
    format!("{UNIT_PREFIX}{site}")
}

/// The `ports.toml` entry for nginx's loopback listener a site's share connects to.
pub fn listener_entry(site: &str) -> String {
    format!("nginx-{UNIT_PREFIX}{site}")
}

/// A new device name: `<prefix>-<6 characters>`, the prefix `<adjective>-<animal>` unless one
/// is given (already checked with [`valid_prefix`]). Drawn from the OS's random source.
pub fn generate(prefix: Option<&str>) -> String {
    let pick = |n: usize| random_below(n as u32) as usize;
    let prefix = match prefix {
        Some(p) => p.to_string(),
        None => format!(
            "{}-{}",
            words::ADJECTIVES[pick(words::ADJECTIVES.len())],
            words::ANIMALS[pick(words::ANIMALS.len())]
        ),
    };
    let hash: String = (0..6).map(|_| HASH_CHARS[pick(HASH_CHARS.len())] as char).collect();
    format!("{prefix}-{hash}")
}

fn random_below(n: u32) -> u32 {
    // SAFETY: arc4random_uniform takes a plain integer and has no preconditions.
    unsafe { libc::arc4random_uniform(n) }
}

/// A `--name` prefix: lowercase letters, digits and `-`, 1 to 56 characters, not starting or
/// ending with `-`.
pub fn valid_prefix(prefix: &str) -> bool {
    prefix.len() <= MAX_PREFIX && valid_device(prefix)
}

/// A whole device name: a DNS label, lowercase letters, digits and `-`, 1 to 63 characters,
/// not starting or ending with `-`.
pub fn valid_device(device: &str) -> bool {
    (1..=63).contains(&device.len())
        && !device.starts_with('-')
        && !device.ends_with('-')
        && device.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A sign-in link Yard will show or open: Tailscale's login host over https, with a path, no
/// user info, no whitespace or control characters, 512 bytes at most. Anything else from a unit
/// is dropped (plan Review Focus 1).
pub fn valid_login_url(url: &str) -> bool {
    url.len() <= 512
        && url
            .strip_prefix("https://login.tailscale.com/")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_graphic()))
}

#[cfg(test)]
mod tests {
    use super::words::{ADJECTIVES, ANIMALS};
    use super::*;

    #[test]
    fn generated_names_have_the_shape() {
        let n = generate(None);
        let (prefix, hash) = n.rsplit_once('-').unwrap();
        assert_eq!(hash.len(), 6);
        assert!(hash.bytes().all(|b| HASH_CHARS.contains(&b)));
        assert_eq!(prefix.split('-').count(), 2);
        assert!(valid_device(&n));
        assert!(generate(Some("blog")).starts_with("blog-"));
        assert_ne!(generate(None), generate(None));
    }

    #[test]
    fn hash_chars_leave_out_lookalikes() {
        for c in [b'l', b'o', b'0', b'1'] {
            assert!(!HASH_CHARS.contains(&c));
        }
    }

    #[test]
    fn prefixes() {
        for ok in ["blog", "a", "my-app-2", &"a".repeat(56)] {
            assert!(valid_prefix(ok), "{ok}");
        }
        for bad in ["", "-a", "a-", "Blog", "a_b", "a.b", &"a".repeat(57)] {
            assert!(!valid_prefix(bad), "{bad}");
        }
    }

    #[test]
    fn devices_are_dns_labels() {
        for ok in ["awesome-squid-k7m2q9", "a", &"a".repeat(63)] {
            assert!(valid_device(ok), "{ok}");
        }
        for bad in ["", "Blog-x", "-a", "a-", "a.b", &"a".repeat(64)] {
            assert!(!valid_device(bad), "{bad}");
        }
    }

    #[test]
    fn word_lists_are_plain_labels() {
        assert!(ADJECTIVES.len() >= 200 && ANIMALS.len() >= 200);
        for w in ADJECTIVES.iter().chain(ANIMALS) {
            assert!(!w.is_empty() && w.bytes().all(|b| b.is_ascii_lowercase()), "{w}");
        }
        let longest = ADJECTIVES.iter().map(|a| a.len()).max().unwrap()
            + ANIMALS.iter().map(|a| a.len()).max().unwrap();
        assert!(longest + 1 + 7 <= 63);
    }

    #[test]
    fn word_lists_have_no_repeats() {
        let mut all: Vec<&str> = ADJECTIVES.iter().chain(ANIMALS).copied().collect();
        let n = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), n);
    }

    #[test]
    fn share_names() {
        assert_eq!(unit("blog"), "share-blog");
        assert!(unit("blog").starts_with(UNIT_PREFIX));
        assert_eq!(listener_entry("blog"), "nginx-share-blog");
        assert_eq!(KEYCHAIN_SERVICE, "dev.more.yard.tailnet");
    }

    #[test]
    fn login_urls() {
        assert!(valid_login_url("https://login.tailscale.com/a/1f2e"));
        for bad in [
            "http://login.tailscale.com/a/1f2e",
            "https://login.tailscale.com.evil.com/a",
            "https://u@login.tailscale.com/a",
            "https://login.tailscale.com/a b",
            "https://login.tailscale.com",
            "https://evil.example/a",
        ] {
            assert!(!valid_login_url(bad), "{bad}");
        }
        assert!(!valid_login_url(&format!("https://login.tailscale.com/{}", "a".repeat(512))));
    }
}
