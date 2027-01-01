// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The HTTP server of the console.
//!
//! On a loopback address it may run without a token, and then answers only
//! requests addressed to this machine, so a web page elsewhere cannot reach it
//! by name. Any other address needs a token and TLS. The token is sent in a
//! header, never in a URL or a cookie, so another site cannot make a browser
//! send it.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{header, Method, Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;

use super::{asset, Reply};

/// A shorter token could be guessed.
pub const LEAST_TOKEN: usize = 32;

const CONNECTIONS: usize = 64;
/// Calls that read the cluster and Git at once.
const READS: usize = 2;
const LONGEST_READ: Duration = Duration::from_secs(120);
const LONGEST_CONNECTION: Duration = Duration::from_secs(300);

/// Answers `/api/...`.
pub type Api =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Reply> + Send>> + Send + Sync + 'static>;

pub struct Settings {
    pub listen: SocketAddr,
    pub token: Option<String>,
    /// Certificate chain and private key, PEM.
    pub tls: Option<(PathBuf, PathBuf)>,
}

impl Settings {
    /// Why these settings would not be safe.
    pub fn check(&self) -> Result<(), &'static str> {
        if self.token.as_ref().is_some_and(|t| t.len() < LEAST_TOKEN) {
            return Err("the token needs at least 32 characters");
        }
        if !self.listen.ip().is_loopback() && (self.token.is_none() || self.tls.is_none()) {
            return Err("an address other than loopback needs a token and TLS");
        }
        Ok(())
    }
}

struct Shared {
    /// Hash of the token, so that comparing takes the same time for any guess.
    token: Option<[u8; 32]>,
    api: Api,
    reads: Semaphore,
}

fn local_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name,
        _ => host,
    };
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
}

async fn answer(shared: &Shared, request: &Request<Incoming>) -> Reply {
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return Reply::error(405, "This console only reads.");
    }
    let header = |name| request.headers().get(name).and_then(|v| v.to_str().ok());
    if shared.token.is_none() && !header(header::HOST).is_some_and(local_host) {
        return Reply::error(403, "Open the console by a loopback address.");
    }
    let path = request.uri().path();
    if let Some(reply) = asset(path) {
        return reply;
    }
    if !path.starts_with("/api/") {
        return Reply::error(404, "Not found.");
    }
    if let Some(expected) = shared.token {
        let given = header(header::AUTHORIZATION).and_then(|v| v.strip_prefix("Bearer "));
        let given = given.map(|t| <[u8; 32]>::from(Sha256::digest(t.as_bytes())));
        if given != Some(expected) {
            return Reply::error(401, "Enter the access token.");
        }
    }
    let Ok(_permit) = shared.reads.acquire().await else {
        return Reply::error(503, "Shutting down.");
    };
    match tokio::time::timeout(LONGEST_READ, (shared.api)(path.to_string())).await {
        Ok(reply) => reply,
        Err(_) => Reply::error(504, "Reading took too long."),
    }
}

fn response(reply: Reply) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(reply.body)));
    *response.status_mut() =
        hyper::StatusCode::from_u16(reply.status).unwrap_or(hyper::StatusCode::OK);
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, reply.content_type),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    ] {
        headers.insert(name, header::HeaderValue::from_static(value));
    }
    response
}

async fn connection<T>(shared: Arc<Shared>, stream: T)
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |request| {
        let shared = shared.clone();
        async move {
            let reply = answer(&shared, &request).await;
            Ok::<_, Infallible>(response(reply))
        }
    });
    let served = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10))
        .serve_connection(TokioIo::new(stream), service);
    // A client that goes away or sends nonsense is not the server's failure.
    let _ = tokio::time::timeout(LONGEST_CONNECTION, served).await;
}

// `ring` is what the Kubernetes client already uses. rustls marks it deprecated
// because it has no post-quantum key exchange.
#[allow(deprecated)]
fn acceptor(cert: &PathBuf, key: &PathBuf) -> Result<TlsAcceptor, String> {
    let chain = CertificateDer::pem_file_iter(cert)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|e| format!("the certificate: {e}"))?;
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("the private key: {e}"))?;
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|b| b.with_no_client_auth().with_single_cert(chain, key))
        .map_err(|e| format!("TLS: {e}"))?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Serves until the process ends. `ready` is told the address bound.
pub async fn serve(
    settings: Settings,
    api: Api,
    ready: impl FnOnce(SocketAddr),
) -> Result<(), String> {
    settings.check()?;
    let tls = settings
        .tls
        .as_ref()
        .map(|(cert, key)| acceptor(cert, key))
        .transpose()?;
    let shared = Arc::new(Shared {
        token: settings
            .token
            .map(|t| <[u8; 32]>::from(Sha256::digest(t.as_bytes()))),
        api,
        reads: Semaphore::new(READS),
    });
    let listener = TcpListener::bind(settings.listen)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", settings.listen))?;
    ready(listener.local_addr().map_err(|e| e.to_string())?);
    let open = Arc::new(Semaphore::new(CONNECTIONS));
    loop {
        let permit = open
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| e.to_string())?;
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let (shared, tls) = (shared.clone(), tls.clone());
        tokio::spawn(async move {
            let _permit = permit;
            match tls {
                Some(tls) => {
                    let handshake =
                        tokio::time::timeout(Duration::from_secs(10), tls.accept(stream));
                    if let Ok(Ok(stream)) = handshake.await {
                        connection(shared, stream).await;
                    }
                }
                None => connection(shared, stream).await,
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(listen: &str, token: Option<&str>, tls: bool) -> Settings {
        Settings {
            listen: listen.parse().unwrap(),
            token: token.map(str::to_string),
            tls: tls.then(|| ("c".into(), "k".into())),
        }
    }

    #[test]
    fn a_public_address_needs_a_token_and_tls() {
        let long = "t".repeat(LEAST_TOKEN);
        assert!(settings("127.0.0.1:1", None, false).check().is_ok());
        assert!(settings("127.0.0.1:1", Some("short"), false)
            .check()
            .is_err());
        assert!(settings("0.0.0.0:1", None, true).check().is_err());
        assert!(settings("0.0.0.0:1", Some(&long), false).check().is_err());
        assert!(settings("0.0.0.0:1", Some(&long), true).check().is_ok());
    }

    #[test]
    fn only_loopback_names_are_local() {
        for host in ["localhost:8090", "127.0.0.1", "[::1]:8090", "[::1]"] {
            assert!(local_host(host), "{host}");
        }
        for host in ["evil.example", "localhost.evil.example:80", "10.0.0.1"] {
            assert!(!local_host(host), "{host}");
        }
    }
}
