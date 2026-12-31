// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Keeps Secret values and cloud-init data out of error messages.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::object::ObjectRef;

/// Shorter values are too common in ordinary text to replace.
const SHORTEST: usize = 4;
/// Single lines of a longer value are replaced from this length.
const SHORTEST_LINE: usize = 8;

const CLOUD_INIT: &[&str] = &[
    "userData",
    "userDataBase64",
    "networkData",
    "networkDataBase64",
];

pub(crate) fn is_secret(object: &ObjectRef) -> bool {
    object.api_version == "v1" && object.kind == "Secret"
}

/// Holds the values themselves, so it is deliberately not `Debug`.
#[derive(Default)]
pub(crate) struct Redactor(BTreeSet<String>);

impl Redactor {
    pub(crate) fn learn(&mut self, object: &Value) {
        if ObjectRef::of(object).is_some_and(|r| is_secret(&r)) {
            for (field, encoded) in [("data", true), ("stringData", false)] {
                let entries = object.get(field).and_then(Value::as_object);
                for text in entries.into_iter().flatten().filter_map(|e| e.1.as_str()) {
                    self.add_both(text, encoded);
                }
            }
        }
        self.learn_cloud_init(object);
    }

    fn learn_cloud_init(&mut self, value: &Value) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    match value.as_str() {
                        Some(text) if CLOUD_INIT.contains(&key.as_str()) => {
                            self.add_both(text, key.ends_with("Base64"));
                        }
                        _ => self.learn_cloud_init(value),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|i| self.learn_cloud_init(i)),
            _ => {}
        }
    }

    /// Learns a value in its plain and base64 forms.
    fn add_both(&mut self, text: &str, encoded: bool) {
        self.add(text);
        if !encoded {
            self.add(&encode(text.as_bytes()));
        } else if let Some(plain) = decode(text).and_then(|b| String::from_utf8(b).ok()) {
            self.add(&plain);
        }
    }

    fn add(&mut self, text: &str) {
        if text.len() < SHORTEST {
            return;
        }
        self.0.insert(text.to_string());
        // As it looks when quoted in a message.
        let quoted = Value::from(text).to_string();
        self.0.insert(quoted[1..quoted.len() - 1].to_string());
        for line in text.lines().map(str::trim) {
            if line.len() >= SHORTEST_LINE {
                self.0.insert(line.to_string());
            }
        }
    }

    pub(crate) fn clean(&self, message: &str) -> String {
        let mut values: Vec<_> = self.0.iter().collect();
        // Longest first, so that no part of a longer value is left behind.
        values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        values.into_iter().fold(message.to_string(), |m, v| {
            m.replace(v.as_str(), "[redacted]")
        })
    }

    /// A message about a Secret may quote it in a form that cannot be
    /// recognised, so it is dropped altogether.
    pub(crate) fn about(&self, object: &ObjectRef, message: &str) -> String {
        if is_secret(object) {
            "the cluster reported an error; it is withheld because this is a Secret".into()
        } else {
            self.clean(message)
        }
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (0..3).fold(0u32, |n, i| {
            n << 8 | u32::from(chunk.get(i).copied().unwrap_or(0))
        });
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let (mut n, mut bits, mut out) = (0u32, 0, Vec::new());
    for byte in text.bytes().filter(|b| !b.is_ascii_whitespace()) {
        if byte == b'=' {
            break;
        }
        let six = ALPHABET.iter().position(|a| *a == byte)?;
        n = (n << 6 | six as u32) & 0xFFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode(plain.as_bytes()), encoded);
            assert_eq!(decode(encoded).unwrap(), plain.as_bytes());
        }
        assert_eq!(decode("not base64!"), None);
    }
}
