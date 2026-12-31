use std::io::{Cursor, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use rustbridge::core::afc::{AfcClient, AFC_HEADER_LEN, AFC_MAGIC, AFC_OP_DATA};
use rustbridge::core::error::RustBridgeError;
use rustbridge::core::tls::{parse_client_cert, parse_client_key, wrap_tls, AnyStream};
use rustbridge::core::transport::BoxedStream;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    DigitallySignedStruct, DistinguishedName, Error as TlsError, ServerConfig, ServerConnection,
    SignatureScheme, StreamOwned,
};

// Disposable self-signed ECDSA P-256 test-only fixture (not a production key).
const TEST_CERT_PEM: &[u8] = b"\
-----BEGIN CERTIFICATE-----\n\
MIIBijCCAS+gAwIBAgIUCVCRw0O6ZyGCnvD5/VFIM77aKkAwCgYIKoZIzj0EAwIw\n\
GTEXMBUGA1UEAwwOUnVzdEJyaWRnZVRlc3QwIBcNMjYxMjMxMTQ0MzAyWhgPMjEy\n\
NjEyMDcxNDQzMDJaMBkxFzAVBgNVBAMMDlJ1c3RCcmlkZ2VUZXN0MFkwEwYHKoZI\n\
zj0CAQYIKoZIzj0DAQcDQgAE7LdTIZ8tmZ7+zf+iVbU5PkJrmeBd88SgdVeYC/z5\n\
fXqFer3DDa5cA1skYyxc9mPYStd+iqgbXPA5gNnkbtlVSqNTMFEwHQYDVR0OBBYE\n\
FBTtdrb2sOHsAp+LzYSr/0dPyMcOMB8GA1UdIwQYMBaAFBTtdrb2sOHsAp+LzYSr\n\
/0dPyMcOMA8GA1UdEwEB/wQFMAMBAf8wCgYIKoZIzj0EAwIDSQAwRgIhAJFW21Z9\n\
0dGM2idiFWQuXR8wQcVE3fQQcO0ystREeClaAiEAx2yiXURzb9Pm2lUrJnGw+YGk\n\
WJzsgTn+29oXZ5EBfV0=\n\
-----END CERTIFICATE-----\n";

const TEST_KEY_PEM: &[u8] = b"\
-----BEGIN PRIVATE KEY-----\n\
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgtyBy4i7BxYUQ6DJs\n\
JOhTj0o4KGrIeuOka22kR5my77mhRANCAATst1Mhny2Znv7N/6JVtTk+QmuZ4F3z\n\
xKB1V5gL/Pl9eoV6vcMNrlwDWyRjLFz2Y9hK136KqBtc8DmA2eRu2VVK\n\
-----END PRIVATE KEY-----\n";

#[derive(Debug)]
struct ExactClientCertVerifier {
    expected_der: Vec<u8>,
    saw_client_cert: Arc<AtomicBool>,
}

impl ClientCertVerifier for ExactClientCertVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        if end_entity.as_ref() == self.expected_der.as_slice() {
            self.saw_client_cert.store(true, Ordering::SeqCst);
            Ok(ClientCertVerified::assertion())
        } else {
            Err(TlsError::General("unexpected client cert".to_string()))
        }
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
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::ED25519,
        ]
    }
}

#[test]
fn mutual_tls12_handshake_omits_sni_and_transports_afc_packets() {
    let cert_der = parse_client_cert(TEST_CERT_PEM).unwrap();
    let key_der = parse_client_key(TEST_KEY_PEM).unwrap();
    let saw_client_cert = Arc::new(AtomicBool::new(false));
    let saw_no_sni = Arc::new(AtomicBool::new(false));

    let verifier = Arc::new(ExactClientCertVerifier {
        expected_der: cert_der.as_ref().to_vec(),
        saw_client_cert: Arc::clone(&saw_client_cert),
    });

    let server_cfg =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![cert_der], key_der)
            .unwrap();

    let (client_sock, server_sock) = UnixStream::pair().unwrap();
    let sni_flag = Arc::clone(&saw_no_sni);

    let server_thread = thread::spawn(move || {
        let conn = ServerConnection::new(Arc::new(server_cfg)).unwrap();
        let mut tls = StreamOwned::new(conn, server_sock);

        // Read one AFC READ_DIR request over TLS 1.2
        let mut hdr = [0u8; AFC_HEADER_LEN];
        tls.read_exact(&mut hdr).unwrap();
        // iOS lockdownd rejects TLS SNI; confirm client omitted SNI extension
        sni_flag.store(tls.conn.server_name().is_none(), Ordering::SeqCst);

        let mut cur = Cursor::new(&hdr);
        let mut magic = [0u8; 8];
        cur.read_exact(&mut magic).unwrap();
        assert_eq!(&magic, AFC_MAGIC);
        let _entire = cur.read_u64::<LittleEndian>().unwrap();
        let this_len = cur.read_u64::<LittleEndian>().unwrap();
        let pkt_num = cur.read_u64::<LittleEndian>().unwrap();
        let mut path_buf = vec![0u8; (this_len - 40) as usize];
        tls.read_exact(&mut path_buf).unwrap();

        // Respond with an AFC_OP_DATA listing
        let payload = b".\0..\0IMG_TLS.HEIC\0";
        let mut resp = Vec::with_capacity(AFC_HEADER_LEN + payload.len());
        resp.write_all(AFC_MAGIC).unwrap();
        resp.write_u64::<LittleEndian>((AFC_HEADER_LEN + payload.len()) as u64)
            .unwrap();
        resp.write_u64::<LittleEndian>(AFC_HEADER_LEN as u64)
            .unwrap();
        resp.write_u64::<LittleEndian>(pkt_num).unwrap();
        resp.write_u64::<LittleEndian>(AFC_OP_DATA).unwrap();
        resp.write_all(payload).unwrap();
        tls.write_all(&resp).unwrap();
        tls.flush().unwrap();
    });

    let tls_stream = wrap_tls(BoxedStream::new(client_sock), TEST_CERT_PEM, TEST_KEY_PEM).unwrap();
    let mut afc = AfcClient::new(AnyStream::Tls(tls_stream));
    let entries = afc.read_directory("/DCIM").unwrap();
    assert_eq!(entries, vec!["IMG_TLS.HEIC".to_string()]);

    server_thread.join().unwrap();
    assert!(
        saw_client_cert.load(Ordering::SeqCst),
        "client must present mutual-auth HostCertificate"
    );
    assert!(
        saw_no_sni.load(Ordering::SeqCst),
        "client must omit SNI for iOS lockdownd compatibility"
    );
}

#[test]
fn tls_handshake_abrupt_eof_returns_device_disconnected() {
    let (client_sock, server_sock) = UnixStream::pair().unwrap();
    // Simulate immediate cable unplug during TLS handshake
    drop(server_sock);

    let err = wrap_tls(BoxedStream::new(client_sock), TEST_CERT_PEM, TEST_KEY_PEM)
        .err()
        .expect("handshake should fail when peer closes immediately");
    assert!(
        matches!(err, RustBridgeError::DeviceDisconnected { .. }),
        "expected DeviceDisconnected, got {err:?}"
    );
}
