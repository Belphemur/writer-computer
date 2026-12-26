//! The control channel's TLS: the host's self-signed identity (`rcgen`, 10 years, ECDSA P-384
//! PKCS#8 key) and the desktop's certificate pin (SHA-256 of the certificate DER, `SPECs/server-mode-spec.md`
//! §4.1). The crypto provider is passed explicitly (`aws-lc-rs`) rather than relying on the
//! process-wide install `src/tls.rs` makes for reqwest, so the control channel works before any
//! HTTP client exists.

use super::sha256_hex;
use base64::Engine as _;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::sync::Arc;

/// The pin of a certificate: lowercase hex SHA-256 of its DER encoding (64 hex chars).
pub fn cert_pin(der: &[u8]) -> String {
    sha256_hex(der)
}

/// The generated certificate pair, in PEM (what is stored) and DER (what rustls loads).
#[derive(Clone, PartialEq, Eq)]
pub struct GeneratedCert {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

impl std::fmt::Debug for GeneratedCert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedCert")
            .field("cert_pem", &self.cert_pem)
            .field("key_pem", &"<redacted>")
            .field("cert_der", &self.cert_der.len())
            .field("key_der", &"<redacted>")
            .finish()
    }
}

/// Generate the host's self-signed certificate: valid 10 years from today (UTC), CN = the host's
/// `deviceId`, SAN = its control `hostId` (a DNS name; 32 hex chars). The key is rcgen's default
/// ECDSA P-384, serialized as PKCS#8.
pub fn generate_self_signed(device_id: &str, host_id: &str) -> Result<GeneratedCert, String> {
    let now_ms = crate::features::recovery::now_ms();
    let days = (now_ms / 86_400_000) as i64;
    let (year, month, day) = crate::bases::datetime::civil_from_days(days);
    let end_year = year + 10;
    let end_day = day.min(crate::bases::datetime::days_in_month(end_year, month));
    let mut params = rcgen::CertificateParams::new(vec![host_id.to_string()])
        .map_err(|_| "the control certificate parameters could not be built".to_string())?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, device_id);
    params.not_before = rcgen::date_time_ymd(year as i32, month as u8, day as u8);
    params.not_after = rcgen::date_time_ymd(end_year as i32, month as u8, end_day as u8);
    let key =
        rcgen::KeyPair::generate().map_err(|_| "a control key pair could not be generated")?;
    let cert = params
        .self_signed(&key)
        .map_err(|_| "the control certificate could not be generated")?;
    Ok(GeneratedCert {
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
        cert_der: cert.der().as_ref().to_vec(),
        key_der: key.serialize_der(),
    })
}

/// Decode one PEM block with the given label (`CERTIFICATE`, `PRIVATE KEY`). Anything else around
/// the block (before it, after its closing marker, or a second block) or invalid base64 is an
/// error: a corrupt pair is refused, never silently replaced.
pub fn pem_decode(text: &str, label: &str) -> Result<Vec<u8>, String> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut lines = text.lines().map(|l| l.trim()).filter(|l| !l.is_empty());
    let first = lines
        .next()
        .ok_or_else(|| "the PEM file is empty".to_string())?;
    if first != begin {
        return Err("the PEM file does not start with its expected block".into());
    }
    let mut body = String::new();
    let mut closed = false;
    for line in lines.by_ref() {
        if line == end {
            closed = true;
            break;
        }
        if line.starts_with("-----") {
            return Err("the PEM file has an unexpected block marker".into());
        }
        body.push_str(line);
    }
    if !closed {
        return Err("the PEM block is not closed".into());
    }
    if lines.next().is_some() {
        return Err("the PEM file has content after the block".into());
    }
    base64::engine::general_purpose::STANDARD
        .decode(body.as_bytes())
        .map_err(|_| "the PEM block is not valid base64".to_string())
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// The host's server TLS configuration for its stored certificate key pair, built with the
/// aws-lc-rs provider explicitly. A mismatch between key and certificate is an error.
pub fn server_config(cert_der: &[u8], key_der: &[u8]) -> Result<Arc<rustls::ServerConfig>, String> {
    let cert = CertificateDer::from(cert_der.to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der.to_vec()));
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|_| "the control TLS versions could not be configured".to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|_| "the control TLS certificate and key do not match".to_string())?;
    Ok(Arc::new(config))
}

/// Normalize a pin: 64 hex chars, lowercase. Anything else is refused before connecting.
pub fn normalize_pin(pin: &str) -> Result<String, String> {
    let pin = pin.trim().to_ascii_lowercase();
    if pin.len() != 64 || !pin.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("the certificate pin is not a SHA-256 fingerprint".into());
    }
    Ok(pin)
}

/// Accepts only a server certificate whose DER SHA-256 equals the pinned hex. No CA and no
/// hostname validation is involved: a self-signed pin, fail closed.
struct PinVerifier {
    pin: String,
    provider: Arc<CryptoProvider>,
}

impl std::fmt::Debug for PinVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PinVerifier(<pinned>)")
    }
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let got = cert_pin(end_entity.as_ref());
        if crate::ipc::protocol::token_matches(&self.pin, &got) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The client TLS configuration pinned to one host certificate fingerprint.
pub fn client_config(pin: &str) -> Result<Arc<rustls::ClientConfig>, String> {
    let pin = normalize_pin(pin)?;
    let provider = provider();
    let verifier = Arc::new(PinVerifier {
        pin,
        provider: Arc::clone(&provider),
    });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| "the control TLS versions could not be configured".to_string())?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Parse the server name the client sends in its TLS handshake. The pin verifier does not validate
/// the name (the pin is the identity), but rustls still wants a valid DNS `ServerName`; callers
/// pass the host's `hostId` (32 hex characters) when they know it.
pub fn server_name(name: &str) -> Result<ServerName<'static>, String> {
    ServerName::try_from(name.to_string())
        .map_err(|_| "the server name is not a valid DNS name".to_string())
}
