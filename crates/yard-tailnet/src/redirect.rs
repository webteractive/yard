//! Port 80 on the device answers every request with a redirect to the https URL.

/// The longest request line read before giving up on a visitor.
pub const MAX_LINE: usize = 8192;

/// The 308 for a request head that holds at least its request line, or `None` while the line
/// has not ended within [`MAX_LINE`] bytes (the caller reads more, or drops the visitor), and
/// `None` while the device has no DNS name: a redirect is only ever to the device itself. A
/// target that is not a plain path redirects to the root.
pub fn response(head: &[u8], dns_name: &str) -> Option<Vec<u8>> {
    if !yard_core::tunnel::valid_host(dns_name) {
        return None;
    }
    let end = head.iter().take(MAX_LINE).position(|&b| b == b'\n')?;
    let line = &head[..end];
    let target = line
        .split(|&b| b == b' ')
        .nth(1)
        .filter(|t| t.starts_with(b"/") && t.iter().all(|b| b.is_ascii_graphic()))
        .map_or("/", |t| std::str::from_utf8(t).unwrap_or("/"));
    Some(
        format!(
            "HTTP/1.1 308 Permanent Redirect\r\nLocation: https://{dns_name}{target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_answers_308_to_https() {
        let r = response(b"GET /a?b HTTP/1.1\r\nHost: x\r\n\r\n", "d.example").unwrap();
        let r = String::from_utf8(r).unwrap();
        assert!(r.starts_with("HTTP/1.1 308 Permanent Redirect\r\n"), "{r}");
        assert!(r.contains("\r\nLocation: https://d.example/a?b\r\n"), "{r}");
        assert!(r.ends_with("\r\n\r\n"), "{r}");
    }

    #[test]
    fn redirect_goes_to_the_root_for_an_odd_target() {
        for head in [
            &b"GET * HTTP/1.1\r\n\r\n"[..],
            b"GET http://evil/ HTTP/1.1\r\n\r\n",
            b"GET /a\x01b HTTP/1.1\r\n\r\n",
        ] {
            let r = String::from_utf8(response(head, "d.example").unwrap()).unwrap();
            assert!(r.contains("\r\nLocation: https://d.example/\r\n"), "{r}");
        }
    }

    #[test]
    fn redirect_needs_the_devices_name() {
        // With no name yet, "https://" + "//evil.example/" would send a visitor elsewhere.
        for name in ["", "evil.example/x", "a b", "d.example\r\nSet-Cookie: x"] {
            assert!(response(b"GET //evil.example/ HTTP/1.1\r\n\r\n", name).is_none(), "{name:?}");
        }
    }

    #[test]
    fn redirect_drops_a_request_line_over_8k() {
        let mut head = b"GET /".to_vec();
        head.extend(std::iter::repeat_n(b'a', MAX_LINE));
        assert!(response(&head, "d.example").is_none());
        assert!(response(b"GET / HTTP/1.1", "d.example").is_none(), "no line end yet");
    }
}
