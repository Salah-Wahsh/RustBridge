use std::io::{self, Cursor, Read, Write};
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, Error as TlsError, SignatureScheme,
    StreamOwned,
};

use crate::core::error::{Result, RustBridgeError};
use crate::core::transport::BoxedStream;

/// Apple's `lockdownd` over USB presents a device-generated self-signed certificate
/// stored in the pairing record rather than a public CA chain. Mutual authentication
/// is enforced by presenting our paired `HostCertificate` + `HostPrivateKey` over
/// the local USB tunnel managed by `usbmuxd`.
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
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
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

pub type TlsStream = StreamOwned<ClientConnection, BoxedStream>;

pub enum AnyStream {
    Plain(BoxedStream),
    Tls(Box<TlsStream>),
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

pub fn parse_client_cert(cert_data: &[u8]) -> Result<CertificateDer<'static>> {
    if cert_data.is_empty() {
        return Err(RustBridgeError::Tls {
            detail: "Pairing record contains empty HostCertificate".to_string(),
        });
    }
    if cert_data.starts_with(b"-----BEGIN") {
        let mut reader = Cursor::new(cert_data);
        let parsed = rustls_pemfile::certs(&mut reader)
            .next()
            .ok_or_else(|| RustBridgeError::Tls {
                detail: "No certificate block found in PEM HostCertificate".to_string(),
            })?
            .map_err(|e| RustBridgeError::Tls {
                detail: format!("Failed to parse PEM HostCertificate: {e}"),
            })?;
        Ok(parsed)
    } else {
        Ok(CertificateDer::from(cert_data.to_vec()))
    }
}

pub fn parse_client_key(key_data: &[u8]) -> Result<PrivateKeyDer<'static>> {
    if key_data.is_empty() {
        return Err(RustBridgeError::Tls {
            detail: "Pairing record contains empty HostPrivateKey".to_string(),
        });
    }
    if key_data.starts_with(b"-----BEGIN") {
        let mut reader = Cursor::new(key_data);
        rustls_pemfile::private_key(&mut reader)
            .map_err(|e| RustBridgeError::Tls {
                detail: format!("Failed to parse PEM HostPrivateKey: {e}"),
            })?
            .ok_or_else(|| RustBridgeError::Tls {
                detail: "No private key block found in PEM HostPrivateKey".to_string(),
            })
    } else {
        PrivateKeyDer::try_from(key_data.to_vec()).map_err(|e| RustBridgeError::Tls {
            detail: format!("Invalid DER HostPrivateKey: {e}"),
        })
    }
}

pub fn wrap_tls(stream: BoxedStream, cert_data: &[u8], key_data: &[u8]) -> Result<Box<TlsStream>> {
    let cert = parse_client_cert(cert_data)?;
    let key = parse_client_key(key_data)?;

    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS12])
            .map_err(|e| RustBridgeError::Tls {
                detail: format!("TLS 1.2 configuration error: {e}"),
            })?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoServerVerification))
            .with_client_auth_cert(vec![cert], key)
            .map_err(|e| RustBridgeError::Tls {
                detail: format!("Invalid client pairing certificate/key pair: {e}"),
            })?;

    // Use an IP literal so rustls omits the SNI extension (iOS lockdownd rejects SNI).
    let server_name =
        ServerName::try_from("127.0.0.1".to_string()).map_err(|e| RustBridgeError::Tls {
            detail: format!("Invalid TLS server name: {e}"),
        })?;

    let conn =
        ClientConnection::new(Arc::new(config), server_name).map_err(|e| RustBridgeError::Tls {
            detail: format!("Failed to initialize TLS client connection: {e}"),
        })?;

    let mut tls = Box::new(StreamOwned::new(conn, stream));

    // Complete handshake immediately so trust/cert/disconnect errors surface right away.
    while tls.conn.is_handshaking() {
        tls.conn.complete_io(&mut tls.sock).map_err(|e| {
            if matches!(
                e.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::UnexpectedEof
            ) {
                RustBridgeError::DeviceDisconnected {
                    detail: format!("TLS handshake interrupted: {e}"),
                }
            } else {
                RustBridgeError::Tls {
                    detail: format!("TLS handshake failed: {e}"),
                }
            }
        })?;
    }

    Ok(tls)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_cert_or_key_returns_structured_error() {
        assert!(matches!(
            parse_client_cert(&[]),
            Err(RustBridgeError::Tls { .. })
        ));
        assert!(matches!(
            parse_client_key(&[]),
            Err(RustBridgeError::Tls { .. })
        ));
    }

    #[test]
    fn malformed_pem_returns_structured_error() {
        assert!(matches!(
            parse_client_cert(
                b"-----BEGIN CERTIFICATE-----\nnot-valid-base64!!!\n-----END CERTIFICATE-----\n"
            ),
            Err(RustBridgeError::Tls { .. })
        ));
        assert!(matches!(
            parse_client_key(
                b"-----BEGIN PRIVATE KEY-----\nnot-valid!!!\n-----END PRIVATE KEY-----\n"
            ),
            Err(RustBridgeError::Tls { .. })
        ));
    }
}
