//! TLS 1.3 configuration with mutual certificate authentication and fingerprint pinning.
//!
//! Peers use self-signed certificates, so chain validation is replaced by two checks.
//! First, rustls verifies the handshake signature, which proves that the peer holds
//! the certificate's private key. Second, the application compares the certificate
//! fingerprint ([`DeviceId`]) with the trusted-device store. Unknown devices may connect
//! only to pair. Pairing uses a short authentication string derived from a TLS exporter,
//! so a man in the middle shows different codes on the two screens.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use tokio::net::TcpStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::identity::{DeviceId, Identity};
use crate::proto::ALPN;

/// Largest peer certificate accepted (defence against resource exhaustion).
const MAX_CERT_LEN: usize = 16 * 1024;
const EXPORTER_LABEL: &[u8] = b"EXPORTER-tshare-pairing-v1";

pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[derive(Debug)]
struct PinningVerifier {
    provider: Arc<CryptoProvider>,
}

impl PinningVerifier {
    fn check_cert(&self, c: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        if c.len() > MAX_CERT_LEN || c.is_empty() {
            return Err(rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding));
        }
        Ok(())
    }
}

impl ServerCertVerifier for PinningVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.check_cert(end_entity)?;
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

impl ClientCertVerifier for PinningVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }
    fn client_auth_mandatory(&self) -> bool {
        true
    }
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.check_cert(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Client and server TLS contexts for one local identity.
#[derive(Clone)]
pub struct TlsContext {
    pub connector: TlsConnector,
    pub acceptor: TlsAcceptor,
}

impl TlsContext {
    pub fn new(ident: &Identity) -> Result<TlsContext, rustls::Error> {
        let prov = provider();
        let verifier = Arc::new(PinningVerifier { provider: prov.clone() });

        let mut client = rustls::ClientConfig::builder_with_provider(prov.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(verifier.clone())
            .with_client_auth_cert(vec![ident.cert.clone()], ident.private_key())?;
        client.alpn_protocols = vec![ALPN.to_vec()];
        client.resumption = rustls::client::Resumption::disabled();

        let mut server = rustls::ServerConfig::builder_with_provider(prov)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![ident.cert.clone()], ident.private_key())?;
        server.alpn_protocols = vec![ALPN.to_vec()];
        server.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        server.send_tls13_tickets = 0;

        Ok(TlsContext { connector: TlsConnector::from(Arc::new(client)), acceptor: TlsAcceptor::from(Arc::new(server)) })
    }
}

pub type ClientTls = tokio_rustls::client::TlsStream<TcpStream>;
pub type ServerTls = tokio_rustls::server::TlsStream<TcpStream>;

/// Either side of an established TLS connection.
pub enum TlsStream {
    Client(Box<ClientTls>),
    Server(Box<ServerTls>),
}

impl TlsStream {
    fn common(&self) -> &rustls::CommonState {
        match self {
            TlsStream::Client(s) => s.get_ref().1,
            TlsStream::Server(s) => s.get_ref().1,
        }
    }
    /// Device ID of the remote certificate.
    pub fn peer_id(&self) -> Option<DeviceId> {
        self.common().peer_certificates().and_then(|c| c.first()).map(|c| DeviceId::of_cert(c))
    }
    pub fn alpn_ok(&self) -> bool {
        self.common().alpn_protocol() == Some(ALPN)
    }
    pub fn tcp(&self) -> &TcpStream {
        match self {
            TlsStream::Client(s) => s.get_ref().0,
            TlsStream::Server(s) => s.get_ref().0,
        }
    }
    /// Six-digit pairing code bound to this TLS session and both device IDs.
    pub fn pairing_code(&self, local: DeviceId) -> Option<String> {
        let peer = self.peer_id()?;
        let mut ekm = [0u8; 32];
        match self {
            TlsStream::Client(s) => s.get_ref().1.export_keying_material(&mut ekm, EXPORTER_LABEL, None).ok()?,
            TlsStream::Server(s) => s.get_ref().1.export_keying_material(&mut ekm, EXPORTER_LABEL, None).ok()?,
        };
        Some(sas_from(&ekm, local, peer))
    }
}

pub fn sas_from(ekm: &[u8; 32], a: DeviceId, b: DeviceId) -> String {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let mut h = blake3::Hasher::new_derive_key("thunder-share pairing SAS v1");
    h.update(ekm);
    h.update(&lo.0);
    h.update(&hi.0);
    let out = h.finalize();
    let v = u32::from_le_bytes(out.as_bytes()[..4].try_into().unwrap()) % 1_000_000;
    format!("{:03} {:03}", v / 1000, v % 1000)
}

impl tokio::io::AsyncRead for TlsStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            TlsStream::Client(s) => std::pin::Pin::new(s.as_mut()).poll_read(cx, buf),
            TlsStream::Server(s) => std::pin::Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl tokio::io::AsyncWrite for TlsStream {
    fn poll_write(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            TlsStream::Client(s) => std::pin::Pin::new(s.as_mut()).poll_write(cx, buf),
            TlsStream::Server(s) => std::pin::Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            TlsStream::Client(s) => std::pin::Pin::new(s.as_mut()).poll_flush(cx),
            TlsStream::Server(s) => std::pin::Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            TlsStream::Client(s) => std::pin::Pin::new(s.as_mut()).poll_shutdown(cx),
            TlsStream::Server(s) => std::pin::Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
    fn poll_write_vectored(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            TlsStream::Client(s) => std::pin::Pin::new(s.as_mut()).poll_write_vectored(cx, bufs),
            TlsStream::Server(s) => std::pin::Pin::new(s.as_mut()).poll_write_vectored(cx, bufs),
        }
    }
    fn is_write_vectored(&self) -> bool {
        true
    }
}

pub fn server_name() -> ServerName<'static> {
    ServerName::try_from("tshare.invalid").expect("static name")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn mutual_auth_and_sas() {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let ca = TlsContext::new(&a).unwrap();
        let cb = TlsContext::new(&b).unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let mut t = TlsStream::Server(Box::new(cb.acceptor.accept(s).await.unwrap()));
            let mut buf = [0u8; 4];
            t.read_exact(&mut buf).await.unwrap();
            t.write_all(&buf).await.unwrap();
            t.flush().await.unwrap();
            (t.peer_id().unwrap(), t.pairing_code(b.id).unwrap(), t.alpn_ok())
        });
        let s = TcpStream::connect(addr).await.unwrap();
        let mut t = TlsStream::Client(Box::new(ca.connector.connect(server_name(), s).await.unwrap()));
        t.write_all(b"ping").await.unwrap();
        t.flush().await.unwrap();
        let mut buf = [0u8; 4];
        t.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");
        let (seen_by_server, code_b, alpn) = srv.await.unwrap();
        assert!(alpn && t.alpn_ok());
        assert_eq!(seen_by_server, a.id);
        assert_eq!(t.peer_id().unwrap(), b.id);
        assert_eq!(t.pairing_code(a.id).unwrap(), code_b);
        assert_eq!(code_b.len(), 7);
    }

    #[test]
    fn sas_symmetric() {
        let a = DeviceId([1; 32]);
        let b = DeviceId([2; 32]);
        let e = [9u8; 32];
        assert_eq!(sas_from(&e, a, b), sas_from(&e, b, a));
        assert_ne!(sas_from(&e, a, b), sas_from(&[8u8; 32], a, b));
    }
}
