// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! [`Cluster`] on a real API server, through kube-rs.
//!
//! The caller builds the [`Client`], so credentials, TLS and timeouts are its
//! choice. Error messages from a Secret apply are scrubbed, but kube-rs itself
//! logs server responses at debug level: do not enable that in production.

use std::collections::HashMap;
use std::error::Error as _;
use std::sync::{Mutex, MutexGuard, PoisonError};

use ::kube::api::{
    DeleteParams, DynamicObject, ListParams, Patch, PatchParams, PostParams, Preconditions,
};
use ::kube::core::{ApiResource, GroupVersionKind, Request};
use ::kube::discovery::{self, Scope};
use ::kube::{Client, Resource};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;

use crate::cluster::{Cluster, ClusterError, Evidence, Exclusive, Inventory, Listing, Nodes};
use crate::object::ObjectRef;

/// The server-side apply field manager of this engine.
pub const FIELD_MANAGER: &str = "zyvor-dhruva";

const REDACTED: &str = "[redacted]";

#[derive(Clone)]
struct Kind {
    resource: ApiResource,
    namespaced: bool,
}

pub struct KubeCluster {
    client: Client,
    force: bool,
    kinds: Mutex<HashMap<(String, String), Kind>>,
}

impl KubeCluster {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            force: false,
            kinds: Mutex::default(),
        }
    }

    /// Takes over fields that other managers own instead of reporting a
    /// conflict. Only for a user who has seen the conflict and asked for it.
    pub fn force_conflicts(mut self) -> Self {
        self.force = true;
        self
    }

    fn kinds(&self) -> MutexGuard<'_, HashMap<(String, String), Kind>> {
        // Only whole entries are inserted, so a poisoned cache is still good.
        self.kinds.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The request builder for the collection `object` belongs to.
    async fn request(&self, object: &ObjectRef) -> Result<Request, ClusterError> {
        check_segment("name", &object.name)?;
        let kind = self.kind(object).await?;
        let namespace = object.namespace.as_str();
        let namespace = match (kind.namespaced, namespace.is_empty()) {
            (true, false) => {
                check_segment("namespace", namespace)?;
                Some(namespace)
            }
            (false, true) => None,
            (true, true) => return Err(ClusterError(format!("{object}: a namespace is required"))),
            (false, false) => {
                return Err(ClusterError(format!(
                    "{object}: {} is cluster-scoped and takes no namespace",
                    object.kind
                )))
            }
        };
        Ok(Request::new(DynamicObject::url_path(
            &kind.resource,
            namespace,
        )))
    }

    /// Discovery, remembered once it succeeds. A kind that is not found is
    /// asked for again, as its CRD may have been applied since.
    async fn kind(&self, object: &ObjectRef) -> Result<Kind, ClusterError> {
        let key = (object.api_version.clone(), object.kind.clone());
        if let Some(kind) = self.kinds().get(&key) {
            return Ok(kind.clone());
        }

        let (group, version) = object
            .api_version
            .rsplit_once('/')
            .unwrap_or(("", &object.api_version));
        // Both become part of a URL path.
        let plain = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                && !s.contains("..")
        };
        if version.is_empty() || !plain(group) || !plain(version) {
            return Err(ClusterError(format!(
                "invalid apiVersion {:?}",
                object.api_version
            )));
        }
        let gvk = GroupVersionKind::gvk(group, version, &object.kind);
        let (resource, capabilities) =
            discovery::pinned_kind(&self.client, &gvk)
                .await
                .map_err(|e| {
                    ClusterError(format!(
                        "cannot find kind {} in {}: {}",
                        object.kind,
                        object.api_version,
                        message(&e)
                    ))
                })?;
        let kind = Kind {
            resource,
            namespaced: capabilities.scope == Scope::Namespaced,
        };
        self.kinds().insert(key, kind.clone());
        Ok(kind)
    }
}

impl Cluster for KubeCluster {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        let request = self
            .request(object)
            .await?
            .get(&object.name, &Default::default())
            .map_err(text)?;
        // The body is parsed here because `Client::request` logs it, Secret
        // data included, when parsing fails.
        match self.client.request_text(request).await {
            Ok(body) => parse(&body).map(Some),
            Err(e) if missing(&e) => Ok(None),
            Err(e) => Err(failure(e)),
        }
    }

    async fn apply(&self, object: &Value, dry_run: bool) -> Result<Value, ClusterError> {
        let target = ObjectRef::of(object).ok_or_else(|| {
            ClusterError("object needs apiVersion, kind and metadata.name".into())
        })?;
        let params = PatchParams {
            dry_run,
            force: self.force,
            ..PatchParams::apply(FIELD_MANAGER).validation_strict()
        };
        let request = self
            .request(&target)
            .await?
            .patch(&target.name, &params, &Patch::Apply(object))
            .map_err(text)?;
        match self.client.request_text(request).await {
            Ok(body) => parse(&body),
            Err(e) => Err(ClusterError(scrub(message(&e), object))),
        }
    }

    async fn delete(&self, object: &ObjectRef) -> Result<(), ClusterError> {
        let Some(live) = self.get(object).await? else {
            return Ok(());
        };
        let uid = live
            .pointer("/metadata/uid")
            .and_then(Value::as_str)
            .ok_or_else(|| ClusterError(format!("{object}: the live object has no UID")))?;
        self.delete_uid(object, uid).await
    }

    async fn delete_uid(&self, object: &ObjectRef, uid: &str) -> Result<(), ClusterError> {
        let request = self.request(object).await?;
        let params = DeleteParams {
            preconditions: Some(Preconditions {
                uid: Some(uid.to_string()),
                resource_version: None,
            }),
            // Stated, because some kinds orphan their dependents by default.
            ..DeleteParams::background()
        };
        let request = request.delete(&object.name, &params).map_err(text)?;
        match self.client.request_text(request).await {
            Ok(_) => Ok(()),
            Err(e) if missing(&e) => Ok(()),
            Err(e) => Err(failure(e)),
        }
    }
}

/// Enough to explain a failure without reading a whole namespace.
const LISTED: u32 = 200;

impl KubeCluster {
    /// The items of a core `v1` collection in one namespace.
    async fn core(
        &self,
        namespace: &str,
        plural: &str,
        params: ListParams,
    ) -> Result<Vec<Value>, ClusterError> {
        check_segment("namespace", namespace)?;
        let request = Request::new(format!("/api/v1/namespaces/{namespace}/{plural}"))
            .list(&params.limit(LISTED))
            .map_err(text)?;
        let body = self.client.request_text(request).await.map_err(failure)?;
        match parse(&body)?["items"].take() {
            Value::Array(items) => Ok(items),
            _ => Ok(Vec::new()),
        }
    }
}

impl Evidence for KubeCluster {
    async fn events(
        &self,
        object: &ObjectRef,
        uid: Option<&str>,
    ) -> Result<Vec<Value>, ClusterError> {
        check_segment("name", &object.name)?;
        check_segment("kind", &object.kind)?;
        // Neither may add a term to the selector.
        if [&object.name, &object.kind]
            .iter()
            .any(|s| s.contains([',', '=', '!']))
        {
            return Err(ClusterError(format!("{object}: invalid name")));
        }
        // Events about objects outside any namespace are kept in `default`.
        let namespace = match object.namespace.as_str() {
            "" => "default",
            namespace => namespace,
        };
        let mut fields = format!(
            "involvedObject.name={},involvedObject.kind={}",
            object.name, object.kind
        );
        if let Some(uid) = uid {
            check_segment("uid", uid)?;
            fields = format!("{fields},involvedObject.uid={uid}");
        }
        self.core(namespace, "events", ListParams::default().fields(&fields))
            .await
    }

    async fn pods(
        &self,
        namespace: &str,
        labels: &[(String, String)],
    ) -> Result<Vec<Value>, ClusterError> {
        let mut selector = Vec::new();
        for (name, value) in labels {
            // Neither may add a term to the selector.
            if name.contains([',', '=', '!']) || value.contains([',', '=', '!']) {
                return Err(ClusterError(format!("invalid label {name:?}")));
            }
            selector.push(format!("{name}={value}"));
        }
        if selector.is_empty() {
            return Ok(Vec::new());
        }
        let params = ListParams::default().labels(&selector.join(","));
        self.core(namespace, "pods", params).await
    }
}

/// The pages of one list, so that a review reads at most 5000 objects of a kind.
const PAGES: usize = 10;
const PAGE: u32 = 500;

impl Inventory for KubeCluster {
    async fn list(
        &self,
        api_version: &str,
        kind: &str,
        namespace: &str,
    ) -> Result<Option<Listing>, ClusterError> {
        check_segment("namespace", namespace)?;
        let (group, version) = api_version.rsplit_once('/').unwrap_or(("", api_version));
        let gvk = GroupVersionKind::gvk(group, version, kind);
        let resource = match discovery::pinned_kind(&self.client, &gvk).await {
            Ok((resource, _)) => resource,
            Err(e) if unserved(&e) => return Ok(None),
            Err(e) => return Err(failure(e)),
        };
        let url = DynamicObject::url_path(&resource, Some(namespace));
        let mut out = Listing::default();
        let mut next = String::new();
        for _ in 0..PAGES {
            let mut params = ListParams::default().limit(PAGE);
            if !next.is_empty() {
                params = params.continue_token(&next);
            }
            let request = Request::new(url.clone()).list(&params).map_err(text)?;
            let body = self.client.request_text(request).await.map_err(failure)?;
            let mut page = parse(&body)?;
            let Value::Array(items) = page["items"].take() else {
                return Err(ClusterError(format!("the list of {kind} has no items")));
            };
            // The items of a list do not name their own kind.
            out.items.extend(items.into_iter().map(|mut item| {
                item["apiVersion"] = api_version.into();
                item["kind"] = kind.into();
                item
            }));
            next = page["metadata"]["continue"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if next.is_empty() {
                out.complete = true;
                break;
            }
        }
        Ok(Some(out))
    }
}

/// The cluster has no such group, version or kind, as opposed to refusing.
fn unserved(error: &::kube::Error) -> bool {
    match error {
        ::kube::Error::Discovery(_) => true,
        ::kube::Error::Api(status) => status.code == 404,
        _ => false,
    }
}

impl Nodes for KubeCluster {
    async fn nodes(&self) -> Result<(Vec<Value>, bool), ClusterError> {
        let request = Request::new("/api/v1/nodes")
            .list(&ListParams::default().limit(LISTED))
            .map_err(text)?;
        let body = self.client.request_text(request).await.map_err(failure)?;
        let mut list = parse(&body)?;
        let more = list
            .pointer("/metadata/continue")
            .and_then(Value::as_str)
            .is_some_and(|token| !token.is_empty());
        match list["items"].take() {
            Value::Array(items) => Ok((items, more)),
            _ => Err(ClusterError("the node list has no items".into())),
        }
    }
}

impl Exclusive for KubeCluster {
    async fn create(&self, object: &Value) -> Result<bool, ClusterError> {
        let (target, body) = target(object)?;
        let request = self
            .request(&target)
            .await?
            .create(&writer(), body)
            .map_err(text)?;
        match self.client.request_text(request).await {
            Ok(_) => Ok(true),
            Err(e) if reason(&e, "AlreadyExists") => Ok(false),
            Err(e) => Err(ClusterError(scrub(message(&e), object))),
        }
    }

    async fn replace(&self, object: &Value) -> Result<bool, ClusterError> {
        let (target, body) = target(object)?;
        // Without a version the server would overwrite whatever is there.
        if object.pointer("/metadata/resourceVersion").is_none() {
            return Err(ClusterError(format!(
                "{target}: no resourceVersion to replace"
            )));
        }
        let request = self
            .request(&target)
            .await?
            .replace(&target.name, &writer(), body)
            .map_err(text)?;
        match self.client.request_text(request).await {
            Ok(_) => Ok(true),
            Err(e) if reason(&e, "Conflict") || missing(&e) => Ok(false),
            Err(e) => Err(ClusterError(scrub(message(&e), object))),
        }
    }
}

fn writer() -> PostParams {
    PostParams {
        field_manager: Some(FIELD_MANAGER.to_string()),
        ..PostParams::default()
    }
}

fn target(object: &Value) -> Result<(ObjectRef, Vec<u8>), ClusterError> {
    let target = ObjectRef::of(object)
        .ok_or_else(|| ClusterError("object needs apiVersion, kind and metadata.name".into()))?;
    Ok((target, object.to_string().into_bytes()))
}

fn reason(error: &::kube::Error, wanted: &str) -> bool {
    matches!(error, ::kube::Error::Api(status) if status.reason == wanted)
}

fn check_segment(what: &str, value: &str) -> Result<(), ClusterError> {
    let bad = |c: char| matches!(c, '/' | '%' | '?' | '#') || c.is_whitespace() || c.is_control();
    if matches!(value, "" | "." | "..") || value.contains(bad) {
        return Err(ClusterError(format!("invalid {what} {value:?}")));
    }
    Ok(())
}

fn parse(body: &str) -> Result<Value, ClusterError> {
    // The parser's message is left out: it can quote the body.
    serde_json::from_str(body)
        .map_err(|_| ClusterError("the API server's response is not JSON".into()))
}

fn text(error: impl std::fmt::Display) -> ClusterError {
    ClusterError(error.to_string())
}

/// Only the API server saying so counts, not any 404 from something in between.
fn missing(error: &::kube::Error) -> bool {
    matches!(error, ::kube::Error::Api(status) if status.reason == "NotFound")
}

fn failure(error: ::kube::Error) -> ClusterError {
    ClusterError(message(&error))
}

/// The server's own message, or the error with its causes.
fn message(error: &::kube::Error) -> String {
    if let ::kube::Error::Api(status) = error {
        if status.message.is_empty() {
            return format!("HTTP {} {}", status.code, status.reason);
        }
        return status.message.clone();
    }
    let mut out = error.to_string();
    let mut cause = error.source();
    while let Some(e) = cause {
        let e_text = e.to_string();
        if !out.contains(&e_text) {
            out = format!("{out}: {e_text}");
        }
        cause = e.source();
    }
    out
}

/// Removes Secret values from a message about applying `object`.
fn scrub(mut message: String, object: &Value) -> String {
    if object["apiVersion"] != "v1" || object["kind"] != "Secret" {
        return message;
    }

    // What follows these is the offending value in an encoding we cannot
    // predict (quoted, a byte list, a Go struct), so all of it goes.
    let quoting = [
        "Invalid value",
        "Unsupported value",
        "valueUnstructured",
        "got &",
        "[]byte",
    ];
    if let Some(at) = quoting.iter().filter_map(|m| message.find(m)).min() {
        message.truncate(at);
        message.push_str(REDACTED);
    }

    let mut values = Vec::new();
    for path in ["/data", "/stringData", "/metadata/annotations"] {
        if let Some(found) = object.pointer(path) {
            scalars(found, &mut values);
        }
    }
    let mut forms = Vec::new();
    for value in values {
        if let Some(plain) = STANDARD
            .decode(&value)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
        {
            forms.push(plain);
        }
        forms.push(STANDARD.encode(&value));
        forms.push(value);
    }
    let parts: Vec<String> = forms
        .iter()
        .flat_map(|form| {
            let quoted = Value::from(form.as_str()).to_string();
            let escaped = quoted[1..quoted.len() - 1].to_string();
            let lines = form.lines().filter(|l| l.len() >= 8).map(str::to_string);
            lines.chain([escaped, form.clone()])
        })
        .collect();
    let mut parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    // Longest first, so a value is not left half visible. Very short strings
    // are skipped: replacing them would destroy the message.
    parts.sort_by_key(|p| std::cmp::Reverse(p.len()));
    for part in parts.into_iter().filter(|p| p.len() >= 4) {
        message = message.replace(part, REDACTED);
    }
    message
}

fn scalars(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => map.values().for_each(|v| scalars(v, out)),
        Value::Array(list) => list.iter().for_each(|v| scalars(v, out)),
        Value::String(s) => out.push(s.clone()),
        Value::Null => {}
        other => out.push(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use http::{Request, Response};
    use serde_json::json;

    use super::*;

    fn cluster(answer: fn(&str) -> (u16, Value)) -> KubeCluster {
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
        KubeCluster::new(Client::new(service, "default"))
    }

    fn claims(uri: &str) -> (u16, Value) {
        if uri == "/api/v1" {
            let found = json!({"name": "persistentvolumeclaims", "singularName": "",
                "namespaced": true, "kind": "PersistentVolumeClaim", "verbs": ["list"]});
            return (200, json!({"groupVersion": "v1", "resources": [found]}));
        }
        assert!(
            uri.starts_with("/api/v1/namespaces/shop/persistentvolumeclaims?"),
            "{uri}"
        );
        let next = if uri.contains("continue=b") { "" } else { "b" };
        (
            200,
            json!({"items": [{"metadata": {"name": "a"}}], "metadata": {"continue": next}}),
        )
    }

    #[tokio::test]
    async fn a_list_reads_every_page_and_names_the_kind_of_each_item() {
        let listing = cluster(claims)
            .list("v1", "PersistentVolumeClaim", "shop")
            .await
            .unwrap()
            .unwrap();
        assert!(listing.complete);
        assert_eq!(listing.items.len(), 2);
        assert_eq!(listing.items[0]["kind"], "PersistentVolumeClaim");
    }

    #[tokio::test]
    async fn a_kind_not_served_is_not_a_refusal() {
        let absent = cluster(|_| (404, json!("404 page not found")));
        let api = "cdi.kubevirt.io/v1beta1";
        assert_eq!(absent.list(api, "DataVolume", "shop").await, Ok(None));
        let refused = cluster(|_| {
            let body = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
                "message": "forbidden", "reason": "Forbidden", "code": 403});
            (403, body)
        });
        assert!(refused.list(api, "DataVolume", "shop").await.is_err());
    }
}
