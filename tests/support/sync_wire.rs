//! Inspect real request headers with a loopback TLS fixture and synthetic credentials.
use super::*;
use crate::sync::{control::Control, controlled_transport::Controlled, discovery};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const OK: &str = "200 OK";
const TOKEN: &str = "fixture-token";
const HOSTS: [&str; 4] = ["api.github.com", "github.com", "one.invalid", "two.invalid"];

/// Each connection handles one scripted response. Record headers rather than
/// inferring credential use from the final URL or HTTP status.
async fn fixture(
    replies: Vec<&'static str>,
    token: bool,
    mirrors: Vec<String>,
) -> (ReqwestTransport, tokio::task::JoinHandle<Vec<String>>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let chain = include_bytes!("../fixtures/junk-chain.pem");
    let key = include_bytes!("../fixtures/junk.key");
    let server = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            rustls_pemfile::certs(&mut &chain[..])
                .collect::<Result<_, _>>()
                .unwrap(),
            rustls_pemfile::private_key(&mut &key[..]).unwrap().unwrap(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let mut requests = vec![];
        for status in replies {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(acceptor.accept(tcp).await.unwrap());
            let mut request = String::new();
            loop {
                assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
                if request.ends_with("\r\n\r\n") {
                    break;
                }
            }
            requests.push(request);
            let response =
                format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]");
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        }
        requests
    });
    // The existing junk chain has no trusted issuer. Pin all fixture hosts
    // to this test listener, bypass system proxies and use no real token.
    let builder = || {
        HOSTS.into_iter().fold(
            reqwest::Client::builder()
                .no_proxy()
                .danger_accept_invalid_certs(true),
            |client, host| client.resolve(host, addr),
        )
    };
    let api = ReleaseApi::new(builder(), token.then(|| TOKEN.parse().unwrap())).unwrap();
    (
        ReqwestTransport {
            api,
            client: builder().user_agent(GITHUB_UA).build().unwrap(),
            mirrors,
        },
        task,
    )
}

async fn check(task: tokio::task::JoinHandle<Vec<String>>, authenticated: &[usize]) -> Vec<String> {
    let requests = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    for (i, raw) in requests.iter().enumerate() {
        let headers = raw.to_ascii_lowercase();
        assert!(headers.contains(&GITHUB_UA.to_ascii_lowercase()));
        if authenticated.contains(&i) {
            assert!(headers.contains(&format!("\r\nauthorization: bearer {TOKEN}\r\n")));
            assert_eq!(headers.matches(TOKEN).count(), 1);
        } else {
            assert!(!headers.contains(TOKEN));
            assert!(!headers.contains("authorization:"));
        }
    }
    requests
}

#[tokio::test]
async fn only_release_queries_authenticate_even_for_identical_urls() {
    let (inner, task) = fixture(vec![OK; 5], true, vec![]).await;
    let source = DataSource::parse(Some("custom/repo")).unwrap();
    let transport = Controlled {
        inner: &inner,
        control: Control::background(),
    };
    discovery::list_releases(&transport, &source, 5000)
        .await
        .unwrap();
    discovery::list_releases_paginated(&transport, &source, |_| false)
        .await
        .unwrap();
    transport
        .fetch_json(ReleaseList::new(&source, None).as_str(), 5000)
        .await
        .unwrap();
    transport
        .fetch_json(
            "https://github.com/custom/repo/releases/download/tag/manifest.json",
            5000,
        )
        .await
        .unwrap();
    let path = std::env::temp_dir().join(format!("prts-wire-{}", uuid::Uuid::new_v4()));
    let result = transport
        .download_limited("https://two.invalid/asset", &path, 5000, 2)
        .await;
    let _ = std::fs::remove_file(path);
    assert_eq!(result.unwrap().bytes, 2);
    let requests = check(task, &[0, 1]).await;
    assert!(requests[0].starts_with("GET /repos/custom/repo/releases?per_page=100 HTTP/"));
    assert!(requests[1].starts_with("GET /repos/custom/repo/releases?per_page=100&page=1 HTTP/"));
    transport.control.cancel(130);
    assert!(transport
        .fetch_releases(&source, None, 5000)
        .await
        .unwrap_err()
        .to_string()
        .contains("cancelled"));
}

#[tokio::test]
async fn anonymous_without_token() {
    let (transport, task) = fixture(vec![OK], false, vec![]).await;
    transport
        .fetch_releases(&DataSource::default(), None, 5000)
        .await
        .unwrap();
    check(task, &[]).await;
}

#[tokio::test]
async fn every_mirror_is_anonymous_including_mirror_404_and_api_shaped_urls() {
    let mirrors = vec![
        "https://one.invalid".into(),
        "https://api.github.com".into(),
    ];
    let (transport, task) = fixture(vec!["503 Down", "404 Missing", OK], true, mirrors).await;
    transport
        .fetch_releases(&DataSource::default(), Some(2), 5000)
        .await
        .unwrap();
    let requests = check(task, &[0]).await;
    for req in &requests[1..] {
        assert!(req.starts_with("GET /https://api.github.com/repos/3aKHP/arknights-data-pipeline/releases?per_page=100&page=2 "));
    }
}

#[tokio::test]
async fn direct_4xx_stops_before_mirrors() {
    let (transport, task) = fixture(
        vec!["401 Unauthorized", "404 Missing"],
        true,
        vec!["https://one.invalid".into()],
    )
    .await;
    let source = DataSource::default();
    let query = || transport.fetch_releases(&source, None, 5000);
    assert!(matches!(query().await, Err(TransportError::Http(401))));
    assert!(matches!(
        query().await,
        Err(TransportError::AssetNotFound(_))
    ));
    check(task, &[0, 1]).await;
}

#[tokio::test]
async fn redirects_never_reacquire_the_token() {
    let (transport, task) = fixture(
        vec![
            "301 Moved\r\nLocation: /renamed",
            "302 Found\r\nLocation: https://two.invalid/remote",
            "307 Redirect\r\nLocation: https://api.github.com/back",
            OK,
        ],
        true,
        vec![],
    )
    .await;
    transport
        .fetch_releases(&DataSource::default(), None, 5000)
        .await
        .unwrap();
    let requests = check(task, &[0]).await;
    assert!(requests[1].starts_with("GET /renamed "));
    assert!(requests[2].starts_with("GET /remote "));
    assert!(requests[3].starts_with("GET /back "));
}

#[tokio::test]
async fn unsafe_or_looping_redirects_fail_closed() {
    let mut replies = vec![
        "302 Found\r\nLocation: http://two.invalid/plain",
        "302 Found\r\nLocation: https://user@one.invalid/",
    ];
    replies.extend(["308 Loop\r\nLocation: /again"; 11]);
    let (transport, task) = fixture(replies, true, vec![]).await;
    for _ in 0..3 {
        let error = transport
            .fetch_releases(&DataSource::default(), None, 5000)
            .await
            .unwrap_err();
        assert!(!error.to_string().contains(TOKEN));
    }
    check(task, &[0, 1, 2]).await;
}

#[test]
fn github_token_never_appears_in_debug_output() {
    let token = TOKEN.parse::<GitHubToken>().unwrap();
    assert!(!format!("{token:?}").contains(TOKEN));
    for bad in ["second line\n", "hidden\rvalue", "a b", "abc\t", "Ⓐ"] {
        assert!(bad.parse::<GitHubToken>().is_err());
    }
}

#[tokio::test]
async fn tunnel_failure_falls_back_without_disclosing_the_api_token() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://user:pass@{}", listener.local_addr().unwrap());
    let network = crate::config::network::NetworkConfig::from_lookup(|key| {
        matches!(key, "HTTPS_PROXY" | "HTTP_PROXY").then(|| proxy.clone())
    });
    let transport = ReqwestTransport::with_network(
        vec!["http://one.invalid".into()],
        Some(TOKEN.parse().unwrap()),
        &network,
    )
    .unwrap();
    let task = tokio::spawn(async move {
        for (start, status) in [
            ("connect api.github.com:443 ", "502 Down"),
            ("get http://one.invalid/https://api.github.com/", OK),
        ] {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(tcp);
            let mut raw = String::new();
            while !raw.ends_with("\r\n\r\n") {
                assert_ne!(stream.read_line(&mut raw).await.unwrap(), 0);
            }
            let request = raw.to_ascii_lowercase();
            assert!(request.starts_with(start));
            assert!(request.contains("proxy-authorization: basic "));
            assert!(!request.contains(TOKEN));
            assert!(!request.contains("\r\nauthorization:"));
            let reply =
                format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]");
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let result = transport
        .fetch_releases(&DataSource::default(), None, 3000)
        .await;
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.unwrap(), serde_json::json!([]));
}
