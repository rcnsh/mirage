//! The HTTPS proxy's certificate authority, kept in mitmproxy's files so clients that trust the
//! Python gateway's CA trust this one.
//!
//! An existing `mitmproxy-ca.pem` (mitmproxy writes a PKCS#1 RSA key followed by the certificate)
//! is loaded as it is. When there is none, a CA is made the way mitmproxy makes one: RSA 2048,
//! `CN=mitmproxy, O=mitmproxy`, valid from two days ago for ten years, and written to the same
//! file names, so the Python gateway can load it too. mitmproxy's `.p12` and `dhparam` files are
//! for installing the CA on devices and aren't written.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, PKCS_RSA_SHA256, RsaKeySize, SerialNumber};
use regex::Regex;

/// The CA's key and certificate, in one file (what mitmproxy loads).
pub const CA_KEY_AND_CERT: &str = "mitmproxy-ca.pem";
/// The CA's certificate alone: what clients trust.
pub const CA_CERT: &str = "mitmproxy-ca-cert.pem";
/// The certificate again, under the name some systems want for an import.
pub const CA_CERT_CER: &str = "mitmproxy-ca-cert.cer";

/// Why the CA couldn't be loaded or made.
#[derive(Debug, thiserror::Error)]
pub enum CaError {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{path}: {what}")]
    Invalid { path: PathBuf, what: String },
    #[error("making a CA failed: {0}")]
    Generate(#[from] rcgen::Error),
}

/// Where the CA lives under a mirage home.
pub fn ca_dir(home: &Path) -> PathBuf {
    home.join("ca")
}

/// A loaded CA: the signer for leaf certificates and the certificate file clients trust.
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

/// Load the CA in `dir`, making one (and the directory) if there is none.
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
    let (_, _, cert_pem) = blocks.iter().find(|(label, _, _)| label == "CERTIFICATE").ok_or_else(|| invalid("no certificate"))?;
    let key = KeyPair::try_from(key.as_slice()).map_err(|e| invalid(&format!("the key doesn't load: {e}")))?;
    let issuer = Issuer::from_ca_cert_pem(cert_pem, key).map_err(|e| invalid(&format!("the certificate doesn't load: {e}")))?;
    let cert_path = dir.join(CA_CERT);
    if !cert_path.exists() {
        std::fs::write(&cert_path, format!("{cert_pem}\n")).map_err(io(&cert_path))?;
    }
    Ok(Ca { issuer, cert_path })
}

/// Make a CA as mitmproxy does and write its files to `dir`.
fn create(dir: &Path) -> Result<(), CaError> {
    std::fs::create_dir_all(dir).map_err(io(dir))?;
    let key = KeyPair::generate_rsa_for(&PKCS_RSA_SHA256, RsaKeySize::_2048)?;
    let mut params = CertificateParams::default();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, "mitmproxy");
    name.push(DnType::OrganizationName, "mitmproxy");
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
    let tmp = dir.join(format!(".{CA_KEY_AND_CERT}.{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp).map_err(io(&tmp))?;
    file.write_all(format!("{}{}", key.serialize_pem(), cert.pem()).as_bytes()).map_err(io(&tmp))?;
    drop(file);
    for name in [CA_CERT, CA_CERT_CER] {
        let path = dir.join(name);
        std::fs::write(&path, cert.pem()).map_err(io(&path))?;
    }
    // The key file last: its presence is what says the CA exists.
    std::fs::rename(&tmp, &key_and_cert).map_err(io(&key_and_cert))?;
    Ok(())
}
