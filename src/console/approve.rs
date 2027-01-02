// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The one thing the console may write: a named person's approval of the plan
//! the controller holds, left in that application's inbox for the controller.
//!
//! It reads two ConfigMaps for each application and replaces one of them. It
//! applies nothing, creates nothing and has no digest key: the digest comes
//! from the controller, and only an approver is sent it.

use serde_json::{json, Value};

use super::Reply;
use crate::approval::{self, names_accepted, strings, Consent, Seal};
use crate::cluster::Exclusive;
use crate::controller::{Phase, State};

/// A larger body is refused before it is read as JSON.
pub const LARGEST_BODY: usize = 16 * 1024;

pub struct Desk<C> {
    cluster: C,
    /// The controller's namespace.
    namespace: String,
    seal: Seal,
    apps: Vec<String>,
}

impl<C: Exclusive> Desk<C> {
    pub fn new(cluster: C, namespace: String, seal: Seal, apps: Vec<String>) -> Self {
        Self {
            cluster,
            namespace,
            seal,
            apps,
        }
    }

    /// `/api/approvals...`. `approver` is who the token belongs to, if anyone;
    /// `body` is set only for a `POST`. `None` for a path that is not this
    /// one's.
    pub async fn api(
        &self,
        path: &str,
        approver: Option<&str>,
        body: Option<&[u8]>,
        now: u64,
    ) -> Option<Reply> {
        let parts: Vec<&str> = path.split('/').skip(1).collect();
        Some(match (parts.as_slice(), body) {
            (["api", "approvals"], None) => {
                Reply::json(200, &json!({"enabled": true, "you": approver}))
            }
            (["api", "approvals", app], None) => self.pending(app, approver).await,
            (["api", "approvals", app], Some(body)) => match approver {
                Some(by) => self.approve(app, by, body, now).await,
                None => Reply::error(401, "Only an approver can approve."),
            },
            (["api", "approvals", ..], _) => Reply::error(404, "Not found."),
            _ => return None,
        })
    }

    async fn state(&self, app: &str) -> Result<Option<State>, Reply> {
        if !self.apps.iter().any(|a| a == app) {
            return Err(Reply::error(404, "Not a configured application."));
        }
        let unreadable = || Reply::error(502, "The controller's record could not be read.");
        let target = approval::state_ref(&self.namespace, app);
        let Some(found) = self.cluster.get(&target).await.map_err(|_| unreadable())? else {
            return Ok(None);
        };
        let Some(text) = approval::content(&found) else {
            return Ok(None);
        };
        // One that the key did not seal is never shown as a plan.
        State::open(&self.seal, app, text)
            .map(Some)
            .ok_or_else(unreadable)
    }

    async fn pending(&self, app: &str, approver: Option<&str>) -> Reply {
        let state = match self.state(app).await {
            Ok(state) => state,
            Err(reply) => return reply,
        };
        let Some(state) = state else {
            return Reply::json(200, &json!({"phase": null, "you": approver}));
        };
        let mut out = json!({
            "you": approver,
            "phase": state.phase.as_str(),
            "commit": state.commit,
            "plan": state.view,
            "holds": state.holds,
            "blockers": state.blockers,
            "dataAtRisk": state.data_at_risk,
            "note": state.note,
            "attempt": state.attempt.as_ref().map(|a| json!({"commit": a.commit,
                "by": a.by, "at": a.at, "outcome": a.outcome})),
        });
        // Whoever cannot approve has no use for the digest, and is not sent it.
        if approver.is_some() && state.phase == Phase::Pending {
            out["digest"] = state.digest.into();
        }
        Reply::json(200, &out)
    }

    /// Takes `{"commit", "digest", "acceptDataLoss": [...]}`, as shown.
    async fn approve(&self, app: &str, by: &str, body: &[u8], now: u64) -> Reply {
        let state = match self.state(app).await {
            Ok(state) => state,
            Err(reply) => return reply,
        };
        let request: Option<Value> = (body.len() <= LARGEST_BODY)
            .then(|| serde_json::from_slice(body).ok())
            .flatten();
        let parsed = request.as_ref().and_then(|r| {
            Some((
                r.as_object().filter(|o| o.len() == 3).map(|_| r)?["commit"].as_str()?,
                r["digest"].as_str()?,
                strings(&r["acceptDataLoss"])?,
            ))
        });
        let Some((commit, digest, accepted)) = parsed else {
            return Reply::error(400, "Send commit, digest and acceptDataLoss.");
        };
        let stale = || Reply::error(409, "This is not the plan waiting now. Reload and read it.");
        let Some(state) = state.filter(|s| s.phase == Phase::Pending) else {
            return stale();
        };
        if state.commit != commit || !approval::same(state.digest.as_bytes(), digest.as_bytes()) {
            return stale();
        }
        if !state.blockers.is_empty() {
            return Reply::error(409, "This plan needs the command line.");
        }
        if let Err(why) = names_accepted(&state.data_at_risk, &accepted) {
            return Reply::error(400, why);
        }
        let consent = Consent {
            app: app.to_string(),
            commit: state.commit,
            digest: state.digest,
            by: by.to_string(),
            at: now,
            nonce: nonce(by, digest, now),
            accept_data_loss: accepted,
        };
        match self.submit(app, &consent).await {
            Ok(()) => Reply::json(202, &json!({"accepted": true, "by": by})),
            Err(()) => Reply::error(
                502,
                "The approval could not be handed to the controller. Try again.",
            ),
        }
    }

    /// Replaces the inbox, which the controller created. It is never created
    /// here, so the console needs no right to create anything.
    async fn submit(&self, app: &str, consent: &Consent) -> Result<(), ()> {
        let target = approval::inbox_ref(&self.namespace, app);
        let old = self.cluster.get(&target).await.map_err(drop)?.ok_or(())?;
        let mut next = approval::manifest(&target, Some(&consent.seal(&self.seal)));
        next["metadata"]["resourceVersion"] = old["metadata"]["resourceVersion"].clone();
        match self.cluster.replace(&next).await {
            Ok(true) => Ok(()),
            _ => Err(()),
        }
    }
}

/// Tells one approval from another. It need not be secret.
fn nonce(by: &str, digest: &str, now: u64) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    approval::hashed(&format!("{by} {digest} {now} {nanos}"))
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}
