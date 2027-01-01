//! Where a webhook may go: an `https` URL whose host is a public address.
//!
//! Clients name the URL, so without these checks anyone who may subscribe could make the
//! server send requests into its own network. A name is checked again at each connection
//! (`post.rs`): what it stands for can change.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use axum::http::{HeaderValue, Uri};
use tokio_rustls::rustls::pki_types::ServerName;

pub const NO_URL: &str = "`delivery.url` must be an absolute https URL";

/// The longest URL a subscription may name.
const LONGEST: usize = 4096;

/// The addresses a server of this build may send webhooks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Public,
    /// This machine too, and there without TLS: for tests. A release build has no such
    /// value, so nothing can turn it on in production.
    #[cfg(any(test, debug_assertions))]
    Loopback,
}

impl Reach {
    pub fn allows(self, address: IpAddr) -> bool {
        self.allows_loopback(address) || is_public(address)
    }

    #[cfg(any(test, debug_assertions))]
    fn allows_loopback(self, address: IpAddr) -> bool {
        self == Self::Loopback && address.is_loopback()
    }

    #[cfg(not(any(test, debug_assertions)))]
    #[allow(clippy::unused_self)]
    const fn allows_loopback(self, _: IpAddr) -> bool {
        false
    }
}

/// A URL that was checked, taken apart for a request.
#[derive(Clone, Debug)]
pub struct Target {
    /// The name in lower case, or the address (an IPv6 one without its brackets).
    pub host: String,
    pub port: u16,
    /// The name the certificate has to be for; `None` for a URL without TLS.
    pub tls: Option<ServerName<'static>>,
    /// The `Host` header.
    pub authority: HeaderValue,
    pub path: Uri,
}

impl Target {
    /// What is wrong with `url` otherwise.
    pub fn read(url: &str, reach: Reach) -> Result<Self, &'static str> {
        if url.len() > LONGEST {
            return Err("`delivery.url` is longer than 4096 characters");
        }
        // `Uri` drops a fragment without a word, and takes a backslash for a path.
        if url.contains('#') {
            return Err("`delivery.url` must have no fragment");
        }
        if !url
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'\\')
        {
            return Err(NO_URL);
        }
        let uri = Uri::try_from(url).map_err(|_| NO_URL)?;
        let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
            return Err(NO_URL);
        };
        if authority.as_str().contains('@') {
            return Err("`delivery.url` must have no user name and no password");
        }
        let host = authority.host();
        let host = host.strip_prefix('[').unwrap_or(host);
        let host = host.strip_suffix(']').unwrap_or(host).to_ascii_lowercase();
        let name = ServerName::try_from(host.clone()).map_err(|_| NO_URL)?;
        let literal = host.parse().ok();
        let tls = match scheme {
            "https" => Some(name),
            "http" if literal.is_some_and(|address| reach.allows_loopback(address)) => None,
            _ => return Err(NO_URL),
        };
        if literal.is_some_and(|address| !reach.allows(address)) {
            return Err("`delivery.url` must be a public address");
        }
        let standard = if tls.is_some() { 443 } else { 80 };
        // Its `Display` writes the `/` that `https://a.example?b=c` leaves out.
        let path = uri.path_and_query().map(ToString::to_string);
        Ok(Self {
            port: authority.port_u16().unwrap_or(standard),
            authority: HeaderValue::from_str(authority.as_str()).map_err(|_| NO_URL)?,
            path: Uri::try_from(path.unwrap_or_default()).map_err(|_| NO_URL)?,
            host,
            tls,
        })
    }
}

/// Whether the whole internet reaches `address`, by the special-purpose registries of the
/// IANA. An IPv6 address that stands for an IPv4 one is as public as that is.
pub fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => {
            embedded(address).map_or_else(|| is_public_v6(address), is_public_v4)
        }
    }
}

/// The IPv4 address a connection to `address` ends at: `::ffff:a.b.c.d`, and
/// `64:ff9b::a.b.c.d` behind a NAT64.
fn embedded(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let [.., high, low] = address.segments();
    let nat64 = Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, high, low);
    let translated = address == nat64;
    address
        .to_ipv4_mapped()
        .or_else(|| translated.then(|| Ipv4Addr::from((u32::from(high) << 16) | u32::from(low))))
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    const SPECIAL: [(Ipv4Addr, u32); 15] = [
        (Ipv4Addr::UNSPECIFIED, 8),           // this network
        (Ipv4Addr::new(10, 0, 0, 0), 8),      // private
        (Ipv4Addr::new(100, 64, 0, 0), 10),   // shared by a provider's customers
        (Ipv4Addr::new(127, 0, 0, 0), 8),     // loopback
        (Ipv4Addr::new(169, 254, 0, 0), 16),  // link local, cloud metadata
        (Ipv4Addr::new(172, 16, 0, 0), 12),   // private
        (Ipv4Addr::new(192, 0, 0, 0), 24),    // protocol assignments
        (Ipv4Addr::new(192, 0, 2, 0), 24),    // documentation
        (Ipv4Addr::new(192, 88, 99, 0), 24),  // 6to4 relays
        (Ipv4Addr::new(192, 168, 0, 0), 16),  // private
        (Ipv4Addr::new(198, 18, 0, 0), 15),   // benchmarks
        (Ipv4Addr::new(198, 51, 100, 0), 24), // documentation
        (Ipv4Addr::new(203, 0, 113, 0), 24),  // documentation
        (Ipv4Addr::new(224, 0, 0, 0), 4),     // multicast
        (Ipv4Addr::new(240, 0, 0, 0), 4),     // reserved, broadcast
    ];
    let bits = u32::from(address);
    !SPECIAL
        .iter()
        .any(|(network, length)| (bits ^ u32::from(*network)) >> (32 - length) == 0)
}

/// Only `2000::/3` is handed out at all.
fn is_public_v6(address: Ipv6Addr) -> bool {
    const SPECIAL: [(Ipv6Addr, u32); 4] = [
        (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23), // protocol assignments, Teredo
        (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32), // documentation
        (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16), // 6to4: any IPv4 address
        (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20), // documentation
    ];
    let bits = u128::from(address);
    bits >> 125 == 1
        && !SPECIAL
            .iter()
            .any(|(network, length)| (bits ^ u128::from(*network)) >> (128 - length) == 0)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("8.8.8.8")]
    #[case("1.1.1.1")]
    #[case("100.63.255.255")]
    #[case("100.128.0.0")]
    #[case("172.15.255.255")]
    #[case("172.32.0.0")]
    #[case("169.253.255.255")]
    #[case("192.0.1.1")]
    #[case("223.255.255.255")]
    #[case("2606:4700:4700::1111")]
    #[case("2001:200::1")]
    #[case("2a00:1450:4001::1")]
    #[case("::ffff:8.8.8.8")]
    #[case("64:ff9b::808:808")]
    fn a_public_address_is_reached(#[case] address: &str) {
        assert!(Reach::Public.allows(address.parse().unwrap()), "{address}");
    }

    #[rstest]
    #[case("0.0.0.0")]
    #[case("0.1.2.3")]
    #[case("10.0.0.1")]
    #[case("100.64.0.1")]
    #[case("100.127.255.255")]
    #[case("127.0.0.1")]
    #[case("127.255.0.1")]
    #[case("169.254.169.254")]
    #[case("172.16.0.1")]
    #[case("172.31.255.255")]
    #[case("192.0.0.8")]
    #[case("192.0.2.1")]
    #[case("192.88.99.1")]
    #[case("192.168.0.1")]
    #[case("198.18.0.1")]
    #[case("198.19.255.255")]
    #[case("198.51.100.1")]
    #[case("203.0.113.1")]
    #[case("224.0.0.1")]
    #[case("239.255.255.255")]
    #[case("240.0.0.1")]
    #[case("255.255.255.255")]
    #[case("::")]
    #[case("::1")]
    #[case("::7f00:1")]
    #[case("::ffff:127.0.0.1")]
    #[case("::ffff:10.0.0.1")]
    #[case("::ffff:169.254.169.254")]
    #[case("64:ff9b::7f00:1")]
    #[case("64:ff9b::a00:1")]
    #[case("64:ff9b:1::808:808")]
    #[case("2002:7f00:1::")]
    #[case("2002:808:808::")]
    #[case("2001::1")]
    #[case("2001:db8::1")]
    #[case("3fff::1")]
    #[case("fc00::1")]
    #[case("fd12:3456::1")]
    #[case("fe80::1")]
    #[case("fec0::1")]
    #[case("ff02::1")]
    #[case("100::1")]
    #[case("4000::1")]
    fn any_other_address_is_not(#[case] address: &str) {
        assert!(!Reach::Public.allows(address.parse().unwrap()), "{address}");
    }

    /// The tests' reach adds this machine and nothing else.
    #[rstest]
    #[case("127.0.0.1", true)]
    #[case("::1", true)]
    #[case("8.8.8.8", true)]
    #[case("10.0.0.1", false)]
    #[case("169.254.169.254", false)]
    #[case("0.0.0.0", false)]
    fn loopback_is_reached_in_tests(#[case] address: &str, #[case] reached: bool) {
        assert_eq!(Reach::Loopback.allows(address.parse().unwrap()), reached);
    }

    #[rstest]
    #[case(
        "https://hooks.example.com/a/b?c=d",
        "hooks.example.com",
        443,
        "/a/b?c=d"
    )]
    #[case("https://hooks.example.com", "hooks.example.com", 443, "/")]
    #[case("https://hooks.example.com:8443/", "hooks.example.com", 8443, "/")]
    #[case("https://hooks.example.com?a=b", "hooks.example.com", 443, "/?a=b")]
    #[case("https://8.8.8.8/", "8.8.8.8", 443, "/")]
    #[case("https://[2606:4700:4700::1111]/", "2606:4700:4700::1111", 443, "/")]
    fn a_url_is_taken_apart(
        #[case] url: &str,
        #[case] host: &str,
        #[case] port: u16,
        #[case] path: &str,
    ) {
        let target = Target::read(url, Reach::Public).unwrap();
        assert_eq!((&*target.host, target.port), (host, port));
        assert_eq!(target.path.to_string(), path);
        assert!(target.tls.is_some());
        assert!(url.contains(target.authority.to_str().unwrap()));
    }

    #[rstest]
    #[case::http("http://hooks.example.com/")]
    #[case::other_scheme("ftp://hooks.example.com/")]
    #[case::relative("/hook")]
    #[case::no_host("https:///hook")]
    #[case::no_scheme("hooks.example.com/hook")]
    #[case::user("https://user@hooks.example.com/")]
    #[case::password("https://user:secret@hooks.example.com/")]
    #[case::host_as_user("https://hooks.example.com@127.0.0.1/")]
    #[case::fragment("https://hooks.example.com/#a")]
    #[case::empty_fragment("https://hooks.example.com/#")]
    #[case::backslash("https://hooks.example.com\\@127.0.0.1/")]
    #[case::space("https://hooks.example.com/a b")]
    #[case::line_break("https://hooks.example.com/\r\nx: y")]
    #[case::not_ascii("https://훅.example.com/")]
    #[case::loopback("https://127.0.0.1/")]
    #[case::loopback_v6("https://[::1]/")]
    #[case::mapped("https://[::ffff:127.0.0.1]/")]
    #[case::metadata("https://169.254.169.254/latest/meta-data")]
    #[case::private("https://10.0.0.1:8443/")]
    fn another_url_is_refused(#[case] url: &str) {
        assert!(Target::read(url, Reach::Public).is_err(), "{url}");
    }

    #[test]
    fn a_url_has_a_longest_length() {
        let url = |length| format!("https://a.example/{}", "a".repeat(length - 18));
        assert!(Target::read(&url(LONGEST), Reach::Public).is_ok());
        assert!(Target::read(&url(LONGEST + 1), Reach::Public).is_err());
    }

    #[rstest]
    #[case("http://127.0.0.1:8000/", true)]
    #[case("http://[::1]:8000/", true)]
    #[case("http://localhost:8000/", false)]
    #[case("http://8.8.8.8/", false)]
    #[case("http://hooks.example.com/", false)]
    #[case("http://10.0.0.1/", false)]
    fn only_loopback_goes_without_tls_in_tests(#[case] url: &str, #[case] good: bool) {
        assert_eq!(Target::read(url, Reach::Loopback).is_ok(), good, "{url}");
    }
}
