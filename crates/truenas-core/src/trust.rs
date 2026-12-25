use std::{fmt, io, net::IpAddr, path::Path, str::FromStr, sync::Arc};

use aws_lc_rs::digest::{SHA1_FOR_LEGACY_USE_ONLY, SHA256, digest};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{
        CryptoProvider, WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature,
    },
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
};
use rustls_native_certs::CertificateResult;
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

use crate::{Error, Result, secret::SecretScrubber};

/// SHA-256 of a server's complete DER-encoded leaf certificate.
///
/// Parsing accepts 64 hexadecimal digits in either case, with optional colons.
///
/// # Examples
///
/// ```
/// use truenas_core::Fingerprint;
///
/// # fn main() -> truenas_core::Result<()> {
/// let pin: Fingerprint = ["AB"; 32].join(":").parse()?;
/// assert_eq!(pin.to_string(), "ab".repeat(32));
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Fingerprint(String);

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Fingerprint {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self> {
        let hex = input.replace(':', "");
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::InvalidConnection(
                "expected 64 hexadecimal digits with optional colons",
            ));
        }
        Ok(Self(hex.to_ascii_lowercase()))
    }
}

fn hex(bytes: &[u8]) -> String {
    fmt::from_fn(|f| {
        for byte in bytes {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    })
    .to_string()
}

impl Fingerprint {
    fn of(leaf: &CertificateDer<'_>) -> Self {
        Self(hex(digest(&SHA256, leaf).as_ref()))
    }
}

/// How to authenticate the server certificate.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub enum Trust {
    /// Load the operating system's root certificates.
    #[default]
    SystemStore,
    /// Use only these PEM-encoded CA certificates.
    CaPem(Vec<u8>),
    /// Trust this exact leaf while verifying the server possesses its private key.
    Fingerprint(Fingerprint),
}

impl Trust {
    /// Reads the CA certificates from a PEM file.
    ///
    /// # Errors
    /// Returns the I/O error if the file cannot be read. The contents are not parsed
    /// here: malformed PEM is reported by
    /// [`ClientBuilder::connect_lazy`](crate::ClientBuilder::connect_lazy).
    pub fn ca_file(path: impl AsRef<Path>) -> io::Result<Self> {
        std::fs::read(path).map(Self::CaPem)
    }

    pub(crate) fn config(self) -> Result<ClientConfig> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let policy = match self {
            Self::Fingerprint(pin) => Policy::Pin(pin),
            Self::SystemStore => {
                Policy::system(rustls_native_certs::load_native_certs(), &provider)?
            }
            Self::CaPem(pem) => {
                let mut roots = RootCertStore::empty();
                for cert in CertificateDer::pem_slice_iter(&pem) {
                    let cert = cert.map_err(|_cause| Error::InvalidConnection("invalid CA PEM"))?;
                    roots
                        .add(cert)
                        .map_err(|_cause| Error::InvalidConnection("invalid CA certificate"))?;
                }
                Policy::roots(roots, &provider)?
            }
        };
        let algorithms = provider.signature_verification_algorithms;
        Ok(ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_cause| Error::InvalidConnection("no usable TLS versions"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Verifier { policy, algorithms }))
            .with_no_client_auth())
    }
}

#[derive(Debug)]
enum Policy {
    /// Holds the first error met while reading the store, if there was one.
    EmptySystemStore(Option<String>),
    Roots(Arc<WebPkiServerVerifier>),
    Pin(Fingerprint),
}

impl Policy {
    fn system(loaded: CertificateResult, provider: &Arc<CryptoProvider>) -> Result<Self> {
        let failure = loaded.errors.first().map(ToString::to_string);
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(loaded.certs);
        if roots.is_empty() {
            return Ok(Self::EmptySystemStore(failure));
        }
        if let Some(first) = failure {
            let failures = loaded.errors.len();
            tracing::warn!(failures, %first, "could not read all of the system trust store");
        }
        Self::roots(roots, provider)
    }

    fn roots(roots: RootCertStore, provider: &Arc<CryptoProvider>) -> Result<Self> {
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(provider))
            .build()
            .map(Self::Roots)
            .map_err(|_cause| {
                Error::InvalidConnection("trust store contains no usable root certificates")
            })
    }
}

#[derive(Debug)]
struct Verifier {
    policy: Policy,
    algorithms: WebPkiSupportedAlgorithms,
}

/// Carry the actual rejected leaf across the rustls I/O error boundary.
#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
struct Rejected {
    leaf: CertificateDer<'static>,
    reason: String,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let reason = match &self.policy {
            Policy::EmptySystemStore(failure) => {
                let mut reason =
                    "the system trust store contains no usable root certificates".to_owned();
                if let Some(failure) = failure {
                    reason.push_str(": ");
                    reason.push_str(failure);
                }
                reason
            }
            Policy::Pin(pin) if *pin == Fingerprint::of(leaf) => {
                return Ok(ServerCertVerified::assertion());
            }
            Policy::Pin(_) => {
                "SHA-256 fingerprint does not match the trusted fingerprint".to_owned()
            }
            Policy::Roots(verifier) => {
                match verifier.verify_server_cert(leaf, chain, name, ocsp, now) {
                    Ok(verified) => return Ok(verified),
                    Err(error) => error.to_string(),
                }
            }
        };
        Err(
            CertificateError::Other(rustls::OtherError(Arc::new(Rejected {
                leaf: leaf.clone().into_owned(),
                reason,
            })))
            .into(),
        )
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

pub(crate) fn handshake_error(host: &str, error: io::Error, api_key: &SecretScrubber) -> Error {
    let Some(rustls::Error::InvalidCertificate(CertificateError::Other(other))) =
        error.get_ref().and_then(|cause| cause.downcast_ref())
    else {
        return Error::cannot_connect(error, api_key);
    };
    let Some(rejected) = other.0.downcast_ref::<Rejected>() else {
        return Error::cannot_connect(error, api_key);
    };
    Error::UntrustedCertificate {
        host: api_key.scrub_text(host),
        reason: api_key.scrub_text(&rejected.reason),
        sha256: Fingerprint::of(&rejected.leaf),
        sha1: hex(digest(&SHA1_FOR_LEGACY_USE_ONLY, &rejected.leaf).as_ref()).into(),
        names: certificate_names(&rejected.leaf)
            .unwrap_or_default()
            .iter()
            .map(|name| api_key.scrub_text(name))
            .collect(),
    }
}

fn certificate_names(der: &[u8]) -> io::Result<Vec<String>> {
    let (_, cert) = parse_x509_certificate(der).map_err(|err| io::Error::other(err.to_string()))?;
    let mut names = Vec::new();
    if let Some(san) = cert.subject_alternative_name().map_err(io::Error::other)? {
        for name in &san.value.general_names {
            names.push(match name {
                GeneralName::DNSName(dns) => (*dns).to_owned(),
                GeneralName::IPAddress(bytes) => match *bytes {
                    [a, b, c, d] => IpAddr::from([*a, *b, *c, *d]).to_string(),
                    octets if let Ok(v6) = <[u8; 16]>::try_from(octets) => {
                        IpAddr::from(v6).to_string()
                    }
                    _ => name.to_string(),
                },
                GeneralName::RFC822Name(value) | GeneralName::URI(value) => (*value).to_owned(),
                GeneralName::DirectoryName(dn) => dn.to_string(),
                GeneralName::RegisteredID(oid) => oid.to_string(),
                GeneralName::OtherName(..)
                | GeneralName::X400Address(_)
                | GeneralName::EDIPartyName(_)
                | GeneralName::Invalid(..) => name.to_string(),
            });
        }
    }
    for attr in cert.subject().iter_common_name() {
        let cn = if let Ok(value) = attr.as_str() {
            value.to_owned()
        } else if let Ok(value) = attr.attr_value().as_bmpstring() {
            value.string()
        } else {
            // Preserve the bytes of a legacy directory-string encoding.
            format!("#{}", hex(attr.as_slice()))
        };
        if !names.contains(&cn) {
            names.push(cn);
        }
    }
    Ok(names)
}
