//! The Tailscale CLI: this machine's address on the tailnet, and a TLS
//! certificate for its MagicDNS name.

use std::io;
use std::net::IpAddr;
use std::time::Duration;

/// How long the CLI has to say this machine's address.
const STATUS_TIME: Duration = Duration::from_secs(5);
/// How long it has to get a certificate (the first one comes from Let's
/// Encrypt, over the network).
const CERT_TIME: Duration = Duration::from_secs(60);

/// This machine on the tailnet.
pub struct Tailnet {
    pub ip: IpAddr,
    /// Its MagicDNS name.
    pub name: Option<String>,
    /// The tailnet gives HTTPS certificates (on in its admin console);
    /// `None` when the CLI didn't say.
    pub https: Option<bool>,
}

/// This machine's address on the tailnet: as the Tailscale CLI says, else
/// from its network interface (then with no name). `None` when Tailscale
/// isn't up.
pub fn status() -> Option<Tailnet> {
    run(&["status", "--json"], STATUS_TIME).and_then(|j| parse_status(&j)).or_else(from_interfaces)
}

/// Tailscale's address read off the network interfaces, for when its CLI
/// can't be asked: an interface Tailscale gave its own IPv6 range
/// (`fd7a:115c:a1e0::/48`), and its IPv4 address in 100.64.0.0/10.
#[cfg(unix)]
fn from_interfaces() -> Option<Tailnet> {
    let mut by_interface: Vec<(String, IpAddr)> = Vec::new();
    // SAFETY: getifaddrs fills a list that freeifaddrs frees; each entry's
    // name and address are read while the list lives.
    unsafe {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return None;
        }
        let mut at = list;
        while !at.is_null() {
            let ifa = &*at;
            at = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
            let ip = match i32::from((*ifa.ifa_addr).sa_family) {
                libc::AF_INET => {
                    let a = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    IpAddr::from(u32::from_be(a.sin_addr.s_addr).to_be_bytes())
                },
                libc::AF_INET6 => {
                    let a = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    IpAddr::from(a.sin6_addr.s6_addr)
                },
                _ => continue,
            };
            by_interface.push((name, ip));
        }
        libc::freeifaddrs(list);
    }
    pick_interface(&by_interface).map(|ip| Tailnet { ip, name: None, https: None })
}

#[cfg(not(unix))]
fn from_interfaces() -> Option<Tailnet> {
    None
}

/// Of (interface, address) pairs, Tailscale's IPv4 address: on the
/// interface that has an address in Tailscale's IPv6 range, or one named
/// for it (Linux's `tailscale0`).
#[cfg(any(unix, test))]
fn pick_interface(addrs: &[(String, IpAddr)]) -> Option<IpAddr> {
    let tailscale_v6 = |ip: &IpAddr| matches!(ip, IpAddr::V6(v6) if v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0]);
    let cgnat = |ip: &IpAddr| matches!(ip, IpAddr::V4(v4) if v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64);
    let ours = |name: &str| name.starts_with("tailscale") || addrs.iter().any(|(n, ip)| n == name && tailscale_v6(ip));
    addrs.iter().find(|(n, ip)| cgnat(ip) && ours(n)).map(|(_, ip)| *ip)
}

/// A certificate for this machine's MagicDNS name `domain` (and its key),
/// as PEM; `None` when the tailnet doesn't give them (HTTPS certificates
/// are off in its admin console) or Tailscale isn't there.
pub fn cert(domain: &str) -> Option<Vec<u8>> {
    // Both to stdout: nothing is left on disk for others to read.
    let pem = run(&["cert", "--cert-file", "-", "--key-file", "-", domain], CERT_TIME)?;
    let text = String::from_utf8_lossy(&pem);
    (text.contains("CERTIFICATE-----") && text.contains("PRIVATE KEY-----")).then_some(pem)
}

/// What the Tailscale CLI prints for `args` when it succeeds within `limit`.
fn run(args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    let candidates: &[&str] = if cfg!(windows) {
        &["tailscale", r"C:\Program Files\Tailscale\tailscale.exe"]
    } else if cfg!(target_os = "macos") {
        &["tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"]
    } else {
        &["tailscale"]
    };
    candidates.iter().find_map(|cmd| {
        let mut c = std::process::Command::new(cmd);
        c.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
        // The Mac app's executable is the CLI only when it finds a terminal
        // type: without one (Tern started from the Dock passes none on) it
        // opens a second copy of the app, which never answers.
        if std::env::var_os("TERM").is_none_or(|t| t.is_empty()) {
            c.env("TERM", "dumb");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
        output_within(c, limit)
    })
}

/// What `c` prints when it succeeds within `limit`; it is killed after.
/// The Tailscale CLI can hang (seen for days on macOS), and the server must
/// not hang with it.
fn output_within(mut c: std::process::Command, limit: Duration) -> Option<Vec<u8>> {
    let mut child = c.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    // Read apart from waiting: a big status fills the pipe before it ends.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let read = io::Read::read_to_end(&mut stdout, &mut buf);
        let _ = tx.send(read.map(|_| buf));
    });
    let deadline = std::time::Instant::now() + limit;
    let out = rx.recv_timeout(limit).ok().and_then(Result::ok);
    // Done printing; it may still not end.
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            },
        }
    };
    out.filter(|_| status.is_some_and(|s| s.success()))
}

fn parse_status(json: &[u8]) -> Option<Tailnet> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    // Stopped, logged out or starting: the addresses are listed but not on any
    // interface yet, so they can't be served on.
    if v.get("BackendState")?.as_str()? != "Running" {
        return None;
    }
    let me = v.get("Self")?;
    let ips: Vec<IpAddr> = me.get("TailscaleIPs")?.as_array()?.iter().filter_map(|i| i.as_str()?.parse().ok()).collect();
    let ip = ips.iter().find(|i| i.is_ipv4()).or(ips.first()).copied()?;
    let name = me.get("DNSName").and_then(|n| n.as_str()).map(|n| n.trim_end_matches('.').to_owned()).filter(|n| !n.is_empty());
    // As T3 Code reads it: the `https` capability is there once the
    // tailnet gives certificates.
    let https = me.get("CapMap").and_then(|c| c.as_object()).map(|c| c.contains_key("https"));
    Some(Tailnet { ip, name, https })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_hung_command_is_given_up() {
        let cmd = |script: &str| {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", script]).stdout(std::process::Stdio::piped());
            c
        };
        assert_eq!(output_within(cmd("echo hi"), Duration::from_secs(5)), Some(b"hi\n".to_vec()));
        assert_eq!(output_within(cmd("exit 1"), Duration::from_secs(5)), None);
        let start = std::time::Instant::now();
        assert_eq!(output_within(cmd("sleep 30"), Duration::from_millis(200)), None);
        // Printed, closed its output, then hung.
        assert_eq!(output_within(cmd("echo hi; exec >&-; sleep 30"), Duration::from_millis(200)), None);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn reads_the_status() {
        let json =
            br#"{"BackendState":"Running","Self":{"DNSName":"box.tail1234.ts.net.","TailscaleIPs":["fd7a:115c::1","100.101.102.103"]}}"#;
        let t = parse_status(json).unwrap();
        assert_eq!(t.ip, "100.101.102.103".parse::<IpAddr>().unwrap());
        assert_eq!(t.name.as_deref(), Some("box.tail1234.ts.net"));
        assert!(parse_status(b"{}").is_none());
        // Tailscale turned off still names its addresses, but they are not on
        // any interface: binding one fails with "Can't assign requested address".
        let stopped = br#"{"BackendState":"Stopped","Self":{"TailscaleIPs":["100.101.102.103"]}}"#;
        assert!(parse_status(stopped).is_none());
        assert_eq!(t.https, None);
        let on = br#"{"BackendState":"Running","Self":{"TailscaleIPs":["100.1.2.3"],"CapMap":{"https":null,"funnel":null}}}"#;
        assert_eq!(parse_status(on).unwrap().https, Some(true));
        let off = br#"{"BackendState":"Running","Self":{"TailscaleIPs":["100.1.2.3"],"CapMap":{"funnel":null}}}"#;
        assert_eq!(parse_status(off).unwrap().https, Some(false));
    }

    #[test]
    fn finds_tailscale_by_its_interface() {
        let a = |n: &str, ip: &str| (n.to_owned(), ip.parse::<IpAddr>().unwrap());
        // macOS: a utun with Tailscale's IPv6 range beside its IPv4.
        let mac = [
            a("en0", "192.168.1.5"),
            a("utun3", "100.64.0.9"),
            a("utun4", "fe80::1"),
            a("utun4", "100.117.245.75"),
            a("utun4", "fd7a:115c:a1e0::9b3b:f54c"),
        ];
        assert_eq!(pick_interface(&mac), Some("100.117.245.75".parse().unwrap()));
        assert_eq!(pick_interface(&[a("tailscale0", "100.101.1.2")]), Some("100.101.1.2".parse().unwrap()));
        // Another VPN's CGNAT address alone isn't Tailscale's.
        assert_eq!(pick_interface(&[a("utun2", "100.70.0.1")]), None);
        assert_eq!(pick_interface(&[a("utun4", "fd7a:115c:a1e0::1"), a("utun4", "10.0.0.1")]), None);
    }
}
