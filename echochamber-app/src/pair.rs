//! Device pairing: credentials payload, QR rendering, and QR scanning helpers.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

use qrcode::{Color as QrColor, QrCode};
use rune::Pixels;

pub const PAIR_URI_PREFIX: &str = "echochamber://pair?";

const QR_QUIET_ZONE_MODULES: usize = 4;
const QR_MODULE_PIXELS: usize = 8;
const MAX_SCAN_SIDE: usize = 8192;
const MAX_SCAN_PIXELS: usize = 32 * 1024 * 1024;
const MAX_PAIR_ORIGINS: usize = 8;

/// One HTTP origin (`http://host:port`) a device can try to reach the server at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerOrigin {
    pub host: String,
    pub port: u16,
}

impl ServerOrigin {
    pub fn new(host: impl Into<String>, port: u16) -> Result<Self, String> {
        let host = host.into().trim().to_owned();
        if host.is_empty() {
            return Err("Server host is required".to_owned());
        }
        if host.contains("://") || host.contains(['/', '?', '#', '@']) {
            return Err("Server host must be a host name or IP address, not a URL".to_owned());
        }
        if host.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("Server host must not contain whitespace".to_owned());
        }
        if host == "[]" || host == "[" || host == "]" {
            return Err("Server host must not be empty".to_owned());
        }
        if port == 0 {
            return Err("Server port must be between 1 and 65535".to_owned());
        }
        Ok(Self { host, port })
    }

    pub fn origin_uri(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    fn parse_origin_uri(value: &str) -> Result<Self, String> {
        let value = value.trim();
        let rest = value
            .strip_prefix("http://")
            .ok_or_else(|| "Pairing server origin must start with http://".to_owned())?;
        if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
            return Err(
                "Pairing server origin must not include a path, query, or credentials".to_owned(),
            );
        }
        let (host, port) = if let Some(after_bracket) = rest.strip_prefix('[') {
            let Some((host_body, tail)) = after_bracket.split_once(']') else {
                return Err("Invalid IPv6 server origin".to_owned());
            };
            let Some(port) = tail.strip_prefix(':') else {
                return Err("Pairing server origin is missing a port".to_owned());
            };
            (format!("[{host_body}]"), port)
        } else {
            let Some((host, port)) = rest.rsplit_once(':') else {
                return Err("Pairing server origin is missing a port".to_owned());
            };
            if host.contains(':') {
                return Err("IPv6 server origins must use brackets".to_owned());
            }
            (host.to_owned(), port)
        };
        let port = parse_port(port)?;
        Self::new(host, port)
    }
}

fn parse_port(value: &str) -> Result<u16, String> {
    value
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| "Pairing QR code has an invalid server port".to_owned())
}

/// Server connection details encoded in a pairing QR code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerCredentials {
    pub origins: Vec<ServerOrigin>,
    pub password: String,
}

impl ServerCredentials {
    pub fn new(
        origins: impl IntoIterator<Item = ServerOrigin>,
        password: impl Into<String>,
    ) -> Result<Self, String> {
        let mut deduped = Vec::new();
        for origin in origins {
            if !deduped.contains(&origin) {
                deduped.push(origin);
            }
        }
        if deduped.is_empty() {
            return Err("Pairing QR code must list at least one server origin".to_owned());
        }
        if deduped.len() > MAX_PAIR_ORIGINS {
            return Err(format!(
                "Pairing QR code lists more than {MAX_PAIR_ORIGINS} server origins"
            ));
        }
        Ok(Self {
            origins: deduped,
            password: password.into(),
        })
    }

    pub fn single(
        host: impl Into<String>,
        port: u16,
        password: impl Into<String>,
    ) -> Result<Self, String> {
        Self::new([ServerOrigin::new(host, port)?], password)
    }

    pub fn primary_origin(&self) -> &ServerOrigin {
        &self.origins[0]
    }

    /// URI encoded in the desktop pairing QR code.
    pub fn pairing_uri(&self) -> String {
        let mut uri = PAIR_URI_PREFIX.to_owned();
        for (index, origin) in self.origins.iter().enumerate() {
            if index > 0 {
                uri.push('&');
            }
            uri.push_str("origin=");
            uri.push_str(&percent_encode(&origin.origin_uri()));
        }
        use std::fmt::Write as _;
        let _ = write!(uri, "&password={}", percent_encode(&self.password));
        uri
    }

    /// Parses and validates a scanned pairing QR code.
    ///
    /// The current payload carries repeated `origin=http://host:port` fields. Older payloads with
    /// `host`, `port`, and `password` fields are still accepted as a single origin.
    pub fn parse_pairing_uri(input: &str) -> Result<Self, String> {
        let rest = input
            .trim()
            .strip_prefix(PAIR_URI_PREFIX)
            .ok_or_else(|| "Not an EchoChamber pairing QR code".to_owned())?;
        let mut origins = Vec::new();
        let mut legacy_host = None;
        let mut legacy_port = None;
        let mut password = None;
        for field in rest.split('&') {
            let (key, value) = field
                .split_once('=')
                .ok_or_else(|| "Malformed pairing QR code".to_owned())?;
            let value = percent_decode(value)?;
            match key {
                "origin" => origins.push(ServerOrigin::parse_origin_uri(&value)?),
                "host" => {
                    if legacy_host.replace(value).is_some() {
                        return Err("Duplicate field in pairing QR code: host".to_owned());
                    }
                }
                "port" => {
                    if legacy_port.replace(value).is_some() {
                        return Err("Duplicate field in pairing QR code: port".to_owned());
                    }
                }
                "password" => {
                    if password.replace(value).is_some() {
                        return Err("Duplicate field in pairing QR code: password".to_owned());
                    }
                }
                _ => continue,
            }
        }
        if !origins.is_empty() {
            if legacy_host.is_some() || legacy_port.is_some() {
                return Err("Pairing QR code mixes origin and host/port fields".to_owned());
            }
        } else {
            let host =
                legacy_host.ok_or_else(|| "Pairing QR code is missing the server host".to_owned())?;
            let port =
                legacy_port.ok_or_else(|| "Pairing QR code is missing the server port".to_owned())?;
            origins.push(ServerOrigin::new(host, parse_port(&port)?)?);
        }
        let password =
            password.ok_or_else(|| "Pairing QR code is missing the server password".to_owned())?;
        Self::new(origins, password)
    }
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn percent_decode(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err("Invalid escape in pairing QR code".to_owned());
            }
            let high = hex_digit(bytes[index + 1])
                .ok_or_else(|| "Invalid escape in pairing QR code".to_owned())?;
            let low = hex_digit(bytes[index + 2])
                .ok_or_else(|| "Invalid escape in pairing QR code".to_owned())?;
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "Pairing QR code is not valid UTF-8".to_owned())
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Rasterizes the pairing URI as a black-and-white QR code bitmap for Rune.
pub fn pair_qr_pixels(uri: &str) -> Result<Pixels, String> {
    let (width, height, rgba) = qr_rgba(uri)?;
    Ok(Pixels::from_rgba(width, height, rgba))
}

fn qr_rgba(data: &str) -> Result<(u32, u32, Vec<u8>), String> {
    let code = QrCode::new(data.as_bytes())
        .map_err(|error| format!("Could not encode pairing QR code: {error}"))?;
    let modules = code.width();
    let colors = code.to_colors();
    let side_modules = modules + QR_QUIET_ZONE_MODULES * 2;
    let side = side_modules
        .checked_mul(QR_MODULE_PIXELS)
        .and_then(|side| u32::try_from(side).ok())
        .ok_or_else(|| "Pairing QR code is too large".to_owned())?;
    let mut rgba = vec![255u8; side as usize * side as usize * 4];
    for module_y in 0..modules {
        for module_x in 0..modules {
            if colors[module_y * modules + module_x] != QrColor::Dark {
                continue;
            }
            let start_x = (module_x + QR_QUIET_ZONE_MODULES) * QR_MODULE_PIXELS;
            let start_y = (module_y + QR_QUIET_ZONE_MODULES) * QR_MODULE_PIXELS;
            for y in start_y..start_y + QR_MODULE_PIXELS {
                for x in start_x..start_x + QR_MODULE_PIXELS {
                    let offset = (y * side as usize + x) * 4;
                    rgba[offset] = 0;
                    rgba[offset + 1] = 0;
                    rgba[offset + 2] = 0;
                }
            }
        }
    }
    Ok((side, side, rgba))
}

/// Decodes a pairing QR code from an 8-bit luminance frame (for example NV21 luma).
/// Unrelated QR codes are ignored so the camera can keep scanning.
pub fn decode_pair_qr_luma(width: usize, height: usize, luma: &[u8]) -> Option<String> {
    decode_qr_luma_matching(width, height, luma, |text| {
        text.trim().starts_with(PAIR_URI_PREFIX)
    })
}

fn decode_qr_luma_matching(
    width: usize,
    height: usize,
    luma: &[u8],
    accept: impl Fn(&str) -> bool,
) -> Option<String> {
    if width == 0
        || height == 0
        || width > MAX_SCAN_SIDE
        || height > MAX_SCAN_SIDE
        || width.checked_mul(height)? > MAX_SCAN_PIXELS
        || luma.len() < width.checked_mul(height)?
    {
        return None;
    }
    let mut image =
        rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| luma[y * width + x]);
    for grid in image.detect_grids() {
        if let Ok((_, content)) = grid.decode()
            && accept(&content)
        {
            return Some(content);
        }
    }
    None
}

fn is_wildcard_bind(host: &str) -> bool {
    matches!(host, "0.0.0.0" | "::" | "[::]" | "*" | "::0")
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host == "::1"
        || host == "[::1]"
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn is_tailnet_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (octets[1] & 0b1100_0000) == 64
}

fn usable_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && !ip.is_documentation()
}

fn lan_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // Connecting a UDP socket only consults the routing table; it sends no packets.
    socket.connect((Ipv4Addr::new(8, 8, 8, 8), 80)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if usable_ipv4(ip) => Some(ip),
        _ => None,
    }
}

#[cfg(not(target_os = "android"))]
fn interface_ipv4_addresses() -> Vec<Ipv4Addr> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut addresses = Vec::new();
    for interface in interfaces {
        if !interface.is_oper_up() || interface.is_loopback() || interface.is_link_local() {
            continue;
        }
        if let if_addrs::IfAddr::V4(v4) = interface.addr
            && usable_ipv4(v4.ip)
        {
            addresses.push(v4.ip);
        }
    }
    addresses
}

#[cfg(target_os = "android")]
fn interface_ipv4_addresses() -> Vec<Ipv4Addr> {
    Vec::new()
}

fn candidate_pair_hosts(
    bound_hostname: Option<&str>,
    default_route: Option<Ipv4Addr>,
    interface_ips: impl IntoIterator<Item = Ipv4Addr>,
) -> Vec<String> {
    if let Some(host) = bound_hostname.map(str::trim).filter(|host| {
        !host.is_empty() && !is_wildcard_bind(host) && !is_loopback_host(host)
    }) {
        return vec![host.to_owned()];
    }
    let mut addresses: Vec<Ipv4Addr> = interface_ips
        .into_iter()
        .filter(|ip| usable_ipv4(*ip))
        .collect();
    if let Some(default_route) = default_route.filter(|ip| usable_ipv4(*ip)) {
        addresses.push(default_route);
    }
    addresses.sort();
    addresses.dedup();
    addresses.sort_by_key(|ip| {
        if Some(*ip) == default_route {
            0u8
        } else if ip.is_private() {
            1
        } else if is_tailnet_v4(*ip) {
            2
        } else {
            3
        }
    });
    addresses.truncate(MAX_PAIR_ORIGINS);
    addresses.into_iter().map(|ip| ip.to_string()).collect()
}

/// Hosts to advertise as candidate origins in the desktop pairing QR code.
///
/// A specific non-loopback OpenCode bind hostname wins. Wildcard, loopback, or unset binds fall
/// back to all usable IPv4 interface addresses (including Tailscale `100.64.0.0/10`), with the
/// default-route address first so phones on the LAN or a tailnet can race the candidates.
pub fn advertised_pair_hosts(bound_hostname: Option<&str>) -> Vec<String> {
    let hosts = candidate_pair_hosts(bound_hostname, lan_ipv4(), interface_ipv4_addresses());
    if hosts.is_empty() {
        vec![crate::HOST.to_owned()]
    } else {
        hosts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_uri_round_trips_origins_and_password() {
        let credentials = ServerCredentials::new(
            [
                ServerOrigin::new("192.168.1.20", 4096).expect("origin"),
                ServerOrigin::new("100.64.1.2", 4096).expect("origin"),
            ],
            "p@ss word/&=?%+\"üñîçødé",
        )
        .expect("valid credentials");
        let uri = credentials.pairing_uri();
        assert_eq!(
            uri,
            "echochamber://pair?origin=http%3A%2F%2F192.168.1.20%3A4096&origin=http%3A%2F%2F100.64.1.2%3A4096&password=p%40ss%20word%2F%26%3D%3F%25%2B%22%C3%BC%C3%B1%C3%AE%C3%A7%C3%B8d%C3%A9"
        );
        assert_eq!(
            ServerCredentials::parse_pairing_uri(&uri).expect("parse pairing uri"),
            credentials
        );
    }

    #[test]
    fn pairing_uri_dedupes_origins_and_supports_legacy_single_host_payloads() {
        let credentials = ServerCredentials::new(
            [
                ServerOrigin::new("localhost", 8080).expect("origin"),
                ServerOrigin::new("localhost", 8080).expect("origin"),
            ],
            "",
        )
        .expect("valid credentials");
        assert_eq!(credentials.origins.len(), 1);
        let uri = credentials.pairing_uri();
        assert_eq!(
            ServerCredentials::parse_pairing_uri(&uri).expect("parse empty password"),
            credentials
        );

        let legacy = ServerCredentials::parse_pairing_uri(
            "echochamber://pair?host=192.168.1.20&port=4096&password=secret",
        )
        .expect("legacy payload parses");
        assert_eq!(
            legacy,
            ServerCredentials::single("192.168.1.20", 4096, "secret").expect("single")
        );
    }

    #[test]
    fn pairing_uri_rejects_bad_payloads() {
        assert!(ServerCredentials::parse_pairing_uri("https://example.com").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?host=1.2.3.4&port=4096").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?host=1.2.3.4&port=0&password=x").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?host=1.2.3.4&port=abc&password=x").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?host=1.2.3.4&port=4096&password=%ZZ").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?host=1.2.3.4&port=4096&password=x&host=5.6.7.8").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?host=http://1.2.3.4&port=4096&password=x").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?origin=http%3A%2F%2F1.2.3.4%3A4096").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?origin=http%3A%2F%2F1.2.3.4&password=x").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?origin=https%3A%2F%2F1.2.3.4%3A4096&password=x").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?origin=http%3A%2F%2F1.2.3.4%3A4096%2Fapi&password=x").is_err());
        assert!(ServerCredentials::parse_pairing_uri("echochamber://pair?origin=http%3A%2F%2F1.2.3.4%3A4096&host=5.6.7.8&password=x").is_err());
    }

    #[test]
    fn generated_pair_qr_decodes_from_luma_and_unrelated_qr_is_ignored() {
        let credentials = ServerCredentials::new(
            [
                ServerOrigin::new("192.168.50.7", 4096).expect("origin"),
                ServerOrigin::new("100.100.1.2", 4096).expect("origin"),
            ],
            "secret/pass word",
        )
        .unwrap();
        let uri = credentials.pairing_uri();
        let (width, height, rgba) = qr_rgba(&uri).unwrap();
        let luma: Vec<u8> = rgba.chunks_exact(4).map(|pixel| pixel[0]).collect();
        let decoded = decode_pair_qr_luma(width as usize, height as usize, &luma)
            .expect("pairing QR decodes");
        assert_eq!(
            ServerCredentials::parse_pairing_uri(&decoded).unwrap(),
            credentials
        );

        let (other_w, other_h, other_rgba) = qr_rgba("https://example.com/not-a-pairing-code").unwrap();
        let other_luma: Vec<u8> = other_rgba.chunks_exact(4).map(|pixel| pixel[0]).collect();
        assert!(decode_pair_qr_luma(other_w as usize, other_h as usize, &other_luma).is_none());
        assert!(decode_qr_luma_matching(other_w as usize, other_h as usize, &other_luma, |_| true).is_some());
    }

    #[test]
    fn generated_pair_qr_decodes_at_all_quarter_turns() {
        let credentials = ServerCredentials::single("10.0.0.5", 4096, "rotate-me").unwrap();
        let (width, height, rgba) = qr_rgba(&credentials.pairing_uri()).unwrap();
        let width = width as usize;
        let height = height as usize;
        let luma: Vec<u8> = rgba.chunks_exact(4).map(|pixel| pixel[0]).collect();
        for quarter_turns in 0..4 {
            let rotated = rotate_luma(&luma, width, height, quarter_turns);
            let (rw, rh) = if quarter_turns % 2 == 0 { (width, height) } else { (height, width) };
            let decoded = decode_pair_qr_luma(rw, rh, &rotated)
                .unwrap_or_else(|| panic!("QR must decode after {quarter_turns} quarter turns"));
            assert_eq!(
                ServerCredentials::parse_pairing_uri(&decoded).unwrap(),
                credentials
            );
        }
    }

    fn rotate_luma(luma: &[u8], width: usize, height: usize, quarter_turns: usize) -> Vec<u8> {
        let mut current = luma.to_vec();
        let (mut w, mut h) = (width, height);
        for _ in 0..quarter_turns {
            let mut next = vec![0u8; current.len()];
            // Rotate 90 degrees clockwise: (x, y) -> (h - 1 - y, x).
            for y in 0..h {
                for x in 0..w {
                    next[x * h + (h - 1 - y)] = current[y * w + x];
                }
            }
            current = next;
            std::mem::swap(&mut w, &mut h);
        }
        current
    }

    #[test]
    fn candidate_hosts_include_lan_and_tailnet_and_prefer_default_route() {
        let hosts = candidate_pair_hosts(
            None,
            Some(Ipv4Addr::new(192, 168, 1, 20)),
            [
                Ipv4Addr::new(127, 0, 0, 1),
                Ipv4Addr::new(169, 254, 1, 2),
                Ipv4Addr::new(100, 75, 45, 72),
                Ipv4Addr::new(192, 168, 1, 20),
                Ipv4Addr::new(10, 0, 0, 8),
            ],
        );
        assert_eq!(hosts, ["192.168.1.20", "10.0.0.8", "100.75.45.72"]);
    }

    #[test]
    fn advertised_hosts_prefer_specific_bind_and_never_advertise_wildcard() {
        assert_eq!(advertised_pair_hosts(Some("192.168.1.44")), ["192.168.1.44"]);
        assert_eq!(advertised_pair_hosts(Some("my-desktop.lan")), ["my-desktop.lan"]);
        for bind in [None, Some(""), Some("0.0.0.0"), Some("::"), Some("127.0.0.1"), Some("localhost")] {
            let hosts = advertised_pair_hosts(bind);
            assert!(!hosts.is_empty());
            for host in hosts {
                assert!(!is_wildcard_bind(&host), "advertised wildcard for {bind:?}: {host}");
                if host != crate::HOST {
                    assert!(!is_loopback_host(&host), "advertised loopback for {bind:?}: {host}");
                }
            }
        }
    }
}
