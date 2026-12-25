//! The HTTPS proxy's certificate authority, kept under mitmproxy's file names, so a CA already in
//! `~/.mirage/ca` that clients trust (mitmproxy's own shape, a PKCS#1 key) loads as it is.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hudsucker::rustls;
use hudsucker::rustls::pki_types::pem::PemObject;
use hudsucker::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rcgen::string::Ia5String;
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, PKCS_RSA_SHA256, RsaKeySize, SanType, SerialNumber};

pub const CA_KEY_AND_CERT: &str = "mitmproxy-ca.pem";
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

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> CaError + '_ {
    move |source| CaError::Io { path: path.to_path_buf(), source }
}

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
    let key = PrivateKeyDer::from_pem_slice(text.as_bytes()).map_err(|e| invalid(&format!("no private key it can read: {e}")))?;
    let key = KeyPair::try_from(&key).map_err(|e| invalid(&format!("the key doesn't load: {e}")))?;
    let cert = CertificateDer::from_pem_slice(text.as_bytes()).map_err(|e| invalid(&format!("no certificate it can read: {e}")))?;
    let cert_pem = crate::clientenv::certs(&text).into_iter().next().ok_or_else(|| invalid("no certificate"))?;
    let issuer = Issuer::from_ca_cert_der(&cert, key).map_err(|e| invalid(&format!("the certificate doesn't load: {e}")))?;
    for name in [CA_CERT, CA_CERT_CER] {
        let file = dir.join(name);
        if CertificateDer::from_pem_file(&file).ok().as_ref() != Some(&cert) {
            mirage_core::os::write_atomic(&file, format!("{cert_pem}\n").as_bytes()).map_err(io(&file))?;
        }
    }
    Ok(Ca { issuer, cert_path: dir.join(CA_CERT) })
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

    let key_and_cert = dir.join(CA_KEY_AND_CERT);
    mirage_core::os::write_new(&key_and_cert, format!("{}{}", key.serialize_pem(), cert.pem()).as_bytes()).map(drop).map_err(io(&key_and_cert))
}

/// Signs a leaf per host. An IP host gets an IP address SAN: a client checking an IP host against
/// a DNS SAN refuses the handshake.
pub struct Authority {
    issuer: Issuer<'static, KeyPair>,
    private_key: PrivateKeyDer<'static>,
    provider: Arc<rustls::crypto::CryptoProvider>,
    cache: Mutex<HashMap<String, Arc<rustls::ServerConfig>>>,
}

const CACHE_SIZE: usize = 1000;

impl Authority {
    pub fn new(ca: Ca) -> Self {
        // PKCS#1 or PKCS#8, as the CA's file has it.
        let private_key = PrivateKeyDer::try_from(ca.issuer.key().serialize_der()).expect("a key that loaded is in a form rustls takes");
        Authority { issuer: ca.issuer, private_key, provider: Arc::new(rustls::crypto::aws_lc_rs::default_provider()), cache: Mutex::new(HashMap::new()) }
    }

    pub fn leaf(&self, host: &str) -> Result<CertificateDer<'static>, rcgen::Error> {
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
