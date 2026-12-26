// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! TLS for FTP. Upstream checks no certificate at all; here one that the
//! system does not trust is shown to the user, as FileZilla does.

use std::{
    collections::HashSet,
    io,
    sync::{Arc, Mutex, OnceLock},
};

use sha2::{Digest as _, Sha256};
use suppaftp::tokio_rustls::rustls::{
    ClientConfig, DigitallySignedStruct, Error as TlsError, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, ring},
    pki_types::{CertificateDer, ServerName, UnixTime},
};

/// A certificate nobody vouches for.
#[derive(Clone, Debug)]
pub(crate) struct Untrusted {
    pub reason: String,
    pub fingerprint: String,
}

/// The slot the verifier leaves an [`Untrusted`] certificate in.
pub(crate) type Verdict = Arc<Mutex<Option<Untrusted>>>;

#[derive(Debug)]
struct Verifier {
    /// `None` without any system certificates.
    system: Option<Arc<WebPkiServerVerifier>>,
    provider: Arc<CryptoProvider>,
    /// Fingerprints the user accepted for this server.
    accepted: HashSet<String>,
    verdict: Verdict,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let fingerprint = fingerprint(end_entity);
        if self.accepted.contains(&fingerprint) {
            return Ok(ServerCertVerified::assertion());
        }
        let result = match &self.system {
            Some(system) => {
                system.verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
            }
            None => Err(TlsError::General("no system certificates found".into())),
        };
        if let Err(err) = &result {
            *self.verdict.lock().unwrap_or_else(|e| e.into_inner()) = Some(Untrusted {
                reason: err.to_string(),
                fingerprint,
            });
        }
        result
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        suppaftp::tokio_rustls::rustls::crypto::verify_tls12_signature(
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
    ) -> Result<HandshakeSignatureValid, TlsError> {
        suppaftp::tokio_rustls::rustls::crypto::verify_tls13_signature(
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

fn fingerprint(cert: &CertificateDer<'_>) -> String {
    Sha256::digest(cert.as_ref())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The client side of one FTP connection; its data connections resume the
/// control connection's session, which many servers insist on.
pub(crate) fn client_config(accepted: HashSet<String>) -> io::Result<(Arc<ClientConfig>, Verdict)> {
    static ROOTS: OnceLock<Arc<RootCertStore>> = OnceLock::new();
    let roots = ROOTS
        .get_or_init(|| {
            let mut roots = RootCertStore::empty();
            let found = rustls_native_certs::load_native_certs();
            for err in &found.errors {
                tracing::debug!("system certificates: {err}");
            }
            roots.add_parsable_certificates(found.certs);
            Arc::new(roots)
        })
        .clone();
    // Deprecated for its missing post-quantum key exchange; the successor
    // needs a C and assembler build on every platform.
    #[allow(deprecated)]
    let provider = Arc::new(ring::default_provider());
    let verdict = Verdict::default();
    let verifier = Verifier {
        system: WebPkiServerVerifier::builder_with_provider(roots, provider.clone())
            .build()
            .ok(),
        provider: provider.clone(),
        accepted,
        verdict: verdict.clone(),
    };
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok((Arc::new(config), verdict))
}
