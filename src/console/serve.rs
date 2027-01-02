// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The HTTP server of the console.
//!
//! On a loopback address it may run without a token, and then answers only
//! requests addressed to this machine, so a web page elsewhere cannot reach it
//! by name. Any other address needs a token and TLS. The token is sent in a
//! header, never in a URL or a cookie, so another site cannot make a browser
//! send it.
//!
//! Approving is off unless approvers are named. It is the one `POST`, needs an
//! approver's own token on every address, loopback included, and a JSON body,
//! which a page of another origin cannot send here without a preflight that is
//! never answered.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{header, Method, Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;

use super::approve::{Desk, LARGEST_BODY};
use super::{asset, Console, Reply};
use crate::approval::{hashed, same, Approvers};
use crate::cluster::{Evidence, Exclusive};
use crate::mcp::Source;

/// A shorter token could be guessed.
pub const LEAST_TOKEN: usize = 32;

const CONNECTIONS: usize = 64;
/// Calls that read the cluster and Git at once.
const READS: usize = 2;
const LONGEST_READ: Duration = Duration::from_secs(120);
const LONGEST_CONNECTION: Duration = Duration::from_secs(300);

/// One call to `/api/...` that may be answered.
#[derive(Debug)]
pub struct Call {
    pub path: String,
    /// Whose approver token came with it.
    pub approver: Option<String>,
    /// Set for a `POST`, which only an approver can make.
    pub body: Option<Vec<u8>>,
}

/// Answers `/api/...`.
pub type Api =
    Arc<dyn Fn(Call) -> Pin<Box<dyn Future<Output = Reply> + Send>> + Send + Sync + 'static>;

/// The calls of a console, and of its approvals desk when it has one.
pub fn api<C, S, W>(console: Console<C, S>, desk: Option<Desk<W>>) -> Api
where
    C: Evidence + 'static,
    S: Source + Send + Sync + 'static,
    W: Exclusive + 'static,
{
    let shared = Arc::new((console, desk));
    Arc::new(move |call: Call| {
        let shared = shared.clone();
        Box::pin(async move {
            let (console, desk) = &*shared;
            if let Some(desk) = desk {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let approver = call.approver.as_deref();
                let found = desk.api(&call.path, approver, call.body.as_deref(), now);
                if let Some(reply) = found.await {
                    return reply;
                }
            }
            if call.body.is_some() {
                return Reply::error(405, "Nothing can be sent there.");
            }
            console.api(&call.path).await
        })
    })
}

pub struct Settings {
    pub listen: SocketAddr,
    pub token: Option<String>,
    /// Certificate chain and private key, PEM.
    pub tls: Option<(PathBuf, PathBuf)>,
    /// Who may approve. `None` leaves the console read only.
    pub approvers: Option<Approvers>,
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
        if let (Some(approvers), Some(token)) = (&self.approvers, &self.token) {
            if approvers.uses(token) {
                return Err("the view token must not be an approver's token");
            }
        }
        Ok(())
    }
}

struct Shared {
    /// Hash of the token, so that comparing takes the same time for any guess.
    token: Option<[u8; 32]>,
    approvers: Option<Approvers>,
    api: Api,
    reads: Semaphore,
}

/// Who a request comes from, by its `Authorization` header. `Err` is the
/// answer to one that may not be made.
fn identify(
    view: Option<[u8; 32]>,
    approvers: Option<&Approvers>,
    authorization: Option<&str>,
    writes: bool,
) -> Result<Option<String>, Reply> {
    let given = authorization.and_then(|v| v.strip_prefix("Bearer "));
    let approver = given
        .and_then(|t| approvers?.identify(t))
        .map(str::to_string);
    // The view token never approves, and neither does being on this machine.
    if writes && approver.is_none() {
        return Err(Reply::error(401, "Enter an approver token."));
    }
    if approver.is_none() {
        if let Some(expected) = view {
            if !given.is_some_and(|t| same(&hashed(t), &expected)) {
                return Err(Reply::error(401, "Enter the access token."));
            }
        }
    }
    Ok(approver)
}

fn local_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name,
        _ => host,
    };
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
}

async fn answer(shared: &Shared, request: Request<Incoming>) -> Reply {
    let writes = request.method() == Method::POST && shared.approvers.is_some();
    if !writes && request.method() != Method::GET && request.method() != Method::HEAD {
        return Reply::error(405, "This console only reads.");
    }
    let header = |name| request.headers().get(name).and_then(|v| v.to_str().ok());
    if shared.token.is_none() && !header(header::HOST).is_some_and(local_host) {
        return Reply::error(403, "Open the console by a loopback address.");
    }
    let path = request.uri().path().to_string();
    if !writes {
        if let Some(reply) = asset(&path) {
            return reply;
        }
    }
    if !path.starts_with("/api/") {
        return Reply::error(404, "Not found.");
    }
    let approver = match identify(
        shared.token,
        shared.approvers.as_ref(),
        header(header::AUTHORIZATION),
        writes,
    ) {
        Ok(approver) => approver,
        Err(reply) => return reply,
    };
    if writes && header(header::CONTENT_TYPE) != Some("application/json") {
        return Reply::error(415, "Send JSON.");
    }
    let body = if writes {
        let read = Limited::new(request.into_body(), LARGEST_BODY).collect();
        match tokio::time::timeout(Duration::from_secs(10), read).await {
            Ok(Ok(body)) => Some(body.to_bytes().to_vec()),
            _ => return Reply::error(413, "The request could not be read."),
        }
    } else {
        None
    };
    let Ok(_permit) = shared.reads.acquire().await else {
        return Reply::error(503, "Shutting down.");
    };
    let call = Call {
        path,
        approver,
        body,
    };
    match tokio::time::timeout(LONGEST_READ, (shared.api)(call)).await {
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
            let reply = answer(&shared, request).await;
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
        token: settings.token.map(|t| hashed(&t)),
        approvers: settings.approvers,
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
            approvers: None,
        }
    }

    const APPROVER: &str = "approver-approver-approver-approver";
    const VIEWER: &str = "viewer-viewer-viewer-viewer-viewer!";

    fn approvers() -> Approvers {
        let hash: String = hashed(APPROVER)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Approvers::parse(&format!(
            r#"{{"approvers": [{{"name": "alice", "tokenSha256": "{hash}"}}]}}"#
        ))
        .unwrap()
    }

    #[test]
    fn only_an_approver_token_can_write() {
        let bearer = |t: &str| format!("Bearer {t}");
        let list = approvers();
        for view in [None, Some(hashed(VIEWER))] {
            for given in [None, Some(bearer(VIEWER)), Some(APPROVER.to_string())] {
                let refused = identify(view, Some(&list), given.as_deref(), true);
                assert_eq!(refused.unwrap_err().status, 401, "{view:?} {given:?}");
            }
            let found = identify(view, Some(&list), Some(&bearer(APPROVER)), true);
            assert_eq!(found, Ok(Some("alice".into())));
        }
        let none = identify(None, None, Some(&bearer(APPROVER)), true);
        assert!(none.is_err());
    }

    #[test]
    fn reading_takes_the_view_token_or_an_approvers() {
        let list = approvers();
        let view = Some(hashed(VIEWER));
        let read = |given: &str| identify(view, Some(&list), Some(given), false);
        assert_eq!(read(&format!("Bearer {VIEWER}")), Ok(None));
        assert_eq!(
            read(&format!("Bearer {APPROVER}")),
            Ok(Some("alice".into()))
        );
        assert!(read("Bearer nonsense").is_err());
        assert!(identify(view, Some(&list), None, false).is_err());
        assert_eq!(identify(None, Some(&list), None, false), Ok(None));
    }

    #[test]
    fn the_view_token_is_not_an_approvers() {
        let mut shared = settings("127.0.0.1:1", Some(APPROVER), false);
        shared.approvers = Some(approvers());
        assert!(shared.check().is_err());
        shared.token = Some(VIEWER.into());
        assert!(shared.check().is_ok());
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

    /// Real requests over a socket: who reaches the handler, and with what.
    #[tokio::test]
    async fn over_the_wire_only_an_approver_can_post() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;

        type Seen = Vec<(Option<String>, Option<Vec<u8>>)>;
        let seen: Arc<std::sync::Mutex<Seen>> = Arc::default();
        let log = seen.clone();
        let api: Api = Arc::new(move |call: Call| {
            log.lock().unwrap().push((call.approver, call.body));
            Box::pin(async { Reply::error(202, "") })
        });
        let mut settings = settings("127.0.0.1:0", Some(VIEWER), false);
        settings.approvers = Some(approvers());
        let (ready, bound) = tokio::sync::oneshot::channel();
        tokio::spawn(serve(settings, api, move |at| {
            let _ = ready.send(at);
        }));
        let at = bound.await.unwrap();
        let send = |method: &'static str,
                    token: &'static str,
                    extra: &'static str,
                    body: String| async move {
            let mut stream = TcpStream::connect(at).await.unwrap();
            let request = format!(
                "{method} /api/approvals/shop HTTP/1.1\r\nHost: localhost\r\n\
                 Authorization: Bearer {token}\r\n{extra}Connection: close\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut answer = Vec::new();
            let _ = stream.read_to_end(&mut answer).await;
            String::from_utf8_lossy(&answer)
                .split(' ')
                .nth(1)
                .unwrap_or("")
                .to_string()
        };
        const JSON: &str = "Content-Type: application/json\r\n";
        assert_eq!(send("POST", VIEWER, JSON, "{}".into()).await, "401");
        assert_eq!(send("POST", APPROVER, "", "{}".into()).await, "415");
        let large = "x".repeat(LARGEST_BODY + 1);
        assert_eq!(send("POST", APPROVER, JSON, large).await, "413");
        assert_eq!(send("PUT", APPROVER, JSON, "{}".into()).await, "405");
        assert!(seen.lock().unwrap().is_empty());

        assert_eq!(send("POST", APPROVER, JSON, "{}".into()).await, "202");
        assert_eq!(send("GET", VIEWER, "", String::new()).await, "202");
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], (Some("alice".into()), Some(b"{}".to_vec())));
        assert_eq!(seen[1], (None, None));
    }
}
