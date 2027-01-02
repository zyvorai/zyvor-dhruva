// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Who may approve, and how an approval travels from the web console to the
//! controller. No I/O: the callers read and write the objects.
//!
//! Both sides keep their records in ConfigMaps and seal them with a key that
//! only they hold, so that being able to edit a ConfigMap is not enough to
//! approve anything or to change what an approver is shown. Whoever holds the
//! key can: guard it as you guard the right to deploy.

use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};

use crate::object::ObjectRef;

/// The name recorded for a run nobody approved. No approver may use it.
pub const AUTO_SYNC: &str = "auto-sync";
/// An approval older than this, in seconds, is refused.
pub const LIFETIME: u64 = 15 * 60;
/// How far ahead of the controller's clock the console's may be.
const SKEW: u64 = 60;
const DATA: &str = "record";
const LEAST_TOKEN_HASH: usize = 64;

/// Compares in time that depends only on the length.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// The key the console and the controller share.
#[derive(Clone)]
pub struct Seal(Vec<u8>);

impl std::fmt::Debug for Seal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Seal")
    }
}

impl Seal {
    /// `None` for fewer than 32 bytes. Use random bytes.
    pub fn new(key: &[u8]) -> Option<Self> {
        (key.len() >= 32).then(|| Self(key.to_vec()))
    }

    fn mac(&self, text: &str) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("any key length");
        mac.update(text.as_bytes());
        mac
    }

    /// The text of `body` and its signature.
    pub fn seal(&self, body: &Value) -> String {
        let text = body.to_string();
        let mac = hex(&self.mac(&text).finalize().into_bytes());
        json!({"body": text, "mac": mac}).to_string()
    }

    /// `None` unless this key sealed it.
    pub fn open(&self, sealed: &str) -> Option<Value> {
        let sealed: Value = serde_json::from_str(sealed).ok()?;
        let body = sealed["body"].as_str()?;
        let mac = unhex(sealed["mac"].as_str()?)?;
        self.mac(body).verify_slice(&mac).ok()?;
        serde_json::from_str(body).ok()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii() || text.len() % 2 != 0 {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// Named people who may approve, each known by the SHA-256 of their token.
#[derive(Clone)]
pub struct Approvers(Vec<(String, [u8; 32])>);

impl Approvers {
    /// `{"approvers": [{"name": "alice", "tokenSha256": "<64 hex>"}]}`.
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        let value: Value = serde_json::from_str(text).map_err(|_| "approvers: not JSON")?;
        let list = value["approvers"]
            .as_array()
            .filter(|l| !l.is_empty() && value.as_object().is_some_and(|o| o.len() == 1))
            .ok_or("approvers: an object with only a non-empty list `approvers`")?;
        let mut out: Vec<(String, [u8; 32])> = Vec::new();
        for entry in list {
            if entry.as_object().is_none_or(|o| o.len() != 2) {
                return Err("approvers: each has only `name` and `tokenSha256`");
            }
            let name = entry["name"]
                .as_str()
                .filter(|n| valid_name(n))
                .ok_or("approvers: a name is 1 to 63 of a-z 0-9 . _ @ - and not auto-sync")?;
            let hash = entry["tokenSha256"]
                .as_str()
                .filter(|h| h.len() == LEAST_TOKEN_HASH)
                .and_then(unhex)
                .and_then(|h| <[u8; 32]>::try_from(h).ok())
                .ok_or("approvers: tokenSha256 is the 64 hex characters of the token's SHA-256")?;
            if out.iter().any(|(n, h)| n == name || *h == hash) {
                return Err("approvers: every name and token must be different");
            }
            if hash == hashed("") {
                return Err("approvers: that is the hash of an empty token");
            }
            out.push((name.to_string(), hash));
        }
        Ok(Self(out))
    }

    /// Whose token this is. Every entry is compared, whichever matches.
    pub fn identify(&self, token: &str) -> Option<&str> {
        let given = hashed(token);
        self.0.iter().fold(None, |found, (name, hash)| {
            if same(hash, &given) {
                Some(name.as_str())
            } else {
                found
            }
        })
    }

    /// Whether some approver has this token.
    pub fn uses(&self, token: &str) -> bool {
        self.identify(token).is_some()
    }
}

pub(crate) fn hashed(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

pub fn valid_name(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name != AUTO_SYNC
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._@-".contains(&b))
}

/// One person's yes to one plan of one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consent {
    pub app: String,
    pub commit: String,
    pub digest: String,
    pub by: String,
    /// Unix seconds, by the console's clock.
    pub at: u64,
    /// Used once.
    pub nonce: String,
    pub accept_data_loss: Vec<String>,
}

impl Consent {
    pub fn seal(&self, seal: &Seal) -> String {
        seal.seal(&json!({"type": "approval", "app": self.app, "commit": self.commit,
            "digest": self.digest, "by": self.by, "at": self.at, "nonce": self.nonce,
            "acceptDataLoss": self.accept_data_loss}))
    }

    pub fn open(seal: &Seal, sealed: &str) -> Option<Self> {
        let body = seal.open(sealed)?;
        let text = |f: &str| body[f].as_str().map(str::to_string);
        if body["type"] != "approval" {
            return None;
        }
        Some(Self {
            app: text("app")?,
            commit: text("commit")?,
            digest: text("digest")?,
            by: text("by").filter(|n| valid_name(n))?,
            at: body["at"].as_u64()?,
            nonce: text("nonce")?,
            accept_data_loss: strings(&body["acceptDataLoss"])?,
        })
    }

    pub fn expired(&self, now: u64) -> bool {
        self.at.saturating_add(LIFETIME) < now || self.at > now.saturating_add(SKEW)
    }
}

pub(crate) fn strings(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_string))
        .collect()
}

/// Why these names do not accept exactly the data at risk.
pub fn names_accepted(at_risk: &[String], accepted: &[String]) -> Result<(), &'static str> {
    if at_risk.iter().any(|o| !accepted.contains(o)) {
        return Err("data is at risk and not every object was named");
    }
    if accepted.iter().any(|o| !at_risk.contains(o)) {
        return Err("a named object is not one whose data is at risk");
    }
    Ok(())
}

fn config_map(namespace: &str, name: String) -> ObjectRef {
    ObjectRef {
        api_version: "v1".into(),
        kind: "ConfigMap".into(),
        namespace: namespace.into(),
        name,
    }
}

/// Written by the controller alone; the console reads it.
pub fn state_ref(namespace: &str, app: &str) -> ObjectRef {
    config_map(namespace, format!("dhruva-state.{app}"))
}

/// Created empty by the controller; the console puts approvals in it.
pub fn inbox_ref(namespace: &str, app: &str) -> ObjectRef {
    config_map(namespace, format!("dhruva-approval.{app}"))
}

pub fn manifest(target: &ObjectRef, sealed: Option<&str>) -> Value {
    let mut out = json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": target.name, "namespace": target.namespace,
            "labels": {"app.kubernetes.io/managed-by": "zyvor-dhruva"}}});
    if let Some(sealed) = sealed {
        out["data"] = json!({ DATA: sealed });
    }
    out
}

/// The sealed text in a ConfigMap, if it has any.
pub fn content(object: &Value) -> Option<&str> {
    object["data"][DATA].as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn approvers(name: &str, token: &str) -> String {
        format!(
            r#"{{"approvers": [{{"name": "{name}", "tokenSha256": "{}"}}]}}"#,
            hex(&hashed(token))
        )
    }

    #[test]
    fn an_approver_is_known_by_their_own_token_only() {
        let list = Approvers::parse(&approvers("alice", TOKEN)).unwrap();
        assert_eq!(list.identify(TOKEN), Some("alice"));
        for wrong in ["", "alice", &TOKEN[1..], &hex(&hashed(TOKEN))] {
            assert_eq!(list.identify(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_bad_list_is_refused() {
        for name in ["", "auto-sync", "Bob", "a b", "-a"] {
            assert!(
                Approvers::parse(&approvers(name, TOKEN)).is_err(),
                "{name}"
            );
        }
        assert!(Approvers::parse(&approvers("a", "")).is_err());
        assert!(Approvers::parse(r#"{"approvers": []}"#).is_err());
        let one = format!(
            r#"{{"name": "a", "tokenSha256": "{}"}}"#,
            hex(&hashed("t"))
        );
        let twice = format!(r#"{{"approvers": [{one}, {one}]}}"#);
        assert!(Approvers::parse(&twice).is_err());
    }

    #[test]
    fn only_the_key_can_seal_an_approval() {
        let seal = Seal::new(&[1; 32]).unwrap();
        let consent = Consent {
            app: "shop".into(),
            commit: "c".into(),
            digest: "d".into(),
            by: "alice".into(),
            at: 100,
            nonce: "n".into(),
            accept_data_loss: vec!["x".into()],
        };
        let sealed = consent.seal(&seal);
        assert_eq!(Consent::open(&seal, &sealed), Some(consent.clone()));
        assert_eq!(Consent::open(&Seal::new(&[2; 32]).unwrap(), &sealed), None);
        let changed = sealed.replace("alice", "mallory");
        assert_eq!(Consent::open(&seal, &changed), None);
        assert!(!consent.expired(100 + LIFETIME));
        assert!(consent.expired(101 + LIFETIME));
        assert!(consent.expired(0));
        assert!(Seal::new(&[0; 31]).is_none());
    }

    #[test]
    fn every_object_at_risk_is_named_and_nothing_else() {
        let risk = ["a".to_string(), "b".to_string()];
        assert!(names_accepted(&risk, &risk).is_ok());
        assert!(names_accepted(&risk, &risk[..1]).is_err());
        assert!(names_accepted(&risk[..1], &risk).is_err());
        assert!(names_accepted(&[], &[]).is_ok());
    }
}
