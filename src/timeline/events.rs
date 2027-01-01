// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Events from a real API server. Only lists; needs `list` on `events` in each
//! namespace of the application.

use ::kube::api::ListParams;
use ::kube::core::Request;
use ::kube::Client;
use serde_json::Value;

use super::{EventSource, Listing};
use crate::cluster::ClusterError;

const PAGE: u32 = 500;
const MOST_PAGES: usize = 10;

pub struct KubeEvents(Client);

impl KubeEvents {
    pub fn new(client: Client) -> Self {
        Self(client)
    }
}

impl EventSource for KubeEvents {
    async fn events(&self, namespace: &str) -> Result<Listing, ClusterError> {
        // It becomes part of a URL path.
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if namespace.is_empty() || !namespace.bytes().all(plain) {
            return Err(ClusterError(format!("invalid namespace {namespace:?}")));
        }
        let url = format!("/api/v1/namespaces/{namespace}/events");
        let mut listing = Listing::default();
        let mut params = ListParams::default().limit(PAGE);
        for _ in 0..MOST_PAGES {
            let request = Request::new(&url)
                .list(&params)
                .map_err(|e| ClusterError(e.to_string()))?;
            // Parsed here: `Client::request` logs a body it cannot parse.
            let body = self
                .0
                .request_text(request)
                .await
                .map_err(|e| ClusterError(e.to_string()))?;
            let mut page: Value = serde_json::from_str(&body)
                .map_err(|_| ClusterError("the API server's response is not JSON".into()))?;
            if let Value::Array(items) = page["items"].take() {
                listing.events.extend(items);
            }
            match page["metadata"]["continue"].as_str() {
                Some(next) if !next.is_empty() => params.continue_token = Some(next.to_string()),
                _ => return Ok(listing),
            }
        }
        listing.truncated = true;
        Ok(listing)
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use http::{Request, Response};
    use serde_json::json;

    use super::*;

    fn client(answer: fn(&str) -> (u16, Value)) -> Client {
        let service = tower::service_fn(move |request: Request<::kube::client::Body>| async move {
            assert_eq!(request.method(), "GET");
            let (status, body) = answer(&request.uri().to_string());
            Ok::<_, Infallible>(
                Response::builder()
                    .status(status)
                    .body(::kube::client::Body::from(body.to_string().into_bytes()))
                    .unwrap(),
            )
        });
        Client::new(service, "default")
    }

    #[tokio::test]
    async fn reads_every_page_and_stops() {
        let events = KubeEvents::new(client(|uri| {
            assert!(uri.starts_with("/api/v1/namespaces/shop/events?"), "{uri}");
            let next = if uri.contains("continue=b") { "" } else { "b" };
            (200, json!({"items": [{}], "metadata": {"continue": next}}))
        }));
        let listing = events.events("shop").await.unwrap();
        assert_eq!((listing.events.len(), listing.truncated), (2, false));

        let endless = KubeEvents::new(client(|_| {
            (200, json!({"items": [{}], "metadata": {"continue": "b"}}))
        }));
        let listing = endless.events("shop").await.unwrap();
        assert_eq!(
            (listing.events.len(), listing.truncated),
            (MOST_PAGES, true)
        );
    }

    #[tokio::test]
    async fn reports_refusals_and_bad_names() {
        let events = KubeEvents::new(client(|_| {
            let status = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
                "message": "events is forbidden", "reason": "Forbidden", "code": 403});
            (403, status)
        }));
        let error = events.events("shop").await.unwrap_err();
        assert!(error.0.contains("forbidden"), "{error}");
        assert!(events.events("../x").await.is_err());
    }
}
