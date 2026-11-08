use std::sync::Arc;
use std::io::{self, Cursor, Read, Write};
use std::os::unix::net::UnixStream;
use rustls::client::danger::{ServerCertVerifier, ServerCertVerified, HandshakeSignatureValid};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, Error as TlsError, SignatureScheme, StreamOwned};

#[derive(Debug)]
struct NoServerVerification;

impl ServerCertVerifier for NoServerVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ED25519,
        ]
    }
}

pub type TlsStream = StreamOwned<ClientConnection, UnixStream>;

pub enum AnyStream {
    Plain(UnixStream),
    Tls(TlsStream),
}

impl Read for AnyStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for AnyStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

pub fn wrap_tls(
    stream: UnixStream,
    cert_data: &[u8],
    key_data: &[u8],
) -> io::Result<TlsStream> {
    // 1. Parse client certificate (supports PEM ASCII and raw DER)
    let cert = if cert_data.starts_with(b"-----BEGIN") {
        let mut reader = Cursor::new(cert_data);
        let parsed = rustls_pemfile::certs(&mut reader)
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "No certificate found in PEM data"))?
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("Failed to parse PEM certificate: {:?}", e)))?;
        parsed
    } else {
        CertificateDer::from(cert_data.to_vec())
    };

    // 2. Parse private key (supports PKCS#1, PKCS#8, and SEC1 in PEM or DER)
    let key = if key_data.starts_with(b"-----BEGIN") {
        let mut reader = Cursor::new(key_data);
        rustls_pemfile::private_key(&mut reader)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("Failed to parse PEM private key: {:?}", e)))?
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "No private key found in PEM data"))?
    } else {
        PrivateKeyDer::try_from(key_data.to_vec())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("Invalid private key: {:?}", e)))?
    };

    let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS12])
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("TLS version error: {:?}", e)))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoServerVerification))
        .with_client_auth_cert(vec![cert], key)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("Client cert error: {:?}", e)))?;

    // Use IP address so rustls does NOT send SNI extension (iOS lockdown rejects SNI)
    let server_name = ServerName::try_from("127.0.0.1".to_string())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("Invalid server name: {:?}", e)))?;

    let conn = ClientConnection::new(Arc::new(config), server_name)
        .map_err(|e| io::Error::new(io::ErrorKind::ConnectionAborted, format!("TLS connection failed: {:?}", e)))?;

    Ok(StreamOwned::new(conn, stream))
}
