//! An AI server with its own certificate authority.

use super::*;
use crate::models::Settings;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// An authority's certificate and a server certificate it issued for `name`.
fn issue(name: &str) -> (String, rustls::ServerConfig) {
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
    let mut ca = CertificateParams::new(Vec::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name = rcgen::DistinguishedName::new();
    ca.distinguished_name.push(DnType::CommonName, "Home CA");
    let ca_key = KeyPair::generate().unwrap();
    let pem = ca.self_signed(&ca_key).unwrap().pem();
    let key = KeyPair::generate().unwrap();
    let server = CertificateParams::new(vec![name.to_string()])
        .unwrap()
        .signed_by(&key, &Issuer::from_params(&ca, ca_key))
        .unwrap();
    let _ = rustls::crypto::ring::default_provider().install_default();
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![server.der().clone()],
            rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
        )
        .unwrap();
    (pem, config)
}

/// Serves a models list and a streamed answer on localhost.
async fn serve(config: rustls::ServerConfig) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "https://localhost:{}/v1",
        listener.local_addr().unwrap().port()
    );
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let Ok(mut tls) = acceptor.accept(tcp).await else {
                continue;
            };
            let mut request = [0u8; 4096];
            let n = tls.read(&mut request).await.unwrap_or(0);
            let body = if request[..n].starts_with(b"GET") {
                r#"{"data":[{"id":"home-model"}]}"#.to_string()
            } else {
                "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string()
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = tls.write_all(reply.as_bytes()).await;
            let _ = tls.shutdown().await;
        }
    });
    url
}

#[tokio::test]
async fn a_home_server_is_trusted_through_its_own_authority_only() {
    let (ca, config) = issue("localhost");
    let (other_ca, _) = issue("localhost");
    let url = serve(config).await;

    let models = list_models(&url, "", Some(&ca)).await.unwrap();
    assert_eq!(models, ["home-model"]);
    let mut heard = String::new();
    http_post_sse(&url, "", Some(&ca), &serde_json::json!({}), &mut |chunk| {
        heard.push_str(
            chunk["choices"][0]["delta"]["content"]
                .as_str()
                .unwrap_or(""),
        );
    })
    .await
    .unwrap();
    assert_eq!(heard, "hello");

    let refused = |e: CoreError| {
        matches!(e, CoreError::Tls(_))
            .then(|| e.to_string())
            .unwrap()
    };
    let e = refused(list_models(&url, "", None).await.unwrap_err());
    assert!(e.contains("add its certificate"), "{e}");
    refused(list_models(&url, "", Some(&other_ca)).await.unwrap_err());
    let posted = http_post_sse(&url, "", None, &serde_json::json!({}), &mut |_| {}).await;
    refused(posted.unwrap_err());

    // The right authority, but a certificate for another server.
    let (ca, config) = issue("elsewhere");
    let url = serve(config).await;
    let e = refused(list_models(&url, "", Some(&ca)).await.unwrap_err());
    assert!(e.contains("not valid for name"), "{e}");
}

#[test]
fn a_certificate_counts_for_its_server_only() {
    let (ca, _) = issue("hub");
    let read = crate::mail_tls::read_certificate(&format!("note\n{ca}")).unwrap();
    assert!(!read.certificate.contains("note"));
    assert_eq!(read.fingerprint.len(), 32 * 3 - 1);
    assert!(crate::mail_tls::read_certificate("nonsense").is_err());
    let mut s = Settings::default();
    s.ai_certificates.insert("hub".into(), read.clone());
    s.ai_certificates.insert("nas:8443".into(), read);
    for url in [
        "https://hub/llm/v1",
        " https://HUB:443/x ",
        "https://nas:8443/v1",
    ] {
        assert!(s.ai_certificate_for(url).is_some(), "{url}");
    }
    for url in [
        "http://hub/v1",
        "https://hub:8443/v1",
        "https://nas/v1",
        "https://hub.example.com/v1",
        "https://openrouter.ai/api/v1",
        "",
    ] {
        assert!(s.ai_certificate_for(url).is_none(), "{url}");
    }
}
