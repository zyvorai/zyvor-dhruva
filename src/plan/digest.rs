// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! A keyed digest. Without the key, a digest shown next to a redacted preview
//! would let anyone test guesses of a weak password.

use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};

use crate::diff::Segment;

/// The product's secret, kept stable for as long as approvals are valid.
#[derive(Clone)]
pub struct DigestKey(Vec<u8>);

impl std::fmt::Debug for DigestKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DigestKey")
    }
}

impl DigestKey {
    /// `None` for fewer than 32 bytes. Use random bytes.
    pub fn new(key: &[u8]) -> Option<Self> {
        (key.len() >= 32).then(|| Self(key.to_vec()))
    }

    pub(super) fn sign(&self, value: &Value) -> String {
        let mut text = String::new();
        canonical(value, &mut text);
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("any key length");
        mac.update(text.as_bytes());
        hex(&mac.finalize().into_bytes())
    }
}

/// Tells whether two renders are the same. Not an approval: it is unkeyed, so
/// it is only stored beside the manifests themselves and never shown.
pub(super) fn fingerprint(value: &Value) -> String {
    let mut text = String::new();
    canonical(value, &mut text);
    hex(&Sha256::digest(text.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn segments(segments: &[Segment]) -> Value {
    segments
        .iter()
        .map(|s| match s {
            Segment::Key(k) => json!(["k", k]),
            Segment::Item(n) => json!(["n", n]),
            Segment::Index(i) => json!(["i", i]),
        })
        .collect::<Vec<_>>()
        .into()
}

/// JSON with sorted keys. Sorting here does not depend on whether some other
/// crate turned on `serde_json`'s `preserve_order`.
fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(k, _)| *k);
            out.push('{');
            for (i, (key, value)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::from(key.as_str()).to_string());
                out.push(':');
                canonical(value, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}
