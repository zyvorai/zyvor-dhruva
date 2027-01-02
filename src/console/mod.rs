// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! A web console: applications, their state and history, the plan, drift and
//! explanations, as JSON for a page. [`Console`] only reads. Approving is a
//! separate part, [`approve::Desk`], that is off unless approvers are named.
//!
//! Like [`crate::mcp`], [`Console`] holds the cluster as [`ReadOnly`], does not
//! read the digest key and shows no digest. It sends names, field paths, actions and
//! risks, never values of manifests or live objects, and never the free text of
//! cluster messages or errors.

pub mod approve;
#[cfg(feature = "cli")]
pub mod serve;
#[cfg(test)]
mod tests;

use serde_json::{json, Value};

use crate::cluster::Evidence;
use crate::flow::{self, Deployment, History, ObjectState};
use crate::health::Health;
use crate::mcp::{App, ReadOnly, Source};
use crate::plan::DigestKey;

const PAGE: &str = include_str!("assets/index.html");
const SCRIPT: &str = include_str!("assets/app.js");
const STYLE: &str = include_str!("assets/style.css");

const UNREADABLE: &str = "It could not be read. Run the dhruva command to see why.";

/// An answer to a `GET`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
}

impl Reply {
    fn asset(content_type: &'static str, body: &str) -> Self {
        Self {
            status: 200,
            content_type,
            body: body.into(),
        }
    }

    pub(crate) fn json(status: u16, body: &Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.to_string(),
        }
    }

    pub(crate) fn error(status: u16, why: &str) -> Self {
        Self::json(status, &json!({ "error": why }))
    }
}

/// The page and its files, which hold nothing about the cluster. `None` for any
/// other path.
pub fn asset(path: &str) -> Option<Reply> {
    match path {
        "/" => Some(Reply::asset("text/html; charset=utf-8", PAGE)),
        "/app.js" => Some(Reply::asset("text/javascript; charset=utf-8", SCRIPT)),
        "/style.css" => Some(Reply::asset("text/css; charset=utf-8", STYLE)),
        _ => None,
    }
}

/// What a page may show of [`crate::Plan::preview`]: only what is named here,
/// since a preview also holds values and the digest.
pub(crate) fn plan_view(preview: &Value) -> Value {
    let list = |field: &str| preview[field].as_array().cloned().unwrap_or_default();
    let pick = |item: &Value, names: &[&str]| {
        let mut out = serde_json::Map::new();
        for name in names {
            if let Some(value) = item.get(*name) {
                out.insert((*name).into(), value.clone());
            }
        }
        Value::Object(out)
    };
    let apply: Vec<Value> = list("apply")
        .iter()
        .map(|item| {
            let mut out = pick(item, &["object", "action", "drift", "restartNeeded"]);
            let paths: Vec<&Value> = item["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| &c["path"])
                .collect();
            out["paths"] = json!(paths);
            out["ownedElsewhere"] = json!(item.get("ownedBy").is_some());
            out
        })
        .collect();
    let each = |field: &str, names: &[&str]| -> Vec<Value> {
        list(field).iter().map(|i| pick(i, names)).collect()
    };
    json!({
        "summary": preview["summary"],
        "apply": apply,
        "delete": each("delete", &["object"]),
        "keep": each("keep", &["object", "reason"]),
        "leftAlone": preview["leftAlone"],
        "risks": each("risks", &["object", "kind", "reason"]),
    })
}

pub struct Console<C, S> {
    cluster: ReadOnly<C>,
    source: S,
}

impl<C: Evidence, S: Source> Console<C, S> {
    pub fn new(cluster: C, source: S) -> Self {
        Self {
            cluster: ReadOnly::new(cluster),
            source,
        }
    }

    /// Answers `/api/...`. The caller has already decided who may ask.
    pub async fn api(&self, path: &str) -> Reply {
        let parts: Vec<&str> = path.split('/').skip(1).collect();
        let outcome = match parts.as_slice() {
            ["api", "apps"] => Ok(self.apps().await),
            ["api", "apps", name, rest @ ..] => {
                let Some(app) = self.source.apps().into_iter().find(|a| a.name == *name) else {
                    return Reply::error(404, "Not a configured application.");
                };
                match rest {
                    [] => self.app(&app).await,
                    ["plan"] => self.plan(&app).await,
                    ["drift"] => self.drift(&app).await,
                    ["explain"] => self.explain(&app).await,
                    _ => return Reply::error(404, "Not found."),
                }
            }
            _ => return Reply::error(404, "Not found."),
        };
        match outcome {
            Ok(body) => Reply::json(200, &body),
            // Errors can quote the cluster or a file, so none is passed on.
            Err(()) => Reply::error(502, UNREADABLE),
        }
    }

    async fn apps(&self) -> Value {
        let mut out = Vec::new();
        for app in self.source.apps() {
            out.push(match self.app(&app).await {
                Ok(mut found) => {
                    if let Some(map) = found.as_object_mut() {
                        map.remove("objects");
                        map.remove("history");
                    }
                    found
                }
                Err(()) => json!({"name": app.name, "error": UNREADABLE}),
            });
        }
        json!({ "apps": out })
    }

    async fn app(&self, app: &App) -> Result<Value, ()> {
        let history = History::new(&self.cluster, app.state_namespace.clone());
        let status = flow::status(&self.cluster, &history, &app.name)
            .await
            .map_err(drop)?;
        let state = history.load(&app.name).await.map_err(drop)?;
        let mut objects = status.objects;
        objects.sort_by_key(|o| o.state == ObjectState::InSync);
        let (mut differing, mut unwell) = (0, 0);
        let objects: Vec<Value> = objects
            .iter()
            .map(|o| {
                let (state, paths) = match &o.state {
                    ObjectState::InSync => ("in sync", Vec::new()),
                    ObjectState::Differs(paths) => ("differs", paths.clone()),
                    ObjectState::Missing => ("missing", Vec::new()),
                    ObjectState::NotOwned => ("not owned", Vec::new()),
                    ObjectState::NotDeleted => ("not deleted", Vec::new()),
                };
                let health = match o.health {
                    None => None,
                    Some(Health::Healthy) => Some("healthy"),
                    Some(Health::Progressing(_)) => Some("progressing"),
                    Some(Health::Failed(_)) => Some("failed"),
                };
                differing += usize::from(!matches!(state, "in sync" | "not deleted"));
                unwell += usize::from(health == Some("failed"));
                json!({"object": o.object.to_string(), "state": state,
                    "paths": paths, "health": health})
            })
            .collect();
        let history: Vec<Value> = state
            .history
            .iter()
            .rev()
            .map(|run| {
                json!({"commit": run.commit, "status": run.status,
                    "started": run.started, "finished": run.finished,
                    "approvedBy": run.approved_by})
            })
            .collect();
        Ok(json!({
            "name": app.name,
            "applied": status.applied,
            "latest": status.latest.map(|l| l.status),
            "unfinished": status.unfinished,
            "locked": status.locked_by.is_some(),
            "total": objects.len(),
            "differing": differing,
            "unwell": unwell,
            "objects": objects,
            "history": history,
        }))
    }

    async fn plan(&self, app: &App) -> Result<Value, ()> {
        let rendered = self.source.render(&app.name, None).map_err(drop)?;
        let deployment = Deployment {
            app: &app.name,
            revision: rendered.revision,
            yaml: &rendered.yaml,
            plan_options: rendered.plan_options,
            policy: rendered.policy,
        };
        let history = History::new(&self.cluster, app.state_namespace.clone());
        let state = history.load(&app.name).await.map_err(drop)?;
        let plan = flow::plan(&self.cluster, &deployment, &state)
            .await
            .map_err(drop)?;
        // No digest leaves this function, so the key protects nothing.
        let key = DigestKey::new(&[0; 32]).ok_or(())?;
        let preview = plan.preview(&key);
        let mut view = plan_view(&preview);
        view["commit"] = deployment.revision.as_str().into();
        Ok(view)
    }

    async fn drift(&self, app: &App) -> Result<Value, ()> {
        let rendered = self.source.render(&app.name, None).map_err(drop)?;
        let deployment = Deployment {
            app: &app.name,
            revision: rendered.revision,
            yaml: &rendered.yaml,
            plan_options: rendered.plan_options,
            policy: rendered.policy,
        };
        let history = History::new(&self.cluster, app.state_namespace.clone());
        let state = history.load(&app.name).await.map_err(drop)?;
        let report = crate::drift::triage(&self.cluster, &deployment, &state)
            .await
            .map_err(drop)?;
        Ok(report.to_json())
    }

    async fn explain(&self, app: &App) -> Result<Value, ()> {
        let history = History::new(&self.cluster, app.state_namespace.clone());
        let state = history.load(&app.name).await.map_err(drop)?;
        let found = flow::explain_latest(&self.cluster, &state, false)
            .await
            .map_err(drop)?;
        let findings: Vec<Value> = found
            .findings
            .iter()
            .map(|f| json!({"object": f.object, "facts": f.facts}))
            .collect();
        // The second line of the summary quotes the recorded error.
        Ok(json!({"summary": found.summary.first(), "findings": findings}))
    }
}
