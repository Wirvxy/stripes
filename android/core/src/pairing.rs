//! The text behind the QR code: PCR1:NAME:PORT:<64 hex>:ip[:ip...]
use std::net::Ipv4Addr;

#[derive(Clone, PartialEq, Eq)]
pub struct Pairing {
    pub name: String,
    pub port: u16,
    /// Whoever has it can control the PC, so it must never be logged.
    pub key: [u8; 32],
    pub addresses: Vec<Ipv4Addr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    NotACode = 1,
    NewerVersion = 2,
    Damaged = 3,
}

/// The PC sends its host name: letters, digits and hyphens.
pub fn is_name(s: &str) -> bool {
    (1..=63).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

/// Strict; only surrounding white space is forgiven.
pub fn parse(text: &str) -> Result<Pairing, Problem> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    let version = parts[0].strip_prefix("PCR").filter(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()));
    match version {
        None => return Err(Problem::NotACode),
        Some("1") => {}
        Some(_) => return Err(Problem::NewerVersion),
    }
    let all = || {
        if !(5..=20).contains(&parts.len()) || !is_name(parts[1]) {
            return None;
        }
        let port: u16 = parts[2].parse().ok().filter(|p| *p > 0 && *p == parts[2].parse().unwrap_or(0))?;
        if port.to_string() != parts[2] || parts[3].len() != 64 || !parts[3].bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let mut key = [0; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = u8::from_str_radix(&parts[3][2 * i..2 * i + 2], 16).ok()?;
        }
        let addresses = parts[4..].iter().map(|a| a.parse().ok()).collect::<Option<Vec<_>>>()?;
        Some(Pairing { name: parts[1].into(), port, key, addresses })
    };
    all().ok_or(Problem::Damaged)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "0008101820283038404850586068707880889098A0A8B0B8C0C8D0D8E0E8F0F8";

    fn problem(s: &str) -> Problem {
        parse(s).err().expect("must be refused")
    }

    #[test]
    fn reads_what_the_pc_shows() {
        let p = parse(&format!("  PCR1:MY-PC:47800:{KEY}:192.168.1.5:100.64.0.9\n")).ok().unwrap();
        assert_eq!((p.name.as_str(), p.port, p.key[1], p.key[31]), ("MY-PC", 47800, 8, 0xF8));
        assert_eq!(p.addresses, [Ipv4Addr::new(192, 168, 1, 5), Ipv4Addr::new(100, 64, 0, 9)]);
    }

    #[test]
    fn refuses_everything_else() {
        for s in ["", "hello", "https://example.com", "PCR:x", "PCRx:1", "pcr1:A:1:2:3"] {
            assert_eq!(problem(s), Problem::NotACode, "{s}");
        }
        assert_eq!(problem("PCR2:whatever"), Problem::NewerVersion);
        let short = &KEY[..62];
        for s in [
            "PCR1".to_string(),
            format!("PCR1:MY-PC:47800:{KEY}"),
            format!("PCR1:MY-PC:0:{KEY}:1.2.3.4"),
            format!("PCR1:MY-PC:+80:{KEY}:1.2.3.4"),
            format!("PCR1:MY-PC:080:{KEY}:1.2.3.4"),
            format!("PCR1:MY-PC:70000:{KEY}:1.2.3.4"),
            format!("PCR1:MY PC:47800:{KEY}:1.2.3.4"),
            format!("PCR1::47800:{KEY}:1.2.3.4"),
            format!("PCR1:MY-PC:47800:{short}:1.2.3.4"),
            format!("PCR1:MY-PC:47800:{short}zz:1.2.3.4"),
            format!("PCR1:MY-PC:47800:{KEY}:1.2.3"),
            format!("PCR1:MY-PC:47800:{KEY}:1.2.3.400"),
            format!("PCR1:MY-PC:47800:{KEY}:"),
            format!("PCR1:MY-PC:47800:{KEY}{}", ":1.2.3.4".repeat(17)),
        ] {
            assert_eq!(problem(&s), Problem::Damaged, "{s}");
        }
    }
}
