//! The PROXY protocol v1 header that tells nginx who the visitor is (sharing spec §6).

use std::net::{IpAddr, SocketAddr};

/// `PROXY TCP4|TCP6 <visitor> <loopback> <visitor port> <device port>\r\n` for a visitor
/// address as tsnet reports it. A peer that does not parse is an error, so the connection is
/// closed rather than forwarded unlabelled.
pub fn header(visitor: &str, device_port: u16) -> Result<String, String> {
    let addr: SocketAddr =
        visitor.parse().map_err(|_| format!("the visitor address {visitor:?} does not parse"))?;
    let ip = match addr.ip() {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    let (family, local) = if ip.is_ipv4() { ("TCP4", "127.0.0.1") } else { ("TCP6", "::1") };
    Ok(format!("PROXY {family} {ip} {local} {} {device_port}\r\n", addr.port()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_header_for_v4_and_v6() {
        assert_eq!(header("192.0.2.7:51234", 443).unwrap(), "PROXY TCP4 192.0.2.7 127.0.0.1 51234 443\r\n");
        assert_eq!(
            header("[fd7a:115c:a1e0::1]:40000", 443).unwrap(),
            "PROXY TCP6 fd7a:115c:a1e0::1 ::1 40000 443\r\n"
        );
        assert_eq!(header("[::ffff:192.0.2.7]:5", 443).unwrap(), "PROXY TCP4 192.0.2.7 127.0.0.1 5 443\r\n");
    }

    #[test]
    fn proxy_header_refuses_an_unparsable_peer() {
        for bad in ["garbage", "", "192.0.2.7", "192.0.2.7:x"] {
            assert!(header(bad, 443).is_err(), "{bad}");
        }
    }
}
