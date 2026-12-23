use std::{io, sync::Arc};

use rcgen::{
    BasicConstraints, CertificateParams, CustomExtension, DistinguishedName, DnType, IsCa, Issuer,
    KeyPair,
};
use rustls::ServerConfig;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

use crate::Fake;

/// Which certificate the loopback peer presents.
#[derive(Clone, Copy)]
pub enum Leaf {
    /// Valid for the loopback IP address.
    Loopback,
    /// Self-signed with localhost as its only name.
    SelfSignedLocalhost,
    /// Test fault: the peer presents a leaf for a different host.
    OtherHost,
    /// Test fault: the peer presents an expired loopback leaf.
    Expired,
    /// Test fault: the peer signs the handshake with a different ECDSA key from its leaf.
    WrongSigningKey,
    /// Test fault: the peer presents a truncated DNS name in its subject alternative name extension.
    /// The client must reject unreadable names and report the fingerprints, so the
    /// caller can identify the certificate.
    MalformedNames,
}

/// Ephemeral loopback TLS server configuration and matching client trust material.
pub struct LoopbackTls {
    /// Server TLS configuration presenting a fresh `127.0.0.1` leaf certificate.
    pub server_config: ServerConfig,
    /// PEM of the test CA that signed the loopback leaf.
    pub ca_pem: Vec<u8>,
    /// DER bytes of the loopback leaf certificate.
    pub leaf_der: Vec<u8>,
}

/// Generates a fresh loopback TLS server configuration and matching client trust material.
///
/// # Errors
/// Returns an error if certificate generation or TLS setup fails.
pub fn loopback_tls() -> io::Result<LoopbackTls> {
    certificates(Leaf::Loopback).map_err(io::Error::other)
}

/// A loopback TLS fixture for an upgrade and, after a 404, a versions GET.
pub struct Listener {
    /// HTTPS base address including the OS-assigned port.
    pub base_url: String,
    /// PEM of the test trust anchor (the leaf itself when self-signed).
    pub ca_pem: Vec<u8>,
    /// DER bytes of the exact ECDSA leaf presented by this listener.
    pub leaf_der: Vec<u8>,
    /// Completes after the peer shuts down or fails.
    pub task: JoinHandle<io::Result<()>>,
}

impl Fake {
    /// Starts this peer on a loopback TLS listener with a fresh CA and leaf.
    ///
    /// # Errors
    /// Returns an error if certificate generation, TLS setup or binding fails.
    pub async fn listen(&self, leaf: Leaf) -> io::Result<Listener> {
        let LoopbackTls {
            server_config,
            ca_pem,
            leaf_der,
        } = certificates(leaf).map_err(io::Error::other)?;
        let acceptor = TlsAcceptor::from(Arc::new(server_config));
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let base_url = format!("https://{}", listener.local_addr()?);
        let fake = self.clone();
        let missing_version = self.state().missing_version;
        let task = tokio::spawn(async move {
            let serve = async |tcp| {
                let tls = acceptor.accept(tcp).await?;
                if tls.get_ref().1.alpn_protocol() == Some(b"h2") {
                    return Err(io::Error::other("HTTP/1.1 upgrade unavailable over h2"));
                }
                fake.serve(tls).await
            };
            let (first, _) = listener.accept().await?;
            if missing_version {
                serve(first).await?;
                return serve(listener.accept().await?.0).await;
            }
            // A connected client can read /api/versions while its WebSocket is open.
            tokio::select! {
                result = serve(first) => result,
                result = async {
                    loop {
                        serve(listener.accept().await?.0).await?;
                    }
                } => result,
            }
        });
        Ok(Listener {
            base_url,
            ca_pem,
            leaf_der,
            task,
        })
    }
}

/// Builds the leaf and a TLS configuration that prefers h2 over HTTP/1.1, as `TrueNAS` does.
/// The HTTP/1.1 WebSocket upgrade fails over h2, so a client must not offer it.
fn certificates(leaf: Leaf) -> Result<LoopbackTls, Box<dyn std::error::Error + Send + Sync>> {
    let name = match leaf {
        Leaf::OtherHost => "other.invalid",
        Leaf::SelfSignedLocalhost => "localhost",
        Leaf::Loopback | Leaf::Expired | Leaf::WrongSigningKey | Leaf::MalformedNames => {
            "127.0.0.1"
        }
    };
    let mut params = CertificateParams::new(vec![name.into()])?;
    if matches!(leaf, Leaf::MalformedNames) {
        params.subject_alt_names.clear();
        // The DNS name declares two bytes but contains only one.
        params
            .custom_extensions
            .push(CustomExtension::from_oid_content(
                &[2, 5, 29, 17],
                b"\x30\x03\x82\x02x".to_vec(),
            ));
    }
    if matches!(leaf, Leaf::Expired) {
        params.not_before = rcgen::date_time_ymd(2000, 1, 1);
        params.not_after = rcgen::date_time_ymd(2001, 1, 1);
    }
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
    let (cert, ca_pem) = if matches!(leaf, Leaf::SelfSignedLocalhost) {
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "localhost");
        let cert = params.self_signed(&key)?;
        let anchor = cert.pem().into_bytes();
        (cert, anchor)
    } else {
        let mut ca_params = CertificateParams::default();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.distinguished_name = DistinguishedName::new();
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "truenas-fake test CA");
        let ca_key = KeyPair::generate()?;
        let ca = ca_params.self_signed(&ca_key)?;
        let issuer = Issuer::new(ca_params, ca_key);
        (params.signed_by(&key, &issuer)?, ca.pem().into_bytes())
    };
    let mut config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    )?;
    if matches!(leaf, Leaf::WrongSigningKey) {
        let other_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let signing_key = config
            .crypto_provider()
            .key_provider
            .load_private_key(PrivatePkcs8KeyDer::from(other_key.serialize_der()).into())?;
        let mismatched = CertifiedKey::new(vec![cert.der().clone()], signing_key);
        config.cert_resolver = Arc::new(SingleCertAndKey::from(mismatched));
    }
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(LoopbackTls {
        server_config: config,
        ca_pem,
        leaf_der: cert.der().to_vec(),
    })
}
