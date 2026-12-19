//! Web Push: notifications on a paired phone or computer while its page is
//! closed. The page subscribes with this server's public key (VAPID); the
//! browser's push service (Apple's, Google's, Mozilla's) gives it an
//! endpoint. The server encrypts each message for the subscription
//! (RFC 8291, `aes128gcm`) and posts it there, signed (RFC 8292).
//!
//! Kept in `web-push.json` in the daemon's private folder: the key pair,
//! and each device's subscriptions. A device unpaired loses its own.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use ring::{aead, agreement, hkdf};
use serde::{Deserialize, Serialize};

const FILE: &str = "web-push.json";
/// How long a push service keeps a message for a device that is off.
const TTL_SECONDS: u32 = 24 * 60 * 60;
/// The most a message may carry (push services take 4 KB, encrypted).
const MAX_PAYLOAD: usize = 3000;
/// A device's subscriptions, at most (a browser per device, renewed now and then).
const MAX_PER_DEVICE: usize = 4;
const NET_TIME: Duration = Duration::from_secs(15);
/// Who sends, as push services ask (RFC 8292 `sub`): no one's address.
const SUBJECT: &str = "mailto:tern@example.com";

/// A browser's subscription, as its `PushSubscription.toJSON()` gives it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    pub endpoint: String,
    pub keys: Keys,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keys {
    /// The browser's public key (P-256, uncompressed), base64url.
    pub p256dh: String,
    /// Its authentication secret, base64url.
    pub auth: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sub {
    device: String,
    #[serde(flatten)]
    sub: Subscription,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    /// The VAPID key pair (PKCS#8), base64url.
    #[serde(default)]
    vapid: String,
    #[serde(default)]
    subs: Vec<Sub>,
}

/// A notification, as the page's service worker shows it.
#[derive(Clone, Debug, Serialize)]
pub struct Message {
    pub title: String,
    pub body: String,
    /// Replaces an earlier one with the same tag (one per agent).
    pub tag: String,
    /// Opened when it is tapped.
    pub url: String,
}

pub struct Push {
    path: PathBuf,
    key: EcdsaKeyPair,
    pkcs8: Vec<u8>,
    subs: Mutex<Vec<Sub>>,
}

impl Push {
    /// The key pair and subscriptions kept in `dir`; a new key pair when
    /// there is none.
    pub fn load(dir: &Path) -> io::Result<Arc<Self>> {
        let path = dir.join(FILE);
        let stored: Stored = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let rng = SystemRandom::new();
        let from_file = B64
            .decode(&stored.vapid)
            .ok()
            .and_then(|p| EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &p, &rng).ok().map(|k| (p, k)));
        let fresh = from_file.is_none();
        let (pkcs8, key) = match from_file {
            Some(k) => k,
            None => {
                let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
                    .map_err(|_| io::Error::other("can't make a key"))?;
                let pkcs8 = doc.as_ref().to_vec();
                let key =
                    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng).map_err(|_| io::Error::other("bad key"))?;
                (pkcs8, key)
            },
        };
        // Subscriptions made for another key don't take this one's messages.
        let subs = if fresh { Vec::new() } else { stored.subs };
        let push = Arc::new(Push { path, key, pkcs8, subs: Mutex::new(subs) });
        if fresh {
            push.save(&push.subs.lock().unwrap())?;
        }
        Ok(push)
    }

    /// The public key a page subscribes with (`applicationServerKey`).
    pub fn public_key(&self) -> String {
        B64.encode(self.key.public_key().as_ref())
    }

    /// Device `device`'s browser subscribes.
    pub fn subscribe(&self, device: &str, sub: Subscription) -> io::Result<()> {
        check_endpoint(&sub.endpoint)?;
        decode_keys(&sub.keys)?;
        let mut subs = self.subs.lock().unwrap();
        subs.retain(|s| s.sub.endpoint != sub.endpoint);
        subs.push(Sub { device: device.to_owned(), sub });
        // The oldest of the device's go first.
        let mine = subs.iter().filter(|s| s.device == device).count();
        let mut drop = mine.saturating_sub(MAX_PER_DEVICE);
        subs.retain(|s| {
            let gone = drop > 0 && s.device == device;
            drop -= usize::from(gone);
            !gone
        });
        self.save(&subs)
    }

    /// A browser of `device` unsubscribes.
    pub fn unsubscribe(&self, device: &str, endpoint: &str) -> io::Result<()> {
        let mut subs = self.subs.lock().unwrap();
        subs.retain(|s| !(s.device == device && s.sub.endpoint == endpoint));
        self.save(&subs)
    }

    /// Whether `device` has a subscription with `endpoint`.
    pub fn subscribed(&self, device: &str, endpoint: &str) -> bool {
        self.subs.lock().unwrap().iter().any(|s| s.device == device && s.sub.endpoint == endpoint)
    }

    /// Forget the subscriptions of devices not in `paired`.
    pub fn keep_only(&self, paired: &[String]) {
        let mut subs = self.subs.lock().unwrap();
        let before = subs.len();
        subs.retain(|s| paired.contains(&s.device));
        if subs.len() != before
            && let Err(e) = self.save(&subs)
        {
            log::warn!("push: can't save: {e}");
        }
    }

    /// Send `msg` to every subscription, each on a thread of its own; ones
    /// their push service says are gone are forgotten.
    pub fn send_all(self: &Arc<Self>, msg: &Message) {
        self.send_where(msg, |_| true);
    }

    /// Send `msg` to the subscription with `endpoint` alone.
    pub fn send_to(self: &Arc<Self>, endpoint: &str, msg: &Message) {
        self.send_where(msg, |s| s.endpoint == endpoint);
    }

    fn send_where(self: &Arc<Self>, msg: &Message, which: impl Fn(&Subscription) -> bool) {
        let payload = match serde_json::to_vec(msg) {
            Ok(p) if p.len() <= MAX_PAYLOAD => p,
            _ => {
                let mut short = msg.clone();
                short.body = short.body.chars().take(400).collect();
                short.title = short.title.chars().take(120).collect();
                serde_json::to_vec(&short).unwrap_or_default()
            },
        };
        let subs: Vec<Sub> = self.subs.lock().unwrap().iter().filter(|s| which(&s.sub)).cloned().collect();
        for s in subs {
            let (push, payload) = (self.clone(), payload.clone());
            let _ = std::thread::Builder::new().name("web push".into()).spawn(move || match push.send(&s.sub, &payload) {
                Ok(status) if status == 404 || status == 410 => {
                    log::info!("push: a subscription of {} is gone", s.device);
                    let _ = push.unsubscribe(&s.device, &s.sub.endpoint);
                },
                Ok(status) if !(200..300).contains(&status) => log::warn!("push: {} answered {status}", host_of(&s.sub.endpoint)),
                Ok(_) => {},
                Err(e) => log::warn!("push: {}: {e}", host_of(&s.sub.endpoint)),
            });
        }
    }

    /// Post `payload` to `sub`'s push service; its HTTP status.
    fn send(&self, sub: &Subscription, payload: &[u8]) -> io::Result<u16> {
        let (p256dh, auth) = decode_keys(&sub.keys)?;
        let body = encrypt(payload, &p256dh, &auth)?;
        let (host, port, path) = split_url(&sub.endpoint)?;
        let jwt = self.vapid_token(&format!("https://{host}"))?;
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/octet-stream\r\nContent-Encoding: aes128gcm\r\n\
             Content-Length: {}\r\nTTL: {TTL_SECONDS}\r\nUrgency: high\r\nAuthorization: vapid t={jwt}, k={}\r\nConnection: close\r\n\r\n",
            body.len(),
            self.public_key()
        );
        let mut request = head.into_bytes();
        request.extend_from_slice(&body);
        https_post(&host, port, &request)
    }

    /// A VAPID token for push service `aud` (its origin), for 12 hours.
    fn vapid_token(&self, aud: &str) -> io::Result<String> {
        let exp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) + 12 * 3600;
        let header = B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = B64.encode(serde_json::json!({ "aud": aud, "exp": exp, "sub": SUBJECT }).to_string());
        let input = format!("{header}.{claims}");
        let sig = self.key.sign(&SystemRandom::new(), input.as_bytes()).map_err(|_| io::Error::other("can't sign"))?;
        Ok(format!("{input}.{}", B64.encode(sig.as_ref())))
    }

    fn save(&self, subs: &[Sub]) -> io::Result<()> {
        let stored = Stored { vapid: B64.encode(&self.pkcs8), subs: subs.to_vec() };
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&stored)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(tmp, &self.path)
    }
}

fn decode_keys(k: &Keys) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidInput, format!("bad {what}"));
    let p256dh = B64.decode(k.p256dh.trim_end_matches('=')).map_err(|_| bad("p256dh"))?;
    let auth = B64.decode(k.auth.trim_end_matches('=')).map_err(|_| bad("auth"))?;
    if p256dh.len() != 65 || p256dh[0] != 4 {
        return Err(bad("p256dh"));
    }
    if auth.len() != 16 {
        return Err(bad("auth"));
    }
    Ok((p256dh, auth))
}

/// Only a push service's endpoint: HTTPS, to a name (not an address on
/// this machine's networks, which a page could point it at).
fn check_endpoint(url: &str) -> io::Result<()> {
    let (host, _, _) = split_url(url)?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.parse::<std::net::IpAddr>().is_ok() || !host.contains('.') || host.eq_ignore_ascii_case("localhost") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a push service"));
    }
    Ok(())
}

/// `https://host[:port]/path` as its host, port and path.
fn split_url(url: &str) -> io::Result<(String, u16, String)> {
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, "not an https URL");
    let rest = url.strip_prefix("https://").ok_or_else(bad)?;
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || authority.starts_with('[') => (h, p.parse().map_err(|_| bad())?),
        _ => (authority, 443),
    };
    if host.is_empty() || host.contains(['@', ' ', '\r', '\n']) || path.contains([' ', '\r', '\n']) {
        return Err(bad());
    }
    Ok((host.to_owned(), port, if path.is_empty() { "/".into() } else { path.to_owned() }))
}

fn host_of(url: &str) -> String {
    split_url(url).map(|(h, _, _)| h).unwrap_or_default()
}

/// The output length of an HKDF expansion.
struct Len(usize);

impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

fn expand(prk: &hkdf::Prk, info: &[u8], len: usize) -> io::Result<Vec<u8>> {
    let mut out = vec![0; len];
    prk.expand(&[info], Len(len)).and_then(|okm| okm.fill(&mut out)).map_err(|_| io::Error::other("hkdf"))?;
    Ok(out)
}

/// The keys of RFC 8291 for a message: its content key and nonce.
fn message_keys(ecdh: &[u8], auth: &[u8], ua_public: &[u8], as_public: &[u8], salt: &[u8]) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let prk_key = hkdf::Salt::new(hkdf::HKDF_SHA256, auth).extract(ecdh);
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public);
    let ikm = expand(&prk_key, &key_info, 32)?;
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(&ikm);
    Ok((expand(&prk, b"Content-Encoding: aes128gcm\0", 16)?, expand(&prk, b"Content-Encoding: nonce\0", 12)?))
}

/// `payload` encrypted for the browser key `ua_public` and secret `auth`,
/// as one `aes128gcm` record with its header.
fn encrypt(payload: &[u8], ua_public: &[u8], auth: &[u8]) -> io::Result<Vec<u8>> {
    let rng = SystemRandom::new();
    let fail = |_| io::Error::other("crypto");
    let mut salt = [0u8; 16];
    rng.fill(&mut salt).map_err(fail)?;
    let private = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).map_err(fail)?;
    let as_public = private.compute_public_key().map_err(fail)?.as_ref().to_vec();
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, ua_public);
    let ecdh = agreement::agree_ephemeral(private, &peer, |s| s.to_vec()).map_err(fail)?;
    let (cek, nonce) = message_keys(&ecdh, auth, ua_public, &as_public, &salt)?;
    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &cek).map_err(fail)?);
    let mut data = payload.to_vec();
    // The last (and only) record's delimiter.
    data.push(2);
    let nonce = aead::Nonce::try_assume_unique_for_key(&nonce).map_err(fail)?;
    key.seal_in_place_append_tag(nonce, aead::Aad::empty(), &mut data).map_err(fail)?;
    let mut out = Vec::with_capacity(16 + 4 + 1 + as_public.len() + data.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&4096u32.to_be_bytes());
    out.push(as_public.len() as u8);
    out.extend_from_slice(&as_public);
    out.extend_from_slice(&data);
    Ok(out)
}

fn client_config() -> io::Result<Arc<rustls::ClientConfig>> {
    static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            let found = rustls_native_certs::load_native_certs();
            let (added, _) = roots.add_parsable_certificates(found.certs);
            if added == 0 {
                return Err("no root certificates".into());
            }
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .with_root_certificates(roots)
                .with_no_client_auth();
            Ok(Arc::new(config))
        })
        .clone()
        .map_err(io::Error::other)
}

/// Send `request` (a whole HTTP/1.1 request) to `host` over TLS; the
/// status of its answer.
fn https_post(host: &str, port: u16, request: &[u8]) -> io::Result<u16> {
    let name = rustls_pki_types::ServerName::try_from(host.to_owned()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let conn = rustls::ClientConnection::new(client_config()?, name).map_err(io::Error::other)?;
    let addr = (host, port).to_socket_addrs()?.next().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no address"))?;
    let sock = TcpStream::connect_timeout(&addr, NET_TIME)?;
    sock.set_read_timeout(Some(NET_TIME))?;
    sock.set_write_timeout(Some(NET_TIME))?;
    let mut tls = rustls::StreamOwned::new(conn, sock);
    tls.write_all(request)?;
    tls.flush()?;
    // The status line is all that is read.
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n") && head.len() < 256 {
        match tls.read(&mut byte)? {
            0 => break,
            _ => head.push(byte[0]),
        }
    }
    let line = String::from_utf8_lossy(&head);
    line.split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("bad answer {line:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_decrypts_with_the_browsers_key() {
        let rng = SystemRandom::new();
        // The browser's side.
        let ua = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let ua_public = ua.compute_public_key().unwrap().as_ref().to_vec();
        let auth = [7u8; 16];
        let body = encrypt(br#"{"title":"Claude"}"#, &ua_public, &auth).unwrap();
        let (salt, rest) = body.split_at(16);
        assert_eq!(&rest[..4], &4096u32.to_be_bytes());
        let id_len = rest[4] as usize;
        let as_public = &rest[5..5 + id_len];
        let mut data = rest[5 + id_len..].to_vec();
        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, as_public);
        let ecdh = agreement::agree_ephemeral(ua, &peer, |s| s.to_vec()).unwrap();
        let (cek, nonce) = message_keys(&ecdh, &auth, &ua_public, as_public, salt).unwrap();
        let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &cek).unwrap());
        let plain = key.open_in_place(aead::Nonce::try_assume_unique_for_key(&nonce).unwrap(), aead::Aad::empty(), &mut data).unwrap();
        assert_eq!(plain, b"{\"title\":\"Claude\"}\x02");
    }

    #[test]
    fn rfc_8291_keys() {
        // The example of RFC 8291, section 5.
        let d = |s: &str| B64.decode(s).unwrap();
        let ecdh = d("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs");
        let auth = d("BTBZMqHH6r4Tts7J_aSIgg");
        let ua_public = d("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4");
        let as_public = d("BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8");
        let salt = d("DGv6ra1nlYgDCS1FRnbzlw");
        let (cek, nonce) = message_keys(&ecdh, &auth, &ua_public, &as_public, &salt).unwrap();
        assert_eq!(B64.encode(cek), "oIhVW04MRdy2XN9CiKLxTg");
        assert_eq!(B64.encode(nonce), "4h_95klXJ5E_qnoN");
    }

    #[test]
    fn only_a_push_service_is_posted_to() {
        assert!(check_endpoint("https://web.push.apple.com/QGuQyavXutnMH").is_ok());
        assert!(check_endpoint("https://fcm.googleapis.com/fcm/send/abc").is_ok());
        assert!(check_endpoint("http://fcm.googleapis.com/fcm/send/abc").is_err());
        assert!(check_endpoint("https://127.0.0.1/x").is_err());
        assert!(check_endpoint("https://[::1]:8080/x").is_err());
        assert!(check_endpoint("https://localhost/x").is_err());
        assert!(check_endpoint("https://router/x").is_err());
        assert_eq!(split_url("https://a.b:8443/p?q").unwrap(), ("a.b".into(), 8443, "/p?q".into()));
        assert_eq!(split_url("https://a.b").unwrap(), ("a.b".into(), 443, "/".into()));
    }

    #[test]
    fn subscriptions_are_kept_per_device() {
        let dir = tempfile::tempdir().unwrap();
        let push = Push::load(dir.path()).unwrap();
        let key = push.public_key();
        let ua = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new()).unwrap();
        let keys = Keys { p256dh: B64.encode(ua.compute_public_key().unwrap().as_ref()), auth: B64.encode([1u8; 16]) };
        let sub = |n: u32| Subscription { endpoint: format!("https://push.example.com/{n}"), keys: keys.clone() };
        push.subscribe("d1", sub(1)).unwrap();
        push.subscribe("d2", sub(2)).unwrap();
        assert!(push.subscribe("d1", Subscription { endpoint: "https://10.0.0.1/".into(), keys: keys.clone() }).is_err());
        // Read back with the same key.
        let again = Push::load(dir.path()).unwrap();
        assert_eq!(again.public_key(), key);
        assert!(again.subscribed("d1", "https://push.example.com/1"));
        again.keep_only(&["d2".into()]);
        assert!(!again.subscribed("d1", "https://push.example.com/1"));
        assert!(again.subscribed("d2", "https://push.example.com/2"));
        for n in 10..20 {
            again.subscribe("d2", sub(n)).unwrap();
        }
        assert_eq!(again.subs.lock().unwrap().len(), MAX_PER_DEVICE);
        assert!(again.subscribed("d2", "https://push.example.com/19"));
    }

    #[test]
    fn a_vapid_token_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let push = Push::load(dir.path()).unwrap();
        let t = push.vapid_token("https://fcm.googleapis.com").unwrap();
        let parts: Vec<&str> = t.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: serde_json::Value = serde_json::from_slice(&B64.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        let public = B64.decode(push.public_key()).unwrap();
        let verify = ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, public);
        verify.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &B64.decode(parts[2]).unwrap()).unwrap();
    }
}
