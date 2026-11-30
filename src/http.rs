//! Shared HTTP client construction backed by [`bitefoundry_runtime::tls`].
//!
//! Every outbound client (Graph, OAuth, updater) starts from [`client_builder`] so they
//! all send the same user agent and trust the same roots: the bundled Mozilla set, the operating
//! system trust store, and any extra PEM CAs configured via `ONENOTE_EXTRA_CA_PEM` (file path
//! or inline `-----BEGIN CERTIFICATE-----` PEM), `SSL_CERT_FILE`, and `NODE_EXTRA_CA_CERTS`.
//!
//! There is deliberately no switch that turns certificate verification off.

use std::error::Error as StdError;

use anyhow::Result;
use bitefoundry_runtime::tls::{self, ExtraCaConfig};

pub(crate) const USER_AGENT: &str = concat!("onenote-cli/", env!("CARGO_PKG_VERSION"));

/// The project's own variable. A file or inline PEM supplied here must load, otherwise the client
/// is not built.
pub(crate) const EXTRA_CA_ENV: &str = "ONENOTE_EXTRA_CA_PEM";

pub(crate) fn extra_ca_config() -> ExtraCaConfig {
    ExtraCaConfig::new(EXTRA_CA_ENV).with_user_agent(USER_AGENT)
}

/// Starting point for every HTTP client in the crate. Callers add their own timeouts, pool,
/// redirect and retry settings.
pub(crate) fn client_builder() -> Result<reqwest::ClientBuilder> {
    tls::client_builder(&extra_ca_config())
}

/// Returns the recovery hint when `err` or anything in its `source()` chain says the server's
/// certificate chains to an issuer this client does not trust.
pub(crate) fn tls_hint(err: &(dyn StdError + 'static)) -> Option<String> {
    tls::is_unknown_issuer(err).then(|| tls::tls_trust_hint(EXTRA_CA_ENV))
}

/// [`tls_hint`] for an `anyhow` error, including its context layers.
pub(crate) fn tls_hint_for(err: &anyhow::Error) -> Option<String> {
    tls::is_unknown_issuer_anyhow(err).then(|| tls::tls_trust_hint(EXTRA_CA_ENV))
}

/// Wraps a transport failure in `message`, appending the recovery hint when it applies so that
/// callers printing only the top-level message still show it.
pub(crate) fn transport_error(err: reqwest::Error, message: impl Into<String>) -> anyhow::Error {
    let mut message = message.into();
    if let Some(hint) = tls_hint(&err) {
        message.push_str("\nhint: ");
        message.push_str(&hint);
    }
    anyhow::Error::new(err).context(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::sync::Arc;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    struct TestCa {
        cert: rcgen::Certificate,
        key: rcgen::KeyPair,
    }

    fn test_ca(common_name: &str) -> TestCa {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, common_name);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::DigitalSignature,
        ];
        let cert = params.self_signed(&key).unwrap();
        TestCa { cert, key }
    }

    fn write_file(dir: &tempfile::TempDir, name: &str, contents: &str) -> String {
        let path = dir.path().join(name);
        std::fs::write(&path, contents).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn single_pem_bundle_and_inline_pem_build_a_client() {
        let cfg = extra_ca_config();
        let dir = tempfile::tempdir().unwrap();
        let first = test_ca("onenote test CA 1").cert.pem();
        let second = test_ca("onenote test CA 2").cert.pem();
        let single = write_file(&dir, "single.pem", &first);
        let bundle = write_file(&dir, "bundle.pem", &format!("{first}\n{second}"));

        let (builder, reports) =
            tls::client_builder_with(&cfg, env(&[(EXTRA_CA_ENV, &single)])).unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].loaded_certs, 1);
        builder.build().unwrap();

        let (builder, reports) =
            tls::client_builder_with(&cfg, env(&[(EXTRA_CA_ENV, &bundle)])).unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].loaded_certs, 2);
        builder.build().unwrap();

        let (builder, reports) =
            tls::client_builder_with(&cfg, env(&[(EXTRA_CA_ENV, &first)])).unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].source, "inline PEM");
        assert_eq!(reports[0].loaded_certs, 1);
        builder.build().unwrap();
    }

    #[test]
    fn unusable_onenote_extra_ca_pem_is_an_error_naming_the_variable() {
        let cfg = extra_ca_config();
        let dir = tempfile::tempdir().unwrap();
        let missing = dir
            .path()
            .join("missing.pem")
            .to_string_lossy()
            .into_owned();
        let garbage = write_file(&dir, "garbage.pem", "this is not a certificate\n");
        let bad_der = write_file(
            &dir,
            "bad-der.pem",
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        );

        for path in [&missing, &garbage, &bad_der] {
            let err = tls::client_builder_with(&cfg, env(&[(EXTRA_CA_ENV, path)]))
                .unwrap_err()
                .to_string();
            assert!(err.contains(EXTRA_CA_ENV) && err.contains(path), "{err}");
        }
    }

    #[test]
    fn unusable_generic_ca_variables_warn_and_the_client_still_builds() {
        let cfg = extra_ca_config();
        let dir = tempfile::tempdir().unwrap();
        let garbage = write_file(&dir, "garbage.pem", "not a certificate");
        let bad_der = write_file(
            &dir,
            "bad-der.pem",
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        );
        let good = write_file(&dir, "good.pem", &test_ca("onenote test CA").cert.pem());

        let (builder, reports) = tls::client_builder_with(
            &cfg,
            env(&[
                (EXTRA_CA_ENV, &good),
                ("SSL_CERT_FILE", &garbage),
                ("NODE_EXTRA_CA_CERTS", &bad_der),
            ]),
        )
        .unwrap();
        builder.build().unwrap();

        assert_eq!(reports.len(), 3);
        assert_eq!(reports[0].loaded_certs, 1);
        assert!(reports[1].loaded_certs == 0 && !reports[1].warnings.is_empty());
        assert!(reports[2].loaded_certs == 0 && !reports[2].warnings.is_empty());
    }

    #[test]
    fn tls_hint_matches_unknown_issuer_chains_only() {
        let tls_err = rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
        let io = std::io::Error::new(std::io::ErrorKind::InvalidData, tls_err);
        let hint = tls_hint(&io).expect("unknown issuer gets hint");
        assert!(hint.starts_with(tls::TLS_UNTRUSTED_MARKER) && hint.contains(EXTRA_CA_ENV));

        let wrapped = anyhow::Error::new(io).context("Graph HTTP request failed (GET https://x)");
        assert!(tls_hint_for(&wrapped).is_some());

        let text_only =
            anyhow::anyhow!("error:0A000086:SSL routines::self-signed certificate in chain");
        assert!(tls_hint_for(&text_only).is_some());

        let refused = std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "No connection could be made because the target machine actively refused it.",
        );
        assert_eq!(tls_hint(&refused), None);
        assert_eq!(
            tls_hint_for(&anyhow::Error::new(refused).context("request failed")),
            None
        );

        let expired = std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(rustls::CertificateError::Expired),
        );
        assert_eq!(tls_hint(&expired), None);
    }

    /// Serves `ok` over TLS on 127.0.0.1 with a leaf certificate issued by `ca`.
    fn spawn_tls_server(ca: &TestCa) -> u16 {
        let leaf_key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let leaf = params.signed_by(&leaf_key, &ca.cert, &ca.key).unwrap();

        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into());
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone()], key)
        .unwrap();
        let config = Arc::new(config);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut tcp) = stream else { continue };
                let Ok(mut conn) = rustls::ServerConnection::new(config.clone()) else {
                    continue;
                };
                let mut tls = rustls::Stream::new(&mut conn, &mut tcp);
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                let complete = loop {
                    match tls.read(&mut buf) {
                        Ok(0) | Err(_) => break false,
                        Ok(n) => {
                            request.extend_from_slice(&buf[..n]);
                            if request.windows(4).any(|w| w == b"\r\n\r\n") {
                                break true;
                            }
                        }
                    }
                };
                if complete {
                    let _ = tls.write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                    );
                    tls.conn.send_close_notify();
                    let _ = tls.flush();
                }
            }
        });
        port
    }

    #[tokio::test]
    async fn private_ca_fails_with_the_hint_and_succeeds_with_onenote_extra_ca_pem() {
        let cfg = extra_ca_config();
        let ca = test_ca("onenote private test CA");
        let port = spawn_tls_server(&ca);
        let url = format!("https://127.0.0.1:{port}/");

        // Without the variable the private CA is unknown and the error carries the hint.
        let (untrusting_builder, _) = tls::client_builder_with(&cfg, env(&[])).unwrap();
        let untrusting = untrusting_builder.no_proxy().build().unwrap();
        let err = untrusting.get(&url).send().await.unwrap_err();
        assert!(tls_hint(&err).is_some(), "{err:?}");
        let wrapped = transport_error(err, "Graph HTTP request failed (GET /)");
        let top = wrapped.to_string();
        assert!(
            top.starts_with("Graph HTTP request failed (GET /)"),
            "{top}"
        );
        assert!(top.contains(EXTRA_CA_ENV), "{top}");
        assert!(tls_hint_for(&wrapped).is_some());

        // With the variable the same server is trusted.
        let dir = tempfile::tempdir().unwrap();
        let ca_file = write_file(&dir, "corp-root.pem", &ca.cert.pem());
        let (trusting_builder, _) =
            tls::client_builder_with(&cfg, env(&[(EXTRA_CA_ENV, &ca_file)])).unwrap();
        let trusting = trusting_builder.no_proxy().build().unwrap();
        let resp = trusting.get(&url).send().await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "ok");

        // A connection failure is not a certificate problem.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed.local_addr().unwrap().port();
        drop(closed);
        let err = trusting
            .get(format!("https://127.0.0.1:{closed_port}/"))
            .send()
            .await
            .unwrap_err();
        assert_eq!(tls_hint(&err), None, "{err:?}");
    }
}
