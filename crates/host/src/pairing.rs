//! The pairing key and the code the phone scans to learn it.
use proto::crypto::{random, Psk};
use qrcode::{Color, EcLevel, QrCode};
use std::io::{self, ErrorKind};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use windows::core::PWSTR;
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::System::Console::{
    GetConsoleMode, GetStdHandle, SetConsoleMode, CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};

const MAX_ADDRESSES: usize = 16;

pub fn default_path() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
    home.join(".pc-remote").join("pairing.key")
}

fn hex(key: &Psk) -> String {
    key.iter().map(|b| format!("{b:02X}")).collect()
}

fn parse(text: &str) -> Option<Psk> {
    let t = text.trim();
    if t.len() != 64 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&t[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(key)
}

/// Loads the key, or makes one if there is none yet or `renew` is set (which locks out every
/// phone paired so far). The flag is true when the key is new.
pub fn load_or_create(path: &Path, renew: bool) -> io::Result<(Psk, bool)> {
    if !renew {
        match std::fs::read(path) {
            Ok(b) => {
                return std::str::from_utf8(&b).ok().and_then(parse).map(|k| (k, false)).ok_or_else(|| {
                    let p = path.display();
                    io::Error::new(
                        ErrorKind::InvalidData,
                        format!("The pairing key in {p} is damaged. Start with --new-key to replace it, then pair your phone again."),
                    )
                })
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let key = random::<32>();
    // Written next to the target and renamed, so a crash cannot leave half a key behind.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, hex(&key))?;
    std::fs::rename(&tmp, path)?;
    Ok((key, true))
}

fn clean_name(name: &str) -> String {
    let n: String =
        name.to_uppercase().chars().filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '-').take(63).collect();
    if n.is_empty() {
        "PC".into()
    } else {
        n
    }
}

fn computer_name() -> String {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let ok = unsafe { GetComputerNameExW(ComputerNameDnsHostname, Some(PWSTR(buf.as_mut_ptr())), &mut len) }.is_ok();
    clean_name(&String::from_utf16_lossy(&buf[..if ok { len as usize } else { 0 }]))
}

struct Adapter {
    description: String,
    up: bool,
    gateway: bool,
    metric: u32,
    addresses: Vec<Ipv4Addr>,
}

/// The addresses worth trying from the phone, best guess first.
fn choose(mut adapters: Vec<Adapter>) -> Vec<Ipv4Addr> {
    // Virtual machine networks exist only inside this PC.
    const INTERNAL: [&str; 3] = ["vmware", "virtualbox", "hyper-v"];
    adapters.retain(|a| {
        let d = a.description.to_lowercase();
        a.up && !INTERNAL.iter().any(|i| d.contains(i))
    });
    adapters.sort_by_key(|a| (!a.gateway, a.metric));
    let mut out = Vec::new();
    for ip in adapters.into_iter().flat_map(|a| a.addresses) {
        let usable = !(ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast());
        if usable && !out.contains(&ip) {
            out.push(ip);
        }
    }
    out.truncate(MAX_ADDRESSES);
    out
}

fn adapters() -> Vec<Adapter> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 32 * 1024u32;
    let mut buf: Vec<u64> = Vec::new();
    for _ in 0..4 {
        buf = vec![0; size as usize / 8 + 1];
        let p = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        match unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(p), &mut size) } {
            e if e == ERROR_SUCCESS.0 => break,
            e if e == ERROR_BUFFER_OVERFLOW.0 => buf.clear(),
            _ => return Vec::new(),
        }
    }
    let mut out = Vec::new();
    let mut next = if buf.is_empty() { std::ptr::null() } else { buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>() };
    // SAFETY: Windows filled `buf` with a linked list that points into itself; it outlives the loop.
    while let Some(a) = unsafe { next.as_ref() } {
        let mut addresses = Vec::new();
        let mut unicast = a.FirstUnicastAddress;
        while let Some(u) = unsafe { unicast.as_ref() } {
            if let Some(sa) = unsafe { u.Address.lpSockaddr.as_ref() }.filter(|s| s.sa_family == AF_INET) {
                let v4 = unsafe { &*std::ptr::from_ref(sa).cast::<SOCKADDR_IN>() };
                addresses.push(Ipv4Addr::from(u32::from_be(unsafe { v4.sin_addr.S_un.S_addr })));
            }
            unicast = u.Next;
        }
        out.push(Adapter {
            description: unsafe { a.Description.to_string() }.unwrap_or_default(),
            up: a.OperStatus == IfOperStatusUp,
            gateway: !a.FirstGatewayAddress.is_null(),
            metric: a.Ipv4Metric,
            addresses,
        });
        next = a.Next;
    }
    out
}

fn build(name: &str, port: u16, key: &Psk, addresses: &[Ipv4Addr]) -> String {
    let mut s = format!("PCR1:{name}:{port}:{}", hex(key));
    for a in addresses {
        s.push_str(&format!(":{a}"));
    }
    s
}

/// The text the phone scans. Whoever has it can control this PC.
pub fn code(psk: &Psk, port: u16) -> String {
    let mut addresses = choose(adapters());
    if addresses.is_empty() {
        // Offline right now; the phone also tries NAME.local.
        addresses.push(Ipv4Addr::LOCALHOST);
    }
    build(&computer_name(), port, psk, &addresses)
}

/// The code as a picture for the window.
pub fn modules(code: &str) -> Option<crate::paint::Modules> {
    let qr = QrCode::with_error_correction_level(code, EcLevel::L).ok()?;
    Some(crate::paint::Modules(qr.width(), qr.to_colors().into_iter().map(|c| c == Color::Dark).collect()))
}

/// This PC's address on the local network, and on a VPN if one is connected.
pub fn reachable() -> (Option<Ipv4Addr>, Option<Ipv4Addr>) {
    split(adapters())
}

fn split(adapters: Vec<Adapter>) -> (Option<Ipv4Addr>, Option<Ipv4Addr>) {
    const VPN: [&str; 9] = ["tailscale", "wireguard", "zerotier", "openvpn", "tap-", "wintun", "netbird", "hamachi", "vpn"];
    let (vpn, local): (Vec<_>, Vec<_>) = adapters.into_iter().partition(|a| {
        let d = a.description.to_lowercase();
        // Tailscale hands out 100.64.0.0/10, which no home network uses.
        VPN.iter().any(|v| d.contains(v)) || a.addresses.iter().any(|ip| ip.octets()[0] == 100 && ip.octets()[1] & 0xC0 == 64)
    });
    (choose(local).first().copied(), choose(vpn).first().copied())
}

/// Two modules per character, light modules drawn in the text colour.
pub(crate) fn qr_lines(code: &str) -> Option<Vec<String>> {
    const QUIET: usize = 4;
    let qr = QrCode::with_error_correction_level(code, EcLevel::L).ok()?;
    let (w, colors) = (qr.width(), qr.to_colors());
    let light = |x: usize, y: usize| {
        let inside = (QUIET..QUIET + w).contains(&x) && (QUIET..QUIET + w).contains(&y);
        !inside || colors[(y - QUIET) * w + x - QUIET] == Color::Light
    };
    let full = w + 2 * QUIET;
    let line = |y: usize| {
        (0..full)
            .map(|x| match (light(x, y), light(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            })
            .collect()
    };
    Some((0..full).step_by(2).map(line).collect())
}

/// True if the console understands colour codes, so the QR code can force white on black.
fn enable_colour() -> bool {
    unsafe {
        let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE) else { return false };
        let mut mode = CONSOLE_MODE(0);
        GetConsoleMode(h, &mut mode).is_ok() && SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_ok()
    }
}

pub fn print(code: &str) {
    let (on, off) = if enable_colour() { ("\x1b[97;40m", "\x1b[0m") } else { ("", "") };
    println!("\nScan this with the Stripes app on your iPhone:\n");
    for line in qr_lines(code).unwrap_or_default() {
        println!("{on}{line}{off}");
    }
    println!("\nOr paste this code into the app:\n\n{code}\n");
    println!("Keep it private: anyone who has this code can fully control this PC.\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pcr-pairing-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn code_format() {
        let key: Psk = core::array::from_fn(|i| i as u8 * 8);
        let ips = [Ipv4Addr::new(192, 168, 1, 5), Ipv4Addr::new(100, 64, 0, 9)];
        assert_eq!(
            build("MY-PC", 47800, &key, &ips),
            "PCR1:MY-PC:47800:0008101820283038404850586068707880889098A0A8B0B8C0C8D0D8E0E8F0F8:192.168.1.5:100.64.0.9"
        );
    }

    #[test]
    fn names() {
        assert_eq!(clean_name("My-Pc_01"), "MY-PC01");
        assert_eq!(clean_name("a:b c"), "ABC");
        assert_eq!(clean_name("مكتب"), "PC");
        assert_eq!(clean_name(""), "PC");
    }

    #[test]
    fn address_choice() {
        let a = |description: &str, up, gateway, metric, ip: [u8; 4]| Adapter {
            description: description.into(),
            up,
            gateway,
            metric,
            addresses: vec![Ipv4Addr::from(ip)],
        };
        let got = choose(vec![
            a("Tailscale Tunnel", true, false, 5, [100, 101, 1, 2]),
            a("VMware Virtual Ethernet Adapter for VMnet8", true, false, 35, [192, 168, 80, 1]),
            a("Hyper-V Virtual Ethernet Adapter", true, false, 15, [172, 20, 0, 1]),
            a("VirtualBox Host-Only Ethernet Adapter", true, false, 25, [192, 168, 56, 1]),
            a("Software Loopback Interface 1", true, false, 75, [127, 0, 0, 1]),
            a("Ethernet, unplugged", false, true, 5, [10, 0, 0, 7]),
            a("Ethernet without DHCP", true, false, 25, [169, 254, 3, 4]),
            a("Wi-Fi", true, true, 50, [192, 168, 1, 5]),
            a("Ethernet", true, true, 25, [192, 168, 1, 6]),
        ]);
        let got: Vec<String> = got.iter().map(|i| i.to_string()).collect();
        assert_eq!(got, ["192.168.1.6", "192.168.1.5", "100.101.1.2"]);
        let many = (0..40).map(|i| a("Ethernet", true, true, 1, [10, 0, 0, i + 1])).collect();
        assert_eq!(choose(many).len(), MAX_ADDRESSES);
    }

    #[test]
    fn local_and_vpn() {
        let a = |description: &str, up, ip: [u8; 4]| Adapter {
            description: description.into(),
            up,
            gateway: true,
            metric: 25,
            addresses: vec![Ipv4Addr::from(ip)],
        };
        let wifi = || a("Intel(R) Wi-Fi 6 AX201", true, [192, 168, 1, 5]);
        let ip = |s: &str| Some(s.parse::<Ipv4Addr>().unwrap());
        assert_eq!(split(vec![]), (None, None));
        assert_eq!(split(vec![wifi()]), (ip("192.168.1.5"), None));
        assert_eq!(split(vec![a("Tailscale Tunnel", true, [100, 101, 1, 2]), wifi()]), (ip("192.168.1.5"), ip("100.101.1.2")));
        assert_eq!(split(vec![a("Unknown adapter", true, [100, 64, 0, 9])]), (None, ip("100.64.0.9")));
        assert_eq!(split(vec![a("WireGuard Tunnel", false, [10, 8, 0, 2]), wifi()]), (ip("192.168.1.5"), None));
    }

    #[test]
    fn this_pc() {
        let c = code(&[7; 32], 47800);
        let parts: Vec<&str> = c.split(':').collect();
        assert!(parts.len() >= 5 && parts.len() <= 4 + MAX_ADDRESSES);
        assert_eq!((parts[0], parts[2], parts[3]), ("PCR1", "47800", "07".repeat(32).as_str()));
        assert_eq!(parts[1], clean_name(parts[1]));
        for ip in &parts[4..] {
            ip.parse::<Ipv4Addr>().unwrap();
        }
    }

    #[test]
    fn key_file() {
        let dir = temp("file");
        let path = dir.join("sub").join("pairing.key");
        let (a, new) = load_or_create(&path, false).unwrap();
        assert!(new);
        assert_eq!(load_or_create(&path, false).unwrap(), (a, false));
        let (b, new) = load_or_create(&path, true).unwrap();
        assert!(new && a != b);
        assert_eq!(load_or_create(&path, false).unwrap(), (b, false));
        // An editor may add a line break or change the case.
        std::fs::write(&path, format!("{}\r\n", hex(&b).to_lowercase())).unwrap();
        assert_eq!(load_or_create(&path, false).unwrap(), (b, false));

        for bad in [&b""[..], b"1234", &[b'G'; 64], &[b'A'; 63], &[b'A'; 66], &[0xFF; 64], "é".repeat(32).as_bytes()] {
            std::fs::write(&path, bad).unwrap();
            let e = load_or_create(&path, false).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::InvalidData);
            assert!(e.to_string().contains("--new-key"));
            assert_eq!(std::fs::read(&path).unwrap(), bad, "a damaged file must be left alone");
        }
        assert!(load_or_create(&path, true).unwrap().1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
