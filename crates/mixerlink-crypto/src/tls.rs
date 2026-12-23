//! TLS 1.3 settings and one throw-away certificate per room session.
//!
//! The certificate checks here accept *any* self-signed certificate, which on its own
//! would be insecure. That is fine only because [`crate::handshake`] afterwards ties
//! the room code to this exact TLS session. What is still checked here is that the
//! other side really holds the private key of the certificate it shows.

use crate::CryptoError;
use mixerlink_proto::limits::ALPN;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ED25519};
use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring as ring_provider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{NoServerSessionStorage, ParsedCertificate};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName as TlsName, Error as TlsError,
    PeerIncompatible, SignatureScheme, version::TLS13,
};
use std::sync::Arc;

/// Name put in the TLS connection attempt. It is not sent and not checked.
pub const SERVER_NAME: &str = "mixerlink";

/// Host side of one room session.
#[derive(Debug)]
pub struct TlsServer {
    pub config: rustls::ServerConfig,
    /// SHA-256 of our own certificate.
    pub fingerprint: [u8; 32],
}

/// Joiner side of one room session.
#[derive(Debug)]
pub struct TlsClient {
    pub config: rustls::ClientConfig,
    /// SHA-256 of our own certificate.
    pub fingerprint: [u8; 32],
}

/// SHA-256 of a certificate.
#[must_use]
pub fn fingerprint(cert: &CertificateDer<'_>) -> [u8; 32] {
    crate::identity::sha256(cert.as_ref())
}

/// rustls marks its ring provider as deprecated because it lacks post-quantum key exchange.
/// Somebody who records the traffic today and owns a large quantum computer one day could
/// read it; for a live music session that is an accepted risk (the alternative needs a C
/// and assembly toolchain).
#[allow(deprecated)]
fn ring_only() -> Arc<CryptoProvider> {
    Arc::new(ring_provider::default_provider())
}

pub fn server_config() -> Result<TlsServer, CryptoError> {
    let (cert, key) = fresh_certificate()?;
    let fingerprint = fingerprint(&cert);
    let provider = ring_only();
    let verifier = Arc::new(AnySelfSigned(Arc::clone(&provider)));
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .map_err(|_| CryptoError::Setup)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![cert], key)
        .map_err(|_| CryptoError::Setup)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    // No resumption and no 0-RTT: every connection does the full handshake.
    config.max_early_data_size = 0;
    config.send_tls13_tickets = 0;
    config.session_storage = Arc::new(NoServerSessionStorage {});
    Ok(TlsServer {
        config,
        fingerprint,
    })
}

pub fn client_config() -> Result<TlsClient, CryptoError> {
    let (cert, key) = fresh_certificate()?;
    let fingerprint = fingerprint(&cert);
    let provider = ring_only();
    let verifier = Arc::new(AnySelfSigned(Arc::clone(&provider)));
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .map_err(|_| CryptoError::Setup)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![cert], key)
        .map_err(|_| CryptoError::Setup)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.enable_early_data = false;
    config.resumption = Resumption::disabled();
    config.enable_sni = false;
    Ok(TlsClient {
        config,
        fingerprint,
    })
}

fn fresh_certificate() -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>), CryptoError> {
    let key = KeyPair::generate_for(&PKCS_ED25519).map_err(|_| CryptoError::Random)?;
    let mut params = CertificateParams::default();
    // The same for everyone, so the certificate reveals nothing about the user.
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, SERVER_NAME);
    let cert = params.self_signed(&key).map_err(|_| CryptoError::Setup)?;
    let private = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    Ok((cert.der().clone(), private))
}

/// Accepts any single certificate, but insists on a valid signature made with its key.
#[derive(Debug)]
struct AnySelfSigned(Arc<CryptoProvider>);

impl AnySelfSigned {
    fn check_shape(
        cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
    ) -> Result<(), TlsError> {
        if !intermediates.is_empty() {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        ParsedCertificate::try_from(cert).map(|_| ())
    }

    fn check_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        // We only ever offer Ed25519; anything else is not a MixerLink peer.
        if dss.scheme != SignatureScheme::ED25519 {
            return Err(PeerIncompatible::NoSignatureSchemesInCommon.into());
        }
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
}

fn no_tls12() -> TlsError {
    PeerIncompatible::Tls12NotOffered.into()
}

impl ServerCertVerifier for AnySelfSigned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        Self::check_shape(end_entity, intermediates).map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(no_tls12())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.check_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

impl ClientCertVerifier for AnySelfSigned {
    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[TlsName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        Self::check_shape(end_entity, intermediates).map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(no_tls12())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.check_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::sign::{CertifiedKey, SingleCertAndKey};
    use rustls::{ClientConnection, ServerConnection};

    /// Runs a TLS handshake in memory.
    fn connect(
        client: rustls::ClientConfig,
        server: rustls::ServerConfig,
    ) -> Result<(ClientConnection, ServerConnection), TlsError> {
        let name = ServerName::try_from(SERVER_NAME).unwrap();
        let mut c = ClientConnection::new(Arc::new(client), name).unwrap();
        let mut s = ServerConnection::new(Arc::new(server)).unwrap();
        for _ in 0..10 {
            let mut wire = Vec::new();
            while c.wants_write() {
                c.write_tls(&mut wire).unwrap();
            }
            let mut rest = wire.as_slice();
            while !rest.is_empty() {
                s.read_tls(&mut rest).unwrap();
                s.process_new_packets()?;
            }
            let mut wire = Vec::new();
            while s.wants_write() {
                s.write_tls(&mut wire).unwrap();
            }
            let mut rest = wire.as_slice();
            while !rest.is_empty() {
                c.read_tls(&mut rest).unwrap();
                c.process_new_packets()?;
            }
        }
        assert!(!c.is_handshaking() && !s.is_handshaking());
        Ok((c, s))
    }

    #[test]
    fn both_sides_see_each_others_certificate() {
        let (client, server) = (client_config().unwrap(), server_config().unwrap());
        let (client_fp, server_fp) = (client.fingerprint, server.fingerprint);
        let (c, s) = connect(client.config, server.config).unwrap();
        assert_eq!(fingerprint(&c.peer_certificates().unwrap()[0]), server_fp);
        assert_eq!(fingerprint(&s.peer_certificates().unwrap()[0]), client_fp);
        assert_eq!(c.protocol_version(), Some(rustls::ProtocolVersion::TLSv1_3));
        assert_eq!(c.alpn_protocol(), Some(ALPN));
    }

    #[test]
    fn certificates_are_fresh_every_time() {
        assert_ne!(
            server_config().unwrap().fingerprint,
            server_config().unwrap().fingerprint
        );
    }

    #[test]
    fn client_without_certificate_is_refused() {
        let provider = ring_only();
        let mut client = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnySelfSigned(provider)))
            .with_no_client_auth();
        client.alpn_protocols = vec![ALPN.to_vec()];
        assert!(connect(client, server_config().unwrap().config).is_err());
    }

    #[test]
    fn wrong_application_protocol_is_refused() {
        let mut client = client_config().unwrap().config;
        client.alpn_protocols = vec![b"h3".to_vec()];
        assert!(connect(client, server_config().unwrap().config).is_err());
    }

    /// Shows certificate A but signs with key B, as somebody copying a certificate would.
    fn mismatched_key() -> Arc<SingleCertAndKey> {
        let (cert, _) = fresh_certificate().unwrap();
        let (_, other_key) = fresh_certificate().unwrap();
        let signer = ring_provider::sign::any_supported_type(&other_key).unwrap();
        Arc::new(SingleCertAndKey::from(CertifiedKey::new(
            vec![cert],
            signer,
        )))
    }

    #[test]
    fn stolen_certificate_without_its_key_is_refused() {
        let mut client = client_config().unwrap().config;
        client.client_auth_cert_resolver = mismatched_key();
        assert!(connect(client, server_config().unwrap().config).is_err());

        let mut server = server_config().unwrap().config;
        server.cert_resolver = mismatched_key();
        assert!(connect(client_config().unwrap().config, server).is_err());
    }
}
