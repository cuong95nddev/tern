//! A browser's connection: plain HTTP, or HTTPS with the tailnet's
//! certificate for this machine. Both come to the same port: a TLS
//! handshake starts with its own byte.
//!
//! A TLS connection is read on one thread (the request, then a page's
//! WebSocket) and written from others (the page's sender): its halves share
//! the TLS state under a lock that a read never holds while it waits for
//! the network.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::{ServerConfig, ServerConnection};

/// The first byte of a TLS record that starts a handshake.
const HANDSHAKE: u8 = 0x16;

pub enum Conn {
    Plain(TcpStream),
    Tls(TlsConn),
}

impl Conn {
    /// Take `stream` as it comes: TLS when it starts a handshake and there
    /// is a certificate (`tls`).
    pub fn accept(stream: TcpStream, tls: Option<&Arc<ServerConfig>>) -> io::Result<Self> {
        let Some(tls) = tls else { return Ok(Conn::Plain(stream)) };
        let mut first = [0u8; 1];
        // A client that connects and says nothing waits out the request's
        // deadline, as one that stops halfway does.
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let n = stream.peek(&mut first)?;
        if n == 0 || first[0] != HANDSHAKE {
            return Ok(Conn::Plain(stream));
        }
        let conn = ServerConnection::new(tls.clone()).map_err(io::Error::other)?;
        Ok(Conn::Tls(TlsConn { sock: stream, state: Arc::new(Mutex::new(conn)) }))
    }

    pub fn is_tls(&self) -> bool {
        matches!(self, Conn::Tls(_))
    }

    fn sock(&self) -> &TcpStream {
        match self {
            Conn::Plain(s) => s,
            Conn::Tls(t) => &t.sock,
        }
    }

    pub fn peer_ip(&self) -> io::Result<IpAddr> {
        Ok(self.sock().peer_addr()?.ip())
    }

    pub fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        self.sock().set_read_timeout(d)
    }

    pub fn set_write_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        self.sock().set_write_timeout(d)
    }

    pub fn set_nodelay(&self) {
        let _ = self.sock().set_nodelay(true);
    }

    /// Another handle on the same connection.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(match self {
            Conn::Plain(s) => Conn::Plain(s.try_clone()?),
            Conn::Tls(t) => Conn::Tls(TlsConn { sock: t.sock.try_clone()?, state: t.state.clone() }),
        })
    }

    /// End it: a TLS one says so first.
    pub fn shutdown(&mut self) {
        if let Conn::Tls(t) = self {
            let mut st = t.state.lock().unwrap();
            st.send_close_notify();
            let _ = st.write_tls(&mut &t.sock);
        }
        let _ = self.sock().shutdown(Shutdown::Both);
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            Conn::Tls(t) => t.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            Conn::Tls(t) => t.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            Conn::Tls(t) => t.flush(),
        }
    }
}

pub struct TlsConn {
    sock: TcpStream,
    state: Arc<Mutex<ServerConnection>>,
}

impl TlsConn {
    /// Send what the TLS state has for the peer (handshake, records).
    fn flush_tls(&self, st: &mut ServerConnection) -> io::Result<()> {
        while st.wants_write() {
            st.write_tls(&mut &self.sock)?;
        }
        Ok(())
    }
}

impl Read for TlsConn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut raw = [0u8; 16 * 1024];
        loop {
            {
                let mut st = self.state.lock().unwrap();
                match st.reader().read(buf) {
                    Ok(n) => return Ok(n),
                    // Nothing decrypted yet: read more from the network.
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {},
                    // The peer closed without close_notify: an end, as for
                    // a plain connection.
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(0),
                    Err(e) => return Err(e),
                }
                self.flush_tls(&mut st)?;
            }
            // Not under the lock: the page's sender writes meanwhile.
            let n = (&self.sock).read(&mut raw)?;
            let mut st = self.state.lock().unwrap();
            if n == 0 {
                return Ok(0);
            }
            let mut fed = &raw[..n];
            while !fed.is_empty() {
                st.read_tls(&mut fed)?;
                if let Err(e) = st.process_new_packets() {
                    // Tell the peer why, then give up.
                    let _ = self.flush_tls(&mut st);
                    return Err(io::Error::new(io::ErrorKind::InvalidData, e));
                }
            }
            self.flush_tls(&mut st)?;
        }
    }
}

impl Write for TlsConn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut st = self.state.lock().unwrap();
        let n = st.writer().write(buf)?;
        self.flush_tls(&mut st)?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut st = self.state.lock().unwrap();
        st.writer().flush()?;
        self.flush_tls(&mut st)
    }
}

/// A server config for the certificate and key in `pem` (as `tailscale
/// cert` prints them).
pub fn server_config(pem: &[u8]) -> io::Result<Arc<ServerConfig>> {
    use rustls_pki_types::pem::PemObject;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer};
    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(pem).collect::<Result<_, _>>().map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if certs.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "no certificate"));
    }
    let key = PrivateKeyDer::from_pem_slice(pem).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    /// A self-signed certificate for `localhost` and its key, as PEM, made
    /// by `openssl`; `None` where there is none.
    fn self_signed() -> Option<Vec<u8>> {
        let dir = tempfile::tempdir().ok()?;
        let (key, cert) = (dir.path().join("k.pem"), dir.path().join("c.pem"));
        let ok = std::process::Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "1"])
            .args([
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-keyout",
            ])
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .stderr(std::process::Stdio::null())
            .status()
            .ok()?
            .success();
        if !ok {
            return None;
        }
        let mut pem = std::fs::read(cert).ok()?;
        pem.extend(std::fs::read(key).ok()?);
        Some(pem)
    }

    #[test]
    fn tls_and_plain_share_a_port() {
        let Some(pem) = self_signed() else { return eprintln!("no openssl: skipped") };
        let config = server_config(&pem).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let (s, _) = l.accept().unwrap();
                let conn = Conn::accept(s, Some(&config)).unwrap();
                seen.push(conn.is_tls());
                // Read on one handle, written on another, as a page is.
                let mut r = BufReader::new(conn.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let mut w = conn;
                w.write_all(format!("HTTP/1.1 200 OK\r\n\r\nyou said {}", line.trim()).as_bytes()).unwrap();
                w.flush().unwrap();
                w.shutdown();
            }
            seen
        });
        // TLS, trusting that certificate.
        let mut roots = rustls::RootCertStore::empty();
        use rustls_pki_types::pem::PemObject;
        for c in rustls_pki_types::CertificateDer::pem_slice_iter(&pem) {
            roots.add(c.unwrap()).unwrap();
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = rustls_pki_types::ServerName::try_from("localhost").unwrap();
        let conn = rustls::ClientConnection::new(Arc::new(client), name).unwrap();
        let mut tls = rustls::StreamOwned::new(conn, TcpStream::connect(("127.0.0.1", port)).unwrap());
        tls.write_all(b"GET /secure HTTP/1.1\r\n\r\n").unwrap();
        let mut got = String::new();
        let _ = tls.read_to_string(&mut got);
        assert!(got.ends_with("you said GET /secure HTTP/1.1"), "{got:?}");
        // Plain HTTP on the same port.
        let mut plain = TcpStream::connect(("127.0.0.1", port)).unwrap();
        plain.write_all(b"GET /plain HTTP/1.1\r\n\r\n").unwrap();
        let mut got = String::new();
        plain.read_to_string(&mut got).unwrap();
        assert!(got.ends_with("you said GET /plain HTTP/1.1"), "{got:?}");
        assert_eq!(server.join().unwrap(), [true, false]);
    }
}
