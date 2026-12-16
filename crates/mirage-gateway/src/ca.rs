//! The HTTPS proxy's certificate authority, kept in mitmproxy's files so clients that trust the
//! Python gateway's CA trust this one.
//!
//! An existing `mitmproxy-ca.pem` (mitmproxy writes a PKCS#1 RSA key followed by the certificate)
//! is loaded as it is, whatever its subject. When there is none, a CA is made in mitmproxy's shape
//! (a 2048-bit RSA key, ten years) with mirage's name as its subject, and written to the same file
//! names. mitmproxy's `.p12` and `dhparam` files are for installing the CA on
//! devices and aren't written.

use std::collections::HashMap;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use hudsucker::rustls;
use rcgen::string::Ia5String;
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, PKCS_RSA_SHA256, RsaKeySize, SanType, SerialNumber};
use regex::Regex;

pub const CA_KEY_AND_CERT: &str = "mitmproxy-ca.pem";
/// The CA's certificate alone: what clients trust.
pub const CA_CERT: &str = "mitmproxy-ca-cert.pem";
/// The certificate again, under the name some systems want for an import.
pub const CA_CERT_CER: &str = "mitmproxy-ca-cert.cer";

#[derive(Debug, thiserror::Error)]
pub enum CaError {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{path}: {what}")]
    Invalid { path: PathBuf, what: String },
    #[error("making a CA failed: {0}")]
    Generate(#[from] rcgen::Error),
}

pub fn ca_dir(home: &Path) -> PathBuf {
    home.join("ca")
}

pub struct Ca {
    pub issuer: Issuer<'static, KeyPair>,
    pub cert_path: PathBuf,
}

static PEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-----BEGIN ([A-Z0-9 ]+)-----([A-Za-z0-9+/=\s]*)-----END ([A-Z0-9 ]+)-----").expect("valid regex"));

/// The PEM blocks in `text`, as (label, DER, the block's own text).
fn pem_blocks(text: &str) -> Vec<(String, Vec<u8>, String)> {
    PEM.captures_iter(text)
        .filter(|c| c[1] == c[3])
        .filter_map(|c| {
            let b64: String = c[2].chars().filter(|ch| !ch.is_whitespace()).collect();
            Some((c[1].to_string(), B64.decode(b64).ok()?, c[0].to_string()))
        })
        .collect()
}

fn der_len(len: usize) -> Vec<u8> {
    if len < 0x80 {
        return vec![len as u8];
    }
    let bytes: Vec<u8> = len.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
    let mut out = vec![0x80 | bytes.len() as u8];
    out.extend(bytes);
    out
}

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend(der_len(content.len()));
    out.extend_from_slice(content);
    out
}

/// A PKCS#1 RSA key wrapped as PKCS#8, the form the TLS server takes its key in.
fn pkcs1_to_pkcs8(pkcs1: &[u8]) -> Vec<u8> {
    const RSA_ALGORITHM: [u8; 15] = [0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
    let mut body = vec![0x02, 0x01, 0x00];
    body.extend(RSA_ALGORITHM);
    body.extend(der(0x04, pkcs1));
    der(0x30, &body)
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> CaError + '_ {
    move |source| CaError::Io { path: path.to_path_buf(), source }
}

/// The CA in `dir`, made first when there is none.
///
/// Gateways that start at once (the app and `mirage chat`) all end up with the same CA: the key
/// file is linked into place only where none exists, and the certificate files are rewritten from
/// whichever key file won whenever they hold another certificate.
pub fn load_or_create(dir: &Path) -> Result<Ca, CaError> {
    let path = dir.join(CA_KEY_AND_CERT);
    if !path.exists() {
        create(dir)?;
    }
    let text = std::fs::read_to_string(&path).map_err(io(&path))?;
    let invalid = |what: &str| CaError::Invalid { path: path.clone(), what: what.into() };
    let blocks = pem_blocks(&text);
    let key = blocks
        .iter()
        .find_map(|(label, der, _)| match label.as_str() {
            "RSA PRIVATE KEY" => Some(pkcs1_to_pkcs8(der)),
            "PRIVATE KEY" => Some(der.clone()),
            _ => None,
        })
        .ok_or_else(|| invalid("no RSA or PKCS#8 private key"))?;
    let (_, cert_der, cert_pem) = blocks.iter().find(|(label, _, _)| label == "CERTIFICATE").ok_or_else(|| invalid("no certificate"))?;
    let key = KeyPair::try_from(key.as_slice()).map_err(|e| invalid(&format!("the key doesn't load: {e}")))?;
    let issuer = Issuer::from_ca_cert_pem(cert_pem, key).map_err(|e| invalid(&format!("the certificate doesn't load: {e}")))?;
    for name in [CA_CERT, CA_CERT_CER] {
        let file = dir.join(name);
        let holds = std::fs::read_to_string(&file).ok().and_then(|t| pem_blocks(&t).into_iter().find(|(label, _, _)| label == "CERTIFICATE").map(|(_, der, _)| der));
        if holds.as_ref() != Some(cert_der) {
            replace(&file, format!("{cert_pem}\n").as_bytes())?;
        }
    }
    Ok(Ca { issuer, cert_path: dir.join(CA_CERT) })
}

/// Write `bytes` to `path` through a temp file, so a reader never sees half of it.
fn replace(path: &Path, bytes: &[u8]) -> Result<(), CaError> {
    let tmp = temp_beside(path);
    let written = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map_err(io(path))
}

/// A temp file name beside `path` no other process or thread picks.
fn temp_beside(path: &Path) -> PathBuf {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("ca");
    path.with_file_name(format!(".{name}.{}.{}", std::process::id(), hex::encode(rand::random::<[u8; 4]>())))
}

/// Make a CA named mirage in mitmproxy's shape and write its files to `dir`.
fn create(dir: &Path) -> Result<(), CaError> {
    std::fs::create_dir_all(dir).map_err(io(dir))?;
    let key = KeyPair::generate_rsa_for(&PKCS_RSA_SHA256, RsaKeySize::_2048)?;
    let mut params = CertificateParams::default();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, "mirage");
    name.push(DnType::OrganizationName, "mirage");
    params.distinguished_name = name;
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.serial_number = Some(SerialNumber::from_slice(&rand::random::<[u8; 16]>().map(|b| b & 0x7f)));
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::days(2);
    params.not_after = now + time::Duration::days(3650);
    let cert = params.self_signed(&key)?;

    // A private temp file hard-linked into place: the link fails where a key file exists, so a
    // CA another process made first is never replaced, and the certificate files follow the
    // winner (`load_or_create`).
    let key_and_cert = dir.join(CA_KEY_AND_CERT);
    let tmp = temp_beside(&key_and_cert);
    let linked = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&tmp)?.write_all(format!("{}{}", key.serialize_pem(), cert.pem()).as_bytes())?;
        match std::fs::hard_link(&tmp, &key_and_cert) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            other => other,
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    linked.map_err(io(&key_and_cert))
}

/// Signs a certificate for each host a client connects to: the host as the common name and as
/// the one subject alternative name, an IP address SAN for an IP host and a DNS SAN otherwise
/// (a client checking an IP host against a DNS SAN refuses the handshake).
pub struct Authority {
    issuer: Issuer<'static, KeyPair>,
    private_key: rustls::pki_types::PrivateKeyDer<'static>,
    provider: Arc<rustls::crypto::CryptoProvider>,
    cache: Mutex<HashMap<String, Arc<rustls::ServerConfig>>>,
}

/// Server configs kept before the cache starts over.
const CACHE_SIZE: usize = 1000;

impl Authority {
    pub fn new(ca: Ca) -> Self {
        let private_key = rustls::pki_types::PrivatePkcs8KeyDer::from(ca.issuer.key().serialize_der()).into();
        Authority { issuer: ca.issuer, private_key, provider: Arc::new(rustls::crypto::aws_lc_rs::default_provider()), cache: Mutex::new(HashMap::new()) }
    }

    /// A leaf certificate for `host` (an IPv6 host may come in brackets).
    pub fn leaf(&self, host: &str) -> Result<rustls::pki_types::CertificateDer<'static>, rcgen::Error> {
        let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        let mut params = CertificateParams::default();
        params.serial_number = Some(SerialNumber::from_slice(&rand::random::<[u8; 8]>().map(|b| b & 0x7f)));
        let now = time::OffsetDateTime::now_utc();
        params.not_before = now - time::Duration::days(2);
        params.not_after = now + time::Duration::days(365);
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, host);
        params.distinguished_name = name;
        params.subject_alt_names = vec![match host.parse::<IpAddr>() {
            Ok(ip) => SanType::IpAddress(ip),
            Err(_) => SanType::DnsName(Ia5String::try_from(host)?),
        }];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature, KeyUsagePurpose::KeyEncipherment];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        Ok(params.signed_by(self.issuer.key(), &self.issuer)?.into())
    }

    fn server_config(&self, host: &str) -> Option<Arc<rustls::ServerConfig>> {
        if let Some(cfg) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(host) {
            return Some(cfg.clone());
        }
        let cert = match self.leaf(host) {
            Ok(cert) => cert,
            Err(e) => {
                tracing::error!(host, "can't sign a certificate: {e}");
                return None;
            }
        };
        let mut cfg = rustls::ServerConfig::builder_with_provider(self.provider.clone())
            .with_safe_default_protocol_versions()
            .ok()?
            .with_no_client_auth()
            .with_single_cert(vec![cert], self.private_key.clone_key())
            .ok()?;
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let cfg = Arc::new(cfg);
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= CACHE_SIZE {
            cache.clear();
        }
        cache.insert(host.to_string(), cfg.clone());
        Some(cfg)
    }
}

impl hudsucker::certificate_authority::CertificateAuthority for Authority {
    async fn gen_server_config(&self, authority: &http::uri::Authority) -> Arc<rustls::ServerConfig> {
        // A host no certificate can name (not a DNS name or an IP) gets one for "invalid", so the
        // client's handshake fails rather than the proxy.
        self.server_config(authority.host()).or_else(|| self.server_config("invalid")).expect("a certificate for a fixed DNS name signs")
    }
}
