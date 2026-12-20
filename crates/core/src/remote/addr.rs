//! Проверка адреса: сервер принимает только локальную сеть.
//!
//! Слушающий порт не должен случайно оказаться выставленным наружу (проброс, VPN, публичный
//! интерфейс). Поэтому соединение с публичного адреса отклоняется ещё до TLS.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Приватный, петлевой или link-local адрес.
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_local_v4(v4),
        IpAddr::V6(v6) => is_local_v6(v6),
    }
}

fn is_local_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
        // CGNAT и диапазоны, которые встречаются в домашних сетях провайдеров.
        || ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1])
}

fn is_local_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_local_v4(v4);
    }
    ip.is_loopback() || ip.is_unspecified()
        // fc00::/7 — unique local, fe80::/10 — link-local.
        || (ip.segments()[0] & 0xfe00) == 0xfc00
        || (ip.segments()[0] & 0xffc0) == 0xfe80
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(s: &str) -> bool {
        is_local(s.parse().unwrap())
    }

    #[test]
    fn private_ranges_are_local() {
        for ip in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "172.31.255.255", "192.168.1.20", "169.254.7.7", "100.64.0.1", "::1", "fd00::1", "fe80::1", "::ffff:192.168.0.2"] {
            assert!(local(ip), "{ip}");
        }
    }

    #[test]
    fn public_addresses_are_not() {
        for ip in ["8.8.8.8", "172.32.0.1", "100.128.0.1", "2001:4860:4860::8888", "::ffff:8.8.8.8"] {
            assert!(!local(ip), "{ip}");
        }
    }
}
