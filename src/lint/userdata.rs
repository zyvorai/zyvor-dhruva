// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! One piece of cloud-init data. What is reported about it is worded here from
//! fixed text and the names of known fields, never from its values.

use base64::Engine as _;
use serde_json::Value;

use super::Rule;
use crate::advice::{assignments, holds_credential_format, holds_opaque_run};
use crate::audit::credential_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    User,
    Network,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Data<'a> {
    Plain(&'a str),
    Base64(&'a str),
}

impl Data<'_> {
    /// `None` if it is not base64 of text.
    fn text(self) -> Option<String> {
        match self {
            Self::Plain(text) => Some(text.to_string()),
            Self::Base64(text) => decode(text),
        }
    }

    pub(super) fn is_cloud_config(self) -> bool {
        self.text().is_some_and(|t| header(&t) == Header::Config)
    }
}

fn decode(text: &str) -> Option<String> {
    let packed: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(packed)
        .ok()?;
    String::from_utf8(bytes).ok()
}

#[derive(PartialEq, Eq)]
enum Header {
    Config,
    /// A script, an include, MIME parts and the like.
    Other,
    None,
}

fn header(text: &str) -> Header {
    let first = text
        .lines()
        .find(|l| !l.starts_with("## template"))
        .unwrap_or("")
        .trim_end();
    if first == "#cloud-config" {
        Header::Config
    } else if [
        "#!",
        "#include",
        "#cloud-boothook",
        "#cloud-config-archive",
        "#part-handler",
        "#upstart-job",
        "Content-Type:",
        "MIME-Version:",
    ]
    .iter()
    .any(|start| first.starts_with(start))
    {
        Header::Other
    } else {
        Header::None
    }
}

type Add<'a> = dyn FnMut(Rule, String) + 'a;

pub(super) fn check(kind: Kind, data: Data, add: &mut Add) {
    let Some(text) = data.text() else {
        add(
            Rule::Unreadable,
            "is not base64 of text, perhaps compressed, so it was not checked".into(),
        );
        return;
    };
    if text.trim().is_empty() {
        return;
    }
    formats(&text, add);
    let header = match kind {
        Kind::User => header(&text),
        Kind::Network => Header::Config,
    };
    match header {
        Header::Config => match serde_norway::from_str::<Value>(&text) {
            Ok(parsed) => {
                fields(&parsed, "", add);
                commands(&parsed, add);
            }
            Err(_) => {
                // The parser's message may quote the data.
                add(Rule::Unreadable, "is not valid YAML".into());
                lines(&text, add);
            }
        },
        Header::Other => lines(&text, add),
        Header::None => {
            add(
                Rule::Ignored,
                "has no #cloud-config or other header, so cloud-init does not act on it".into(),
            );
            lines(&text, add);
        }
    }
}

/// What is a credential wherever it stands.
fn formats(text: &str, add: &mut Add) {
    if text.contains("PRIVATE KEY-----") || text.contains("PRIVATE KEY BLOCK-----") {
        add(Rule::PrivateKey, "holds a private key".into());
    }
    // Certificates and public keys are PEM too, and are not secret.
    let mut pem = false;
    let rest: Vec<&str> = text
        .lines()
        .filter(|line| {
            if line.contains("-----BEGIN") {
                pem = true;
            }
            let outside = !pem;
            if line.contains("-----END") {
                pem = false;
            }
            outside
        })
        .collect();
    if holds_credential_format(&rest.join("\n")) {
        add(
            Rule::Credential,
            "holds a token, or a password in a URL".into(),
        );
    }
}

/// A key is shown only if it is plainly a field name.
fn shown(key: &str) -> &str {
    let plain = key.len() <= 40
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b));
    if plain {
        key
    } else {
        "(key)"
    }
}

/// A value written out, not a reference to be filled in.
fn written(value: &Value) -> bool {
    match value {
        Value::Number(_) => true,
        Value::String(s) => !s.is_empty() && !s.starts_with("$(") && !s.starts_with("{{"),
        _ => false,
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Bool(on) => *on,
        Value::String(s) => matches!(s.to_ascii_lowercase().as_str(), "true" | "yes" | "on"),
        _ => false,
    }
}

/// `user:password` lines of `chpasswd.list`, unless the password is to be
/// made up.
fn listed(list: &Value) -> bool {
    let entries: Vec<&str> = match list {
        Value::String(text) => text.lines().collect(),
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    entries.iter().any(|entry| {
        entry
            .split_once(':')
            .is_some_and(|(_, p)| !matches!(p.trim(), "" | "R" | "RANDOM"))
    })
}

fn fields(value: &Value, at: &str, add: &mut Add) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let here = if at.is_empty() {
                    shown(key).to_string()
                } else {
                    format!("{at}.{}", shown(key))
                };
                let name: String = key
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                if name == "sshpwauth" && truthy(value) {
                    add(
                        Rule::SshPasswordAuth,
                        format!("{here} lets SSH log in with a password"),
                    );
                }
                if key == "list" && at == "chpasswd" && listed(value) {
                    add(Rule::Password, format!("{here} sets passwords"));
                }
                // `lock_passwd` says whether a password may be used.
                let password =
                    (name.contains("password") || name.contains("passwd")) && name != "lockpasswd";
                let secret = password || credential_name(key);
                let private = value.as_str().is_some_and(|s| s.contains("PRIVATE KEY"));
                if secret && written(value) && !private {
                    let (rule, what) = if password {
                        (Rule::Password, "sets a password")
                    } else {
                        (Rule::Credential, "holds a credential")
                    };
                    add(rule, format!("{here} {what}"));
                }
                fields(value, &here, add);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                fields(item, &format!("{at}[{i}]"), add);
            }
        }
        _ => {}
    }
}

/// The shell commands and files a cloud-config carries.
fn commands(config: &Value, add: &mut Add) {
    for field in ["runcmd", "bootcmd"] {
        for command in config[field].as_array().into_iter().flatten() {
            let line = match command {
                Value::Array(words) => words
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
                other => other.as_str().unwrap_or("").to_string(),
            };
            lines(&line, add);
        }
    }
    for file in config["write_files"].as_array().into_iter().flatten() {
        let Some(content) = file["content"].as_str() else {
            continue;
        };
        let encoding = file["encoding"].as_str().unwrap_or("").to_ascii_lowercase();
        let text = match encoding.as_str() {
            "" | "text/plain" => Some(content.to_string()),
            "b64" | "base64" => decode(content),
            _ => None,
        };
        match text {
            Some(text) => {
                formats(&text, add);
                lines(&text, add);
            }
            None => add(
                Rule::Unreadable,
                "a write_files entry is compressed or badly encoded, so it was not checked".into(),
            ),
        }
    }
}

/// Text with no structure to go by, a line at a time.
fn lines(text: &str, add: &mut Add) {
    let mut pem = false;
    for line in text.lines().map(str::trim) {
        if line.contains("-----BEGIN") {
            pem = true;
        }
        if pem {
            pem = !line.contains("-----END");
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let words: Vec<&str> = lower.split_whitespace().collect();
        if !lower.starts_with('#')
            && (words
                .windows(2)
                .any(|w| w[0].ends_with("passwordauthentication") && w[1].starts_with("yes"))
                || lower
                    .strip_prefix("ssh_pwauth:")
                    .is_some_and(|v| matches!(v.trim(), "true" | "yes" | "on")))
        {
            add(
                Rule::SshPasswordAuth,
                "turns on SSH login with a password".into(),
            );
        }
        // `echo user:password | chpasswd`.
        if lower.contains("echo ")
            && lower.contains("chpasswd")
            && lower.contains(':')
            && !lower.contains('$')
        {
            add(Rule::Password, "a command sets a password".into());
            continue;
        }
        // Public keys look random, and these two are not passwords.
        let public = ["ssh-rsa ", "ssh-ed25519 ", "ecdsa-sha2-", "ssh-dss "]
            .iter()
            .any(|kind| line.contains(kind));
        if public
            || ["lock_passwd:", "- lock_passwd:", "chpasswd:"]
                .iter()
                .any(|start| lower.starts_with(start))
        {
            continue;
        }
        // `$NAME` and `{{ name }}` are filled in elsewhere.
        let assigned = assignments(&lower).any(|v| !v.starts_with('$') && !v.starts_with("{{"));
        if assigned || holds_opaque_run(line) {
            add(
                Rule::Credential,
                "a line holds what looks like a credential".into(),
            );
        }
    }
}
