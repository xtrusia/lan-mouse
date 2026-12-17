//! TLS 1.3 with both peers authenticated by certificate fingerprint.

use std::{
    collections::HashMap,
    io,
    net::TcpStream,
    ops::DerefMut,
    sync::{Arc, RwLock},
};

use rustls::{
    CertificateError, ClientConfig, ConnectionCommon, DigitallySignedStruct, DistinguishedName,
    Error, ServerConfig, SideData, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, ring, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    version::TLS13,
};
use webrtc_dtls::crypto::Certificate;

use crate::crypto;

pub(crate) type AuthorizedKeys = Arc<RwLock<HashMap<String, String>>>;

/// not verified, peers are identified by fingerprint
pub(crate) const SERVER_NAME: &str = "lan-mouse";

#[derive(Debug)]
struct FingerprintVerifier {
    /// `None` accepts every certificate, the caller has to check its fingerprint
    authorized: Option<AuthorizedKeys>,
    provider: Arc<CryptoProvider>,
}

impl FingerprintVerifier {
    fn check(&self, cert: &CertificateDer<'_>) -> Result<(), Error> {
        let Some(authorized) = &self.authorized else {
            return Ok(());
        };
        let fingerprint = crypto::generate_fingerprint(cert);
        if authorized.read().expect("lock").contains_key(&fingerprint) {
            Ok(())
        } else {
            log::warn!("rejected unauthorized certificate {fingerprint}");
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn check_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, signature, algorithms)
    }

    fn schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(end_entity)
            .map(|_| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("TLS 1.2 is not offered".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.check_signature(message, cert, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for FingerprintVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(end_entity)
            .map(|_| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("TLS 1.2 is not offered".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.check_signature(message, cert, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

type Identity = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

fn identity(cert: &Certificate) -> Identity {
    let key = PrivatePkcs8KeyDer::from(cert.private_key.serialized_der.clone());
    (cert.certificate.clone(), key.into())
}

fn verifier(authorized: Option<AuthorizedKeys>) -> (Arc<CryptoProvider>, Arc<FingerprintVerifier>) {
    let provider = Arc::new(ring::default_provider());
    let verifier = FingerprintVerifier {
        authorized,
        provider: provider.clone(),
    };
    (provider, Arc::new(verifier))
}

pub(crate) fn server_config(
    cert: &Certificate,
    authorized: Option<AuthorizedKeys>,
    protocol: &[u8],
) -> Result<Arc<ServerConfig>, Error> {
    let (certs, key) = identity(cert);
    let (provider, verifier) = verifier(authorized);
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)?;
    config.alpn_protocols = vec![protocol.to_vec()];
    Ok(Arc::new(config))
}

pub(crate) fn client_config(
    cert: &Certificate,
    authorized: Option<AuthorizedKeys>,
    protocol: &[u8],
) -> Result<Arc<ClientConfig>, Error> {
    let (certs, key) = identity(cert);
    let (provider, verifier) = verifier(authorized);
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(certs, key)?;
    config.alpn_protocols = vec![protocol.to_vec()];
    Ok(Arc::new(config))
}

pub(crate) fn complete_handshake<S: SideData>(
    conn: &mut impl DerefMut<Target = ConnectionCommon<S>>,
    stream: &mut TcpStream,
    protocol: &[u8],
) -> io::Result<()> {
    while conn.is_handshaking() {
        conn.complete_io(stream)?;
    }
    if conn.alpn_protocol() != Some(protocol) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "peer uses another protocol",
        ));
    }
    Ok(())
}
