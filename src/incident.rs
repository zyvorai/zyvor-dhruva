// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! A Markdown draft of an incident report, from an application's timeline,
//! history, status and explanation. No model, and nothing is published: the
//! draft is for a person to check, finish and share.
//!
//! The same evidence always gives the same text. Events are beside deployments
//! by time alone, which is **correlation, not cause**; impact, root cause and
//! actions are left for a person to write.
//!
//! Everything taken from Git or the cluster is written as a code span, so it
//! cannot add Markdown, HTML, links or mentions, with hidden characters shown
//! escaped. As in [`crate::advice`], text that looks as if it holds a
//! credential is withheld whole, which cannot recognise every secret.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::advice::{holds_credential_format, looks_secret, WITHHELD};
use crate::flow::{AppStatus, Explanation, ObjectState};
use crate::health::Health;
use crate::term;
use crate::timeline::{rfc3339, short, Relation, Timeline, CAUTION};

/// Events, and objects, listed at most. The rest are counted.
const MOST: usize = 100;

/// No source cuts text shorter than this, so a shorter `...` is its own.
const SHORTEST_CUT: usize = 300;

const TO_WRITE: &str = "_To be written by a person._";

/// What a draft is made from. A part that could not be read holds why.
#[derive(Debug)]
pub struct Evidence<'a> {
    /// Also the deployment history.
    pub timeline: &'a Timeline,
    pub status: Result<&'a AppStatus, String>,
    pub explanation: Result<&'a Explanation, String>,
    /// The window the timeline was made with, in seconds.
    pub window: u64,
    /// Unix seconds.
    pub made_at: u64,
}

/// A code span that nothing inside can end.
fn code(text: &str) -> String {
    let text = term::line(text);
    if text.is_empty() {
        return "(empty)".into();
    }
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let edge = |c: char| c == '`' || c == ' ';
    let pad = if text.starts_with(edge) || text.ends_with(edge) {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// Free text from the cluster or Git.
fn quoted(text: &str) -> String {
    // Text cut by its source may end in part of a credential, too short to be
    // recognised, so the word that was cut is dropped.
    let cut;
    let long = text.len() >= SHORTEST_CUT;
    let text = match text.strip_suffix("...").filter(|_| long) {
        Some(start) => {
            let whole = start.rfind(char::is_whitespace).unwrap_or(0);
            cut = format!("{} ...", start[..whole].trim_end());
            // The check is on what was there, not only on what is left.
            if looks_secret(text) {
                text
            } else {
                &cut
            }
        }
        None => text,
    };
    if looks_secret(text) {
        WITHHELD.into()
    } else {
        code(text)
    }
}

/// Object names, field paths and commit IDs, which would look like keys in free
/// text. Only unmistakable credential formats withhold them.
fn named(text: &str) -> String {
    if holds_credential_format(text) {
        WITHHELD.into()
    } else {
        code(text)
    }
}

fn when(time: Option<u64>) -> String {
    time.map_or_else(|| "time unknown".into(), rfc3339)
}

fn left_out(out: &mut String, count: usize, what: &str) {
    if count > 0 {
        let _ = writeln!(out, "- {count} more {what} left out of this draft");
    }
}

/// The draft, as Markdown.
pub fn draft(evidence: &Evidence<'_>) -> String {
    let timeline = evidence.timeline;
    let mut out = format!("# Incident report draft: {}\n\n", named(&timeline.app));
    let _ = writeln!(
        out,
        "> **Draft, not published.** Put together by fixed rules, without a model, from what \
         dhruva recorded and what the cluster said at {}. Check every line, remove what \
         should not be shared and publish it yourself. Quoted text comes from Git and the \
         cluster: it is untrusted, and may hold secrets this tool does not recognise.\n>\n\
         > **Correlation is not cause.** {CAUTION}\n",
        rfc3339(evidence.made_at)
    );
    summary(evidence, &mut out);
    let _ = writeln!(out, "\n## Impact\n\n{TO_WRITE}");
    let _ = writeln!(
        out,
        "\n## Root cause\n\n{TO_WRITE} Nothing in this draft establishes a cause."
    );
    events(evidence, &mut out);
    history(timeline, &mut out);
    status(evidence, &mut out);
    explanation(evidence, &mut out);
    gaps(evidence, &mut out);
    let _ = writeln!(out, "\n## Follow-up actions\n\n{TO_WRITE}");
    out
}

fn summary(evidence: &Evidence<'_>, out: &mut String) {
    let timeline = evidence.timeline;
    let _ = writeln!(out, "## Summary\n");
    if let Ok(status) = &evidence.status {
        let applied = status.applied.as_deref().map_or("none".into(), named);
        let _ = writeln!(out, "- Applied commit: {applied}");
    }
    match timeline.deployments.last() {
        Some(d) => {
            let _ = writeln!(
                out,
                "- Latest run: {} of {}",
                named(&d.status),
                named(&d.commit)
            );
        }
        None => {
            let _ = writeln!(out, "- Latest run: none recorded");
        }
    }
    let failed = timeline.deployments.iter().filter(|d| d.status == "failed");
    let _ = writeln!(
        out,
        "- Deployments in the history: {}, of which failed: {}",
        timeline.deployments.len(),
        failed.count()
    );
    let warnings = timeline.events.iter().filter(|e| e.warning);
    let near = warnings.clone().filter(|e| e.correlation.is_some());
    let _ = writeln!(
        out,
        "- Warning events read: {}, of which began during a deployment or within {}s after \
         one (correlation, not cause): {}",
        warnings.count(),
        evidence.window,
        near.count()
    );
}

/// Deployments and events together, oldest first.
fn events(evidence: &Evidence<'_>, out: &mut String) {
    let timeline = evidence.timeline;
    let _ = writeln!(out, "\n## Timeline\n");
    // The newest events are kept.
    let skipped = timeline.events.len().saturating_sub(MOST);
    // Deployments before events of the same second; unknown times first.
    let mut lines: BTreeMap<(Option<u64>, u8, usize), String> = BTreeMap::new();
    for (i, d) in timeline.deployments.iter().enumerate() {
        let at = d.started.or(d.finished);
        let line = format!(
            "- {}: deployment of {}, {}",
            when(at),
            named(short(&d.commit)),
            named(&d.status)
        );
        lines.insert((at, 0, i), line);
    }
    for (i, e) in timeline.events.iter().enumerate().skip(skipped) {
        let kind = if e.warning { "Warning" } else { "Normal" };
        let mut line = format!(
            "- {}: {kind} event {} on {}",
            when(e.first),
            quoted(&e.reason),
            named(&e.object.to_string())
        );
        if let Relation::NameOf(owner) = &e.relation {
            let _ = write!(
                line,
                " (matched to {} by name only)",
                named(&owner.to_string())
            );
        }
        if e.count > 1 {
            let _ = write!(line, ", {} times, last {}", e.count, when(e.last));
        }
        let _ = write!(line, "\n  - message: {}", quoted(&e.message));
        if let Some(c) = &e.correlation {
            let timing = match c.after {
                None => "while".to_string(),
                Some(after) => format!("{after}s after"),
            };
            let _ = write!(
                line,
                "\n  - correlation, not cause: began {timing} {} was deployed",
                named(short(&c.commit))
            );
            if c.others > 0 {
                let _ = write!(line, "; {} more deployment(s) nearby", c.others);
            }
        }
        lines.insert((e.first, 1, i), line);
    }
    if lines.is_empty() {
        let _ = writeln!(out, "- nothing recorded and no events read");
    }
    for line in lines.values() {
        let _ = writeln!(out, "{line}");
    }
    left_out(out, skipped, "older event(s)");
}

fn history(timeline: &Timeline, out: &mut String) {
    let _ = writeln!(out, "\n## Deployment history\n");
    if timeline.deployments.is_empty() {
        let _ = writeln!(out, "- no history for this application");
    }
    for d in &timeline.deployments {
        let _ = writeln!(
            out,
            "- {}: {}, started {}, finished {}",
            named(&d.commit),
            named(&d.status),
            when(d.started),
            when(d.finished)
        );
        if let Some(error) = &d.error {
            let _ = writeln!(out, "  - error: {}", quoted(error));
        }
    }
}

fn status(evidence: &Evidence<'_>, out: &mut String) {
    let _ = writeln!(out, "\n## State when this draft was made\n");
    let status = match &evidence.status {
        Ok(status) => status,
        Err(why) => {
            let _ = writeln!(out, "- not read: {}", quoted(why));
            return;
        }
    };
    match &status.locked_by {
        Some(holder) => {
            let _ = writeln!(out, "- locked by {}", named(holder));
        }
        None => {
            let _ = writeln!(out, "- not locked");
        }
    }
    if status.unfinished {
        let _ = writeln!(out, "- the latest run is not marked as finished");
    }
    let fine = |o: &&crate::flow::ObjectStatus| {
        o.state == ObjectState::InSync && o.health == Some(Health::Healthy)
    };
    let well = status.objects.iter().filter(fine).count();
    let _ = writeln!(
        out,
        "- tracked objects: {}, in sync and healthy: {well}",
        status.objects.len()
    );
    let unwell = status.objects.iter().filter(|o| !fine(o));
    for o in unwell.clone().take(MOST) {
        let state = match &o.state {
            ObjectState::InSync => "in sync".to_string(),
            ObjectState::Differs(paths) => format!("differs at {}", named(&paths.join(", "))),
            ObjectState::Missing => "missing".into(),
            ObjectState::NotOwned => "not marked as this application's".into(),
            ObjectState::NotDeleted => "left Git or was to be removed; still there".into(),
        };
        let health = match &o.health {
            None => "",
            Some(Health::Healthy) => ", healthy",
            Some(Health::Progressing(_)) => ", progressing",
            Some(Health::Failed(_)) => ", failed",
        };
        let _ = writeln!(out, "- {}: {state}{health}", named(&o.object.to_string()));
    }
    left_out(out, unwell.count().saturating_sub(MOST), "object(s)");
}

fn explanation(evidence: &Evidence<'_>, out: &mut String) {
    let _ = writeln!(out, "\n## Evidence about the latest run\n");
    let found = match &evidence.explanation {
        Ok(found) => found,
        Err(why) => {
            let _ = writeln!(out, "- not read: {}", quoted(why));
            return;
        }
    };
    // The first line is worded by the tool, with a commit ID; others quote.
    for (at, line) in found.summary.iter().enumerate() {
        let line = if at == 0 { named(line) } else { quoted(line) };
        let _ = writeln!(out, "- {line}");
    }
    for finding in found.findings.iter().take(MOST) {
        let _ = writeln!(out, "- {}", named(&finding.object));
        for fact in &finding.facts {
            let _ = writeln!(out, "  - {}", quoted(fact));
        }
    }
    left_out(out, found.findings.len().saturating_sub(MOST), "object(s)");
}

fn gaps(evidence: &Evidence<'_>, out: &mut String) {
    let _ = writeln!(out, "\n## What this draft may be missing\n");
    for gap in &evidence.timeline.gaps {
        let _ = writeln!(out, "- incomplete: {}", quoted(gap));
    }
    let _ = writeln!(
        out,
        "- Kubernetes keeps events only briefly, so earlier ones may be gone.\n\
         - The history keeps a limited number of runs.\n\
         - Logs, metrics, alerts, the audit log and changes in Git were not read."
    );
}
