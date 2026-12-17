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
}

/// Ask the Tailscale CLI for this machine's address; `None` without it.
pub fn status() -> Option<Tailnet> {
    parse_status(&run(&["status", "--json"], STATUS_TIME)?)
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
    Some(Tailnet { ip, name })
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
    }
}
