// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! A timeline of an application: its deployments and the Kubernetes events of
//! its objects, in order of time. Nothing is changed.
//!
//! An event that began during a deployment, or soon after it, says so. That is
//! **correlation by time only, not cause**, and every output says it.
//!
//! Event text is written by the cluster and its workloads, so it is untrusted:
//! known Secret values and cloud-init data are removed, control characters are
//! replaced and long text is cut. Only values of the manifests still tracked
//! are known.

#[cfg(feature = "kube")]
mod events;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::future::Future;

use serde_json::{json, Value};

use crate::cluster::ClusterError;
use crate::engine::redact::Redactor;
use crate::flow::{State, Summary};
use crate::object::ObjectRef;

#[cfg(feature = "kube")]
pub use events::KubeEvents;

/// Said with every timeline.
pub const CAUTION: &str = "Events are placed beside deployments by time alone. This is \
    correlation, not cause. Deployment times come from the machine that applied and event \
    times from the cluster, so clock differences shift them. Kubernetes keeps events only \
    briefly (one hour by default): no events is not evidence that nothing happened.";

const LONGEST_MESSAGE: usize = 300;

/// The events of one namespace.
#[derive(Debug, Default)]
pub struct Listing {
    /// Core `v1` Event objects.
    pub events: Vec<Value>,
    /// There were more than were read.
    pub truncated: bool,
}

/// Where events are read from.
pub trait EventSource: Send + Sync {
    fn events(&self, namespace: &str)
        -> impl Future<Output = Result<Listing, ClusterError>> + Send;
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// How long after a deployment ends an event may begin and still be shown
    /// with it, in seconds.
    pub window: u64,
    /// Show `Normal` events too, not only warnings.
    pub all: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            window: 900,
            all: false,
        }
    }
}

/// How the object of an event belongs to the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Relation {
    /// The application applied this object.
    Tracked,
    /// The name has the form Kubernetes gives to what this object creates. A
    /// guess from the name; ownership is not checked.
    NameOf(ObjectRef),
}

/// When an event began, compared with a deployment. Never a cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Correlation {
    pub commit: String,
    /// Seconds after that deployment ended; `None` if it began while it ran.
    pub after: Option<u64>,
    /// Earlier deployments close enough to be shown with it as well.
    pub others: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub object: ObjectRef,
    pub relation: Relation,
    pub warning: bool,
    pub reason: String,
    pub message: String,
    pub count: u64,
    /// Unix seconds.
    pub first: Option<u64>,
    pub last: Option<u64>,
    pub correlation: Option<Correlation>,
}

#[derive(Debug, Clone, Default)]
pub struct Timeline {
    pub app: String,
    /// Oldest first.
    pub deployments: Vec<Summary>,
    /// Oldest first, by when they began.
    pub events: Vec<Event>,
    /// What could not be read.
    pub gaps: Vec<String>,
}

/// Reads the events of the namespaces the application has objects in. A
/// namespace that cannot be read is reported as a gap.
pub async fn timeline<E: EventSource>(
    source: &E,
    app: &str,
    state: &State,
    options: Options,
) -> Timeline {
    let mut events = Vec::new();
    let mut gaps = Vec::new();
    for namespace in namespaces(state) {
        match source.events(&namespace).await {
            Ok(listing) => {
                if listing.truncated {
                    gaps.push(format!(
                        "namespace {namespace}: too many events, only some were read"
                    ));
                }
                events.extend(listing.events);
            }
            Err(e) => gaps.push(format!(
                "namespace {namespace}: events could not be read: {}",
                safe(&redactor(state).clean(&e.0))
            )),
        }
    }
    let mut timeline = build(app, state, &events, options);
    timeline.gaps = gaps;
    timeline
}

/// The objects the application tracks now or touched in its latest run.
fn objects(state: &State) -> Vec<ObjectRef> {
    let mut out: Vec<ObjectRef> = state.last.iter().filter_map(ObjectRef::of).collect();
    if let Some(record) = &state.record {
        out.extend(record.applied.iter().map(|a| a.object.clone()));
        out.extend(record.results.iter().map(|r| r.object.clone()));
    }
    out
}

/// Events of cluster-scoped objects are kept in `default`.
fn namespaces(state: &State) -> BTreeSet<String> {
    objects(state)
        .into_iter()
        .map(|o| match o.namespace.is_empty() {
            true => "default".to_string(),
            false => o.namespace,
        })
        .collect()
}

fn redactor(state: &State) -> Redactor {
    let mut redactor = Redactor::default();
    state.last.iter().for_each(|o| redactor.learn(o));
    redactor
}

/// Puts events beside the deployments of `state`.
pub fn build(app: &str, state: &State, events: &[Value], options: Options) -> Timeline {
    let objects = objects(state);
    let redactor = redactor(state);
    let mut out: Vec<Event> = events
        .iter()
        .filter_map(|raw| event(raw, &objects, &redactor))
        .filter(|e| options.all || e.warning)
        .collect();
    for e in &mut out {
        e.correlation = e
            .first
            .and_then(|at| correlate(at, &state.history, options.window));
    }
    out.sort_by(|a, b| {
        (a.first, &a.object.name, &a.reason).cmp(&(b.first, &b.object.name, &b.reason))
    });
    let deployments = state
        .history
        .iter()
        .map(|s| Summary {
            error: s.error.as_deref().map(|e| safe(&redactor.clean(e))),
            commit: safe(&s.commit),
            status: safe(&s.status),
            ..s.clone()
        })
        .collect();
    Timeline {
        app: app.to_string(),
        deployments,
        events: out,
        gaps: Vec::new(),
    }
}

/// The deployment an event that began at `at` is shown with: the last one to
/// start before it, if it was still running or ended at most `window` before.
/// A run that ended before its first change has no start and is never chosen.
fn correlate(at: u64, history: &[Summary], window: u64) -> Option<Correlation> {
    // `Some(None)` is during, `Some(Some(n))` is n seconds after.
    let near = |s: &Summary| -> Option<Option<u64>> {
        let started = s.started.filter(|started| *started <= at)?;
        match s.finished {
            Some(finished) if at <= finished => Some(None),
            Some(finished) => (at - finished <= window).then_some(Some(at - finished)),
            // Never finished: it may have died, so it does not run for ever.
            None => (at - started <= window).then_some(None),
        }
    };
    let latest = history
        .iter()
        .filter(|s| s.started.is_some_and(|started| started <= at))
        .max_by_key(|s| s.started)?;
    let after = near(latest)?;
    Some(Correlation {
        commit: safe(&latest.commit),
        after,
        others: history.iter().filter(|s| near(s).is_some()).count() - 1,
    })
}

fn event(raw: &Value, objects: &[ObjectRef], redactor: &Redactor) -> Option<Event> {
    let text = |pointer: &str| raw.pointer(pointer).and_then(Value::as_str).unwrap_or("");
    let object = ObjectRef {
        api_version: text("/involvedObject/apiVersion").to_string(),
        kind: text("/involvedObject/kind").to_string(),
        namespace: text("/involvedObject/namespace").to_string(),
        name: text("/involvedObject/name").to_string(),
    };
    let relation = relation(&object, objects)?;
    let time = |pointers: &[&str]| pointers.iter().find_map(|p| seconds(text(p)));
    let first = time(&[
        "/firstTimestamp",
        "/eventTime",
        "/metadata/creationTimestamp",
    ]);
    let last = time(&["/series/lastObservedTime", "/lastTimestamp", "/eventTime"]);
    let count = ["/series/count", "/count"]
        .iter()
        .find_map(|p| raw.pointer(p).and_then(Value::as_u64))
        .unwrap_or(1);
    // Withheld for anything called a Secret: the apiVersion may be left out.
    let message = if object.kind == "Secret" {
        "withheld, because this is about a Secret".to_string()
    } else {
        redactor.clean(text("/message"))
    };
    Some(Event {
        relation,
        warning: text("/type") == "Warning",
        reason: safe(&redactor.clean(text("/reason"))),
        message: safe(&message),
        count,
        first,
        last: last.max(first),
        correlation: None,
        object: ObjectRef {
            api_version: safe(&object.api_version),
            kind: safe(&object.kind),
            namespace: safe(&object.namespace),
            name: safe(&object.name),
        },
    })
}

/// One line without control or direction characters, and not too long.
fn safe(text: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let mut chars = text.chars().map(|c| if hidden(c) { ' ' } else { c });
    let mut out: String = chars.by_ref().take(LONGEST_MESSAGE).collect();
    if chars.next().is_some() {
        out.push_str("...");
    }
    out
}

fn group(api_version: &str) -> &str {
    api_version.rsplit_once('/').map_or("", |(group, _)| group)
}

fn relation(found: &ObjectRef, objects: &[ObjectRef]) -> Option<Relation> {
    // Some reporters leave the apiVersion out.
    let same_group = |o: &ObjectRef| {
        found.api_version.is_empty() || group(&o.api_version) == group(&found.api_version)
    };
    let exact = objects.iter().any(|o| {
        o.kind == found.kind
            && o.namespace == found.namespace
            && o.name == found.name
            && same_group(o)
    });
    if exact {
        return Some(Relation::Tracked);
    }
    objects
        .iter()
        .filter(|o| o.namespace == found.namespace && named_after(found, o))
        // `web-api` rather than `web` for `web-api-...`.
        .max_by_key(|o| o.name.len())
        .map(|o| Relation::NameOf(o.clone()))
}

fn named_after(found: &ObjectRef, owner: &ObjectRef) -> bool {
    let name = owner.name.as_str();
    let found_name = found.name.as_str();
    // What follows `<owner>-`, split at hyphens.
    let tail: Vec<&str> = found_name
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('-'))
        .map_or_else(Vec::new, |rest| rest.split('-').collect());
    let plain = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    let random = |s: &str| s.len() == 5 && plain(s);
    let hash = |s: &str| (6..=10).contains(&s.len()) && plain(s);
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let launcher = || {
        found_name
            .strip_prefix("virt-launcher-")
            .and_then(|rest| rest.strip_prefix(name))
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(random)
    };
    match (owner.kind.as_str(), found.kind.as_str(), tail.as_slice()) {
        ("Deployment", "ReplicaSet", [h]) => hash(h),
        ("Deployment", "Pod", [h, r]) => hash(h) && random(r),
        ("StatefulSet", "Pod", [n]) | ("CronJob", "Job", [n]) => number(n),
        ("DaemonSet" | "Job", "Pod", [r]) => random(r),
        ("CronJob", "Pod", [n, r]) => number(n) && random(r),
        ("VirtualMachine" | "VirtualMachineInstance", "Pod", _) => launcher(),
        ("VirtualMachine", "VirtualMachineInstance", _)
        | ("DataVolume", "PersistentVolumeClaim", _) => found_name == name,
        _ => false,
    }
}

/// Unix seconds of an RFC 3339 time, as Kubernetes writes them.
fn seconds(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    let number = |from: usize, to: usize| -> Option<i64> {
        let digits = b.get(from..to)?;
        digits.iter().try_fold(0, |n, d| {
            d.is_ascii_digit().then(|| n * 10 + i64::from(d - b'0'))
        })
    };
    let at = |i: usize, c: u8| (b.get(i) == Some(&c)).then_some(());
    at(4, b'-')?;
    at(7, b'-')?;
    at(10, b'T')?;
    at(13, b':')?;
    at(16, b':')?;
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    let mut zone = 19;
    if b.get(zone) == Some(&b'.') {
        zone += 1;
        while b.get(zone).is_some_and(u8::is_ascii_digit) {
            zone += 1;
        }
    }
    let offset = match b.get(zone..)? {
        b"Z" => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let value = number(zone + 1, zone + 3)? * 3600 + number(zone + 4, zone + 6)? * 60;
            if *sign == b'+' {
                value
            } else {
                -value
            }
        }
        _ => return None,
    };
    // Days since 1970-01-01, counting years from March.
    let y = if month <= 2 { year - 1 } else { year };
    let of_era = y.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days =
        y.div_euclid(400) * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second - offset).ok()
}

/// `seconds` backwards, in UTC.
pub(crate) fn rfc3339(time: u64) -> String {
    let (days, rest) = ((time / 86_400) as i64 + 719_468, time % 86_400);
    let of_era = days.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let from_march = (5 * of_year + 2) / 153;
    let day = of_year - (153 * from_march + 2) / 5 + 1;
    let month = (from_march + 2) % 12 + 1;
    let year = year_of_era + days.div_euclid(146_097) * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

pub(crate) fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

const UNKNOWN: &str = "time unknown        ";

fn when(time: Option<u64>) -> String {
    time.map_or_else(|| UNKNOWN.to_string(), rfc3339)
}

impl Timeline {
    pub fn to_json(&self) -> Value {
        let time = |t: Option<u64>| t.map(rfc3339);
        let deployments: Vec<Value> = self
            .deployments
            .iter()
            .map(|d| {
                json!({"commit": d.commit, "status": d.status, "error": d.error,
                    "started": time(d.started), "finished": time(d.finished)})
            })
            .collect();
        let events: Vec<Value> = self
            .events
            .iter()
            .map(|e| {
                let (relation, owner) = match &e.relation {
                    Relation::Tracked => ("tracked", None),
                    Relation::NameOf(owner) => ("nameOnly", Some(owner.to_string())),
                };
                let correlation = e.correlation.as_ref().map(|c| {
                    json!({"basis": "time only, not cause", "commit": c.commit,
                        "during": c.after.is_none(), "secondsAfter": c.after,
                        "otherDeploymentsNearby": c.others})
                });
                json!({"object": e.object.to_string(), "relation": relation,
                    "namedAfter": owner, "type": if e.warning { "Warning" } else { "Normal" },
                    "reason": e.reason, "message": e.message, "count": e.count,
                    "first": time(e.first), "last": time(e.last),
                    "correlation": correlation})
            })
            .collect();
        json!({"app": self.app, "caution": CAUTION, "gaps": self.gaps,
            "deployments": deployments, "events": events})
    }

    pub fn to_text(&self) -> String {
        // Deployments before events of the same second; unknown times first.
        let mut lines: BTreeMap<(Option<u64>, u8, usize), String> = BTreeMap::new();
        for (i, d) in self.deployments.iter().enumerate() {
            let at = d.started.or(d.finished);
            let mut line = format!("{}  deploy  {}  {}", when(at), short(&d.commit), d.status);
            match (d.started, d.finished) {
                (Some(from), Some(to)) => {
                    let _ = write!(line, "  ({}s)", to.saturating_sub(from));
                }
                (None, Some(_)) => line.push_str("  (no change was started)"),
                _ => {}
            }
            if let Some(error) = &d.error {
                let _ = write!(line, "\n    {error}");
            }
            lines.insert((at, 0, i), line);
        }
        for (i, e) in self.events.iter().enumerate() {
            let kind = if e.warning { "Warning" } else { "Normal" };
            let mut line = format!("{}  {kind:<7} {}  {}", when(e.first), e.reason, e.object);
            if let Relation::NameOf(owner) = &e.relation {
                let _ = write!(line, "  (by name, from {owner})");
            }
            if e.count > 1 {
                let _ = write!(line, "  x{}, last {}", e.count, when(e.last));
            }
            let _ = write!(line, "\n    {}", e.message);
            if let Some(c) = &e.correlation {
                let timing = match c.after {
                    None => "while".to_string(),
                    Some(after) => format!("{after}s after"),
                };
                let _ = write!(
                    line,
                    "\n    began {timing} {} was deployed (correlation, not cause)",
                    short(&c.commit)
                );
                if c.others > 0 {
                    let _ = write!(line, "; {} more deployment(s) nearby", c.others);
                }
            }
            lines.insert((e.first, 1, i), line);
        }
        let mut out = format!("{CAUTION}\n\n");
        for gap in &self.gaps {
            let _ = writeln!(out, "incomplete: {gap}");
        }
        if self.deployments.is_empty() {
            let _ = writeln!(out, "no history for {}", self.app);
        }
        for line in lines.values() {
            let _ = writeln!(out, "{line}");
        }
        out
    }
}
