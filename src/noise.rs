// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Noise-rule suggestions: fields that show as a change on every plan although
//! the cluster holds the same value in another form.
//!
//! A field is looked at only when the last deployment succeeded with the very
//! value Git still has, and the live object differs all the same. A rule is
//! suggested only for the few cases where the two values mean the same thing;
//! anything else is listed by path and may well be an edit by hand.
//!
//! Nothing here changes the cluster or the plan: the planner does not read
//! rule files. A rule is text for a pull request, with its own test cases,
//! which [`Rule::check`] runs. Secrets are not read at all.

use std::fmt::Write as _;

use serde_json::{json, Value};

use crate::cluster::Cluster;
use crate::diff::{diff, Change, FieldOp, Segment};
use crate::engine::Status;
use crate::flow::{Deployment, FlowError, State};
use crate::object::ObjectRef;
use crate::plan::Manifests;

/// Why two different values count as the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Equivalence {
    /// The same amount written differently, such as `1000m` and `1`.
    Quantity,
    /// An empty map or list that the server drops.
    EmptyIsAbsent,
    /// A `false` that the server drops.
    FalseIsAbsent,
}

/// Built-in fields for which an empty map or list means the same as none.
/// Selectors, volume sources and policy rules are left out on purpose.
const EMPTY_MEANS_ABSENT: &[&str] = &[
    "args",
    "command",
    "env",
    "envFrom",
    "imagePullSecrets",
    "initContainers",
    "limits",
    "nodeSelector",
    "ports",
    "requests",
    "resources",
    "securityContext",
    "strategy",
    "tolerations",
    "volumeMounts",
    "volumes",
];

/// Built-in booleans for which absent means `false`. Many others default to
/// `true` when absent, so this list only grows by checking the API type.
const FALSE_MEANS_ABSENT: &[&str] = &[
    "hostIPC",
    "hostNetwork",
    "hostPID",
    "paused",
    "readOnly",
    "stdin",
    "stdinOnce",
    "tty",
];

impl Equivalence {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quantity => "quantity",
            Self::EmptyIsAbsent => "emptyIsAbsent",
            Self::FalseIsAbsent => "falseIsAbsent",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [Self::Quantity, Self::EmptyIsAbsent, Self::FalseIsAbsent]
            .into_iter()
            .find(|e| e.as_str() == text)
    }

    /// Whether `git` and `live` mean the same. `null` is an absent field.
    pub fn same(self, git: &Value, live: &Value) -> bool {
        match self {
            Self::Quantity => {
                matches!((quantity(git), quantity(live)), (Some(a), Some(b)) if a == b)
            }
            Self::EmptyIsAbsent => empty(git) && live.is_null(),
            Self::FalseIsAbsent => *git == Value::Bool(false) && live.is_null(),
        }
    }

    /// Whether a rule of this sort may be written for this field at all.
    fn fits(self, group: &str, kind: &str, path: &[Segment]) -> bool {
        if kind == "Secret" {
            return false;
        }
        let key = |back: usize| match path.len().checked_sub(back + 1).map(|i| &path[i]) {
            Some(Segment::Key(k)) => k.as_str(),
            _ => "",
        };
        let built_in = matches!(group, "" | "apps" | "batch");
        match self {
            Self::Quantity => {
                matches!(key(1), "requests" | "limits") && !key(0).is_empty()
                    || kind == "ResourceQuota" && group.is_empty() && key(1) == "hard"
                    || group == "kubevirt.io" && key(1) == "memory" && key(0) == "guest"
                    || key(1) == "emptyDir" && key(0) == "sizeLimit"
            }
            Self::EmptyIsAbsent => {
                matches!(key(0), "annotations" | "labels") && key(1) == "metadata"
                    || built_in && EMPTY_MEANS_ABSENT.contains(&key(0))
            }
            Self::FalseIsAbsent => built_in && FALSE_MEANS_ABSENT.contains(&key(0)),
        }
    }
}

fn empty(value: &Value) -> bool {
    value.as_object().is_some_and(serde_json::Map::is_empty)
        || value.as_array().is_some_and(Vec::is_empty)
}

/// A Kubernetes quantity in billionths. `None` for anything else, and for an
/// amount too fine or too large to hold exactly.
fn quantity(value: &Value) -> Option<i128> {
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(&text)),
    };
    let end = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, suffix) = text.split_at(end);
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.len() + fraction.len() == 0 || fraction.contains('.') {
        return None;
    }
    let ten = |power: u32| 10_i128.checked_pow(power);
    let scale: i128 = match suffix {
        "n" => 1,
        "u" => ten(3)?,
        "m" => ten(6)?,
        "" => ten(9)?,
        "k" => ten(12)?,
        "M" => ten(15)?,
        "G" => ten(18)?,
        "T" => ten(21)?,
        "P" => ten(24)?,
        "E" => ten(27)?,
        "Ki" => ten(9)? << 10,
        "Mi" => ten(9)? << 20,
        "Gi" => ten(9)? << 30,
        "Ti" => ten(9)? << 40,
        "Pi" => ten(9)? << 50,
        "Ei" => ten(9)? << 60,
        _ => {
            let power: i32 = suffix.strip_prefix(['e', 'E'])?.parse().ok()?;
            ten(u32::try_from(power.checked_add(9)?).ok()?)?
        }
    };
    let digits: i128 = format!("{whole}{fraction}").parse().ok()?;
    let product = digits.checked_mul(scale)?;
    let divisor = ten(u32::try_from(fraction.len()).ok()?)?;
    (product % divisor == 0).then(|| {
        let amount = product / divisor;
        if negative {
            -amount
        } else {
            amount
        }
    })
}

/// A suggested rule for one field of one kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub group: String,
    pub kind: String,
    pub path: Vec<Segment>,
    pub equivalence: Equivalence,
    /// `(git, live)` pairs the rule must treat as the same.
    pub same: Vec<(Value, Value)>,
    /// `(git, live)` pairs it must still report.
    pub different: Vec<(Value, Value)>,
}

impl Rule {
    /// The test of the rule: it fits its field, has cases of both sorts, and
    /// every case comes out as it says.
    pub fn check(&self) -> Result<(), String> {
        if !self.equivalence.fits(&self.group, &self.kind, &self.path) {
            return Err(format!(
                "{} is not safe for {} of {}",
                self.equivalence.as_str(),
                shown(&self.path),
                printable(&self.kind)
            ));
        }
        if self.same.is_empty() || self.different.is_empty() {
            return Err("a rule needs both `same` and `different` cases".into());
        }
        let wrong = |cases: &[(Value, Value)], expected: bool| {
            cases
                .iter()
                .find(|(git, live)| self.equivalence.same(git, live) != expected)
                .map(|(git, live)| {
                    let word = if expected { "same" } else { "different" };
                    format!("{git} and {live} are not {word}")
                })
        };
        match wrong(&self.same, true).or_else(|| wrong(&self.different, false)) {
            Some(failure) => Err(failure),
            None => Ok(()),
        }
    }

    pub fn to_json(&self) -> Value {
        let path: Vec<Value> = self
            .path
            .iter()
            .map(|s| match s {
                Segment::Key(k) => json!({ "key": k }),
                Segment::Item(n) => json!({ "item": n }),
                Segment::Index(i) => json!({ "index": i }),
            })
            .collect();
        json!({
            "version": 1,
            "group": self.group,
            "kind": self.kind,
            "path": path,
            "equivalence": self.equivalence.as_str(),
            "test": {"same": self.same, "different": self.different},
        })
    }

    /// Reads what [`Rule::to_json`] wrote. It does not run [`Rule::check`].
    pub fn from_json(value: &Value) -> Result<Self, String> {
        let bad = |what: &str| format!("the rule has no usable `{what}`");
        if value["version"] != 1 {
            return Err(bad("version"));
        }
        let text = |key: &str| value[key].as_str().map(str::to_string).ok_or(bad(key));
        let path = value["path"]
            .as_array()
            .ok_or(bad("path"))?
            .iter()
            .map(|s| {
                if let Some(k) = s["key"].as_str() {
                    Ok(Segment::Key(k.into()))
                } else if let Some(n) = s["item"].as_str() {
                    Ok(Segment::Item(n.into()))
                } else {
                    let index = s["index"].as_u64().and_then(|i| usize::try_from(i).ok());
                    index.map(Segment::Index).ok_or(bad("path"))
                }
            })
            .collect::<Result<_, _>>()?;
        let cases = |key: &str| -> Result<Vec<(Value, Value)>, String> {
            serde_json::from_value(value["test"][key].clone()).map_err(|_| bad(key))
        };
        Ok(Self {
            group: text("group")?,
            kind: text("kind")?,
            path,
            equivalence: Equivalence::parse(&text("equivalence")?).ok_or(bad("equivalence"))?,
            same: cases("same")?,
            different: cases("different")?,
        })
    }

    /// What to change in Git to be rid of the noise without any rule.
    pub fn git_fix(&self) -> String {
        let path = shown(&self.path);
        match (self.equivalence, self.same.first()) {
            (Equivalence::Quantity, Some((git, live))) => {
                format!("in Git, write {path} as {live} instead of {git}")
            }
            _ => format!("in Git, remove {path}"),
        }
    }
}

/// One repeated difference that a rule would explain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub object: ObjectRef,
    pub rule: Rule,
}

#[derive(Debug, Default)]
pub struct Report {
    pub suggestions: Vec<Suggestion>,
    /// Repeated differences no rule is offered for: the object and the field.
    pub unexplained: Vec<(ObjectRef, String)>,
    /// Secrets, which are not read.
    pub skipped_secrets: usize,
    /// The last deployment did not succeed, so nothing counts as repeated.
    pub no_successful_deployment: bool,
}

/// Compares the commit with the cluster. Only reads objects the policy allows.
pub async fn analyse<C: Cluster>(
    cluster: &C,
    deployment: &Deployment<'_>,
    state: &State,
) -> Result<Report, FlowError> {
    let manifests =
        Manifests::parse(&[deployment.yaml], &deployment.plan_options).map_err(FlowError::Plan)?;
    for object in manifests.objects() {
        deployment.policy.check(object).map_err(FlowError::Policy)?;
    }
    let mut report = Report::default();
    let succeeded = state
        .record
        .as_ref()
        .is_some_and(|r| r.status == Status::Succeeded);
    if !succeeded {
        report.no_successful_deployment = true;
        return Ok(report);
    }
    for desired in manifests.objects() {
        let Some(target) = ObjectRef::of(desired) else {
            continue;
        };
        if target.kind == "Secret" && group(&target.api_version).is_empty() {
            report.skipped_secrets += 1;
            continue;
        }
        let Some(last) = state.last.iter().find(|o| identifies(o, &target)) else {
            continue;
        };
        let live = cluster
            .get(&target)
            .await
            .map_err(|e| FlowError::Cluster(e.0))?;
        if let Some(live) = live {
            compare(&target, last, desired, &live, &mut report);
        }
    }
    Ok(report)
}

fn compare(target: &ObjectRef, last: &Value, desired: &Value, live: &Value, report: &mut Report) {
    let Change::Update(fields) = diff(Some(last), desired, Some(live)) else {
        return;
    };
    let group = group(&target.api_version);
    for field in fields {
        let FieldOp::Set(git) = &field.op else {
            continue;
        };
        // Changed in Git since it was applied: an ordinary pending change.
        if at(last, &field.segments) != Some(git) {
            continue;
        }
        let now = at(live, &field.segments).unwrap_or(&Value::Null);
        let found = [
            Equivalence::Quantity,
            Equivalence::EmptyIsAbsent,
            Equivalence::FalseIsAbsent,
        ]
        .into_iter()
        .find(|e| e.fits(group, &target.kind, &field.segments) && e.same(git, now));
        match found {
            Some(equivalence) => report.suggestions.push(Suggestion {
                object: target.clone(),
                rule: Rule {
                    group: group.into(),
                    kind: target.kind.clone(),
                    path: field.segments.clone(),
                    equivalence,
                    same: vec![(git.clone(), now.clone())],
                    different: counterexamples(equivalence, git),
                },
            }),
            None => report
                .unexplained
                .push((target.clone(), shown(public(&field.segments)))),
        }
    }
}

fn counterexamples(equivalence: Equivalence, git: &Value) -> Vec<(Value, Value)> {
    match equivalence {
        Equivalence::Quantity => {
            // Twice the amount, or one for zero.
            let other = match quantity(git) {
                Some(0) | None => "1".to_string(),
                Some(n) => format!("{}n", n.saturating_mul(2)),
            };
            vec![(git.clone(), other.into()), (git.clone(), Value::Null)]
        }
        Equivalence::EmptyIsAbsent => {
            let filled = if git.is_array() {
                json!(["x"])
            } else {
                json!({"x": "y"})
            };
            vec![(git.clone(), filled.clone()), (filled, Value::Null)]
        }
        Equivalence::FalseIsAbsent => vec![
            (git.clone(), Value::Bool(true)),
            (Value::Bool(true), Value::Null),
        ],
    }
}

fn group(api_version: &str) -> &str {
    api_version.rsplit_once('/').map_or("", |(group, _)| group)
}

/// The same object, whatever its version.
fn identifies(object: &Value, target: &ObjectRef) -> bool {
    ObjectRef::of(object).is_some_and(|o| {
        group(&o.api_version) == group(&target.api_version)
            && o.kind == target.kind
            && o.namespace == target.namespace
            && o.name == target.name
    })
}

fn at<'a>(value: &'a Value, path: &[Segment]) -> Option<&'a Value> {
    path.iter().try_fold(value, |v, segment| match segment {
        Segment::Key(k) => v.get(k),
        Segment::Index(i) => v.get(i),
        Segment::Item(name) => v.as_array()?.iter().find(|i| i["name"] == name.as_str()),
    })
}

/// The path up to where private data starts, so nothing inside it is named.
fn public(path: &[Segment]) -> &[Segment] {
    let private = |s: &Segment| {
        let Segment::Key(k) = s else { return false };
        let plain: String = k
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        ["cloudinit", "userdata", "networkdata", "lastapplied"]
            .iter()
            .any(|p| plain.contains(p))
    };
    match path.iter().position(private) {
        Some(i) => &path[..=i],
        None => path,
    }
}

/// Keys come from the repository: keep them from steering the terminal.
fn printable(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                vec![c]
            } else {
                c.escape_unicode().collect()
            }
        })
        .collect()
}

fn shown(path: &[Segment]) -> String {
    printable(&crate::diff::render(path))
}

impl Report {
    /// Each rule once, however many objects show it.
    pub fn rules(&self) -> Vec<&Rule> {
        let mut out: Vec<&Rule> = Vec::new();
        for suggestion in &self.suggestions {
            let rule = &suggestion.rule;
            let known = out.iter().any(|r| {
                (&r.group, &r.kind, &r.path, r.equivalence)
                    == (&rule.group, &rule.kind, &rule.path, rule.equivalence)
            });
            if !known {
                out.push(rule);
            }
        }
        out
    }

    pub fn to_json(&self) -> Value {
        json!({
            "noSuccessfulDeployment": self.no_successful_deployment,
            "suggestions": self.suggestions.iter().map(|s| json!({
                "object": s.object.to_string(),
                "gitFix": s.rule.git_fix(),
                "rule": s.rule.to_json(),
            })).collect::<Vec<_>>(),
            "unexplained": self.unexplained.iter().map(|(object, path)| json!({
                "object": object.to_string(), "path": path,
            })).collect::<Vec<_>>(),
            "skippedSecrets": self.skipped_secrets,
        })
    }

    pub fn text(&self) -> String {
        if self.no_successful_deployment {
            return "The last deployment did not succeed, or there is none: no difference \
                    can be called repeated.\n"
                .into();
        }
        let mut out = String::new();
        for s in &self.suggestions {
            let _ = writeln!(
                out,
                "noise     {}  {}  ({})\n          {}",
                printable(&s.object.to_string()),
                shown(&s.rule.path),
                s.rule.equivalence.as_str(),
                s.rule.git_fix()
            );
        }
        for (object, path) in &self.unexplained {
            let _ = writeln!(
                out,
                "no rule   {}  {path}  (may be an edit by hand; see the plan)",
                printable(&object.to_string())
            );
        }
        let _ = writeln!(
            out,
            "{} rule(s) suggested, {} difference(s) unexplained, {} Secret(s) not read. \
             Nothing was changed.",
            self.rules().len(),
            self.unexplained.len(),
            self.skipped_secrets
        );
        out
    }

    /// Writes each rule to a new file in `directory`, for review. An existing
    /// file is never overwritten.
    pub fn write_rules(&self, directory: &std::path::Path) -> std::io::Result<Vec<String>> {
        use std::io::Write as _;
        std::fs::create_dir_all(directory)?;
        let mut written = Vec::new();
        let mut number = 0;
        for rule in self.rules() {
            let kind: String = rule
                .kind
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .collect();
            let (mut file, path) = loop {
                number += 1;
                let path = directory.join(format!("{}-{number}.json", kind.to_ascii_lowercase()));
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                {
                    Ok(file) => break (file, path),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            };
            writeln!(file, "{:#}", rule.to_json())?;
            written.push(path.display().to_string());
        }
        Ok(written)
    }
}

#[cfg(test)]
mod tests;
