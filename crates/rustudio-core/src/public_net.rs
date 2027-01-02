//! The public internet and everything else: which addresses are on this
//! device, its network or a range kept for special purposes, and web requests
//! that must not reach those.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Whether `ip` is on the public internet: not this device, its network, or
/// a range IANA keeps for special purposes.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(matches!(a, 0 | 10 | 127 | 224..=255)
                || (a == 100 && b & 0xc0 == 64)
                || (a == 169 && b == 254)
                || (a == 172 && b & 0xf0 == 16)
                || (a == 192 && (b == 168 || (b == 0 && matches!(c, 0 | 2)) || (b == 88 && c == 99)))
                || (a == 198 && (b & 0xfe == 18 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            // NAT64, as mobile networks without IPv4 give for a v4 host.
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return is_public(IpAddr::V4(embedded_v4(v6)));
            }
            // Global unicast, less Teredo and the other 2001::/23 protocols,
            // documentation and 6to4 (both can carry a private v4 address).
            s[0] & 0xe000 == 0x2000
                && !(s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0xdb8))
                && s[0] != 0x2002
                && !(s[0] == 0x3fff && s[1] < 0x1000)
        }
    }
}

fn embedded_v4(v6: Ipv6Addr) -> Ipv4Addr {
    let o = v6.octets();
    Ipv4Addr::new(o[12], o[13], o[14], o[15])
}

/// Whether a URL's host says by itself that it isn't public: an address, or a
/// name of this device. For the browser, which tells nobody where a name leads.
pub fn is_private_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    match host.parse::<IpAddr>() {
        Ok(ip) => !is_public(ip),
        Err(_) => host == "localhost" || host.ends_with(".localhost"),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use checked::agent;

#[cfg(not(target_arch = "wasm32"))]
mod checked {
    use super::*;
    use ureq::config::{Config, ConfigBuilder};
    use ureq::typestate::AgentScope;
    use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
    use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

    /// Looks a host up, and refuses it when any address isn't `allowed`. The
    /// connection is made to the addresses checked here, so a second DNS answer
    /// can't swap them.
    #[derive(Debug)]
    struct Checked {
        dns: DefaultResolver,
        allowed: fn(IpAddr) -> bool,
        refusal: fn(&str, IpAddr) -> String,
    }

    impl Resolver for Checked {
        fn resolve(&self, uri: &ureq::http::Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
            let found = self.dns.resolve(uri, config, timeout)?;
            match found.iter().find(|a| !(self.allowed)(a.ip())) {
                Some(a) => {
                    let why = (self.refusal)(uri.host().unwrap_or("the host"), a.ip());
                    Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, why).into())
                }
                None => Ok(found),
            }
        }
    }

    /// A client whose every connection, redirects included, goes to an
    /// `allowed` address ([`is_public`]); any other fails with `refusal`'s text
    /// for the host and its address.
    pub fn agent(config: ConfigBuilder<AgentScope>, allowed: fn(IpAddr) -> bool, refusal: fn(&str, IpAddr) -> String) -> ureq::Agent {
        // (a proxy would look the host up itself, unchecked)
        let config = config.proxy(None).build();
        ureq::Agent::with_parts(config, DefaultConnector::default(), Checked { dns: DefaultResolver::default(), allowed, refusal })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_are_public() {
        for ip in ["8.8.8.8", "100.128.0.1", "172.32.0.1", "192.0.1.1", "2606:4700::1111", "64:ff9b::808:808"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "0.0.0.0", "10.1.2.3", "100.64.0.1", "127.0.0.1", "169.254.169.254", "172.16.0.1", "172.31.255.255", "192.168.1.1", "198.18.0.1", "224.0.0.1",
            "255.255.255.255", "::", "::1", "::ffff:127.0.0.1", "::ffff:8.8.8.8", "fe80::1", "fc00::1", "fd12::1", "ff02::1", "2001::1", "2001:db8::1",
            "2002:7f00:1::", "64:ff9b::7f00:1", "64:ff9b::a00:1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn hosts_that_name_this_device_or_its_network() {
        for host in ["localhost", "LocalHost.", "api.localhost", "127.0.0.1", "[::1]", "[::ffff:10.0.0.1]", "192.168.0.7"] {
            assert!(is_private_host(host), "{host}");
        }
        for host in ["example.com", "localhost.example.com", "8.8.8.8", "[2606:4700::1111]"] {
            assert!(!is_private_host(host), "{host}");
        }
    }
}
