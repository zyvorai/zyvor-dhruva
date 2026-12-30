// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Upgrade advisor: what a set of manifests would meet on another release of
//! Kubernetes, and what changed in its `CustomResourceDefinition` schemas.
//!
//! Plain rules over plain objects: no model, no I/O, nothing is applied or
//! deleted. A report without findings is not proof that an upgrade is safe:
//! only built-in APIs in the table, and the definitions given, are checked.

mod apis;
mod crd;
#[cfg(test)]
mod tests;

use serde_json::Value;

use crate::object::ObjectRef;

/// More than anyone reads; a hostile schema must not fill the memory.
const MAX_FINDINGS: usize = 1000;

/// A Kubernetes release to check against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Release {
    minor: u32,
}

impl Release {
    /// `1.32`, `v1.32` or a full version such as `v1.32.4+k3s1`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let minor = text.strip_prefix("1.")?;
        let end = minor
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(minor.len());
        let rest = &minor[end..];
        if !(rest.is_empty() || rest.starts_with(['.', '+', '-'])) {
            return None;
        }
        Some(Self {
            minor: minor[..end].parse().ok()?,
        })
    }
}

impl std::fmt::Display for Release {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "1.{}", self.minor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// The API server would refuse it, or stored data or existing objects may
    /// be lost or become invalid.
    Breaking,
    /// Works, but needs attention or cannot be judged from the manifests.
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub object: String,
    pub message: String,
}

/// The findings, the breaking ones first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    findings: Vec<Finding>,
    truncated: bool,
}

impl Report {
    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    pub fn is_breaking(&self) -> bool {
        self.findings
            .iter()
            .any(|f| f.severity == Severity::Breaking)
    }

    /// Some findings were left out.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    fn add(&mut self, severity: Severity, object: &str, message: String) {
        // Breaking findings must not be crowded out by warnings.
        if self.findings.len() >= MAX_FINDINGS {
            self.truncated = true;
            let warning = self
                .findings
                .iter()
                .rposition(|f| f.severity == Severity::Warning);
            match warning {
                Some(at) if severity == Severity::Breaking => {
                    self.findings.remove(at);
                }
                _ => return,
            }
        }
        self.findings.push(Finding {
            severity,
            object: printable(object),
            message: printable(&message),
        });
    }

    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "breaking": self.is_breaking(),
            "truncated": self.truncated,
            "findings": self.findings.iter().map(|f| serde_json::json!({
                "severity": match f.severity {
                    Severity::Breaking => "breaking",
                    Severity::Warning => "warning",
                },
                "object": f.object,
                "message": f.message,
            })).collect::<Vec<_>>(),
        })
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for finding in &self.findings {
            let severity = match finding.severity {
                Severity::Breaking => "BREAKING",
                Severity::Warning => "warning",
            };
            writeln!(f, "{severity:<9}{}: {}", finding.object, finding.message)?;
        }
        if self.truncated {
            writeln!(f, "More findings were left out.")?;
        }
        let breaking = self
            .findings
            .iter()
            .filter(|x| x.severity == Severity::Breaking)
            .count();
        write!(
            f,
            "{breaking} breaking, {} warning(s)",
            self.findings.len() - breaking
        )
    }
}

/// Text from a repository goes to a terminal: no control characters, and no
/// characters that reorder or hide what is around them.
fn printable(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            let hidden = c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}' | '\u{feff}');
            if hidden {
                c.escape_unicode().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

/// The `CustomResourceDefinition`s among `objects`.
pub fn definitions(objects: &[Value]) -> impl Iterator<Item = &Value> {
    objects.iter().filter(|o| crd::is_definition(o))
}

/// Checks `objects` against `target`, and each definition among them against
/// the one of the same name in `previous`: an earlier commit or the cluster.
pub fn advise(objects: &[Value], previous: &[Value], target: Release) -> Report {
    let mut report = Report::default();
    for object in objects {
        removed_api(object, target, &mut report);
    }
    crd::check(objects, previous, &mut report);
    report.findings.sort_by_key(|f| f.severity);
    report
}

fn removed_api(object: &Value, target: Release, report: &mut Report) {
    let Some(name) = ObjectRef::of(object) else {
        return;
    };
    let Some(api) = apis::find(&name.api_version, &name.kind) else {
        return;
    };
    let removed = api.removed.filter(|r| target.minor >= *r);
    if removed.is_none() && target.minor < api.deprecated {
        return;
    }
    let mut message = match (removed, api.removed) {
        (Some(at), _) => format!("{} is removed in 1.{at}", name.api_version),
        (None, Some(at)) => format!(
            "{} is deprecated since 1.{} and removed in 1.{at}",
            name.api_version, api.deprecated
        ),
        (None, None) => format!(
            "{} {} is deprecated since 1.{}",
            name.api_version, name.kind, api.deprecated
        ),
    };
    // The named replacement may itself be gone by the target.
    let mut api_now = api;
    while let Some((to, _, _)) = api_now.replacement {
        match apis::find(to, &name.kind) {
            Some(next) if next.removed.is_some_and(|r| target.minor >= r) => api_now = next,
            _ => break,
        }
    }
    if let Some((to, kind, since)) = api_now.replacement {
        let kind = kind.map(|k| format!(" {k}")).unwrap_or_default();
        message.push_str(&format!("; use {to}{kind}, available since 1.{since}"));
    }
    if !api_now.note.is_empty() {
        message.push_str(&format!(" ({})", api_now.note));
    }
    let severity = if removed.is_some() {
        Severity::Breaking
    } else {
        Severity::Warning
    };
    report.add(severity, &name.to_string(), message);
}
