// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use serde_json::{json, Value};

use super::*;
use crate::flow::{Finding, ObjectStatus, State, Summary};
use crate::object::ObjectRef;
use crate::timeline::{build, Options};

/// 2026-01-01T00:00:00Z
const T: u64 = 1_767_225_600;

/// Markdown, HTML, a link, a mention and a way out of a code span.
const HOSTILE: &str =
    "x`y``z\n\n# Owned <img src=x onerror=1> [click](http://evil) @someone | **b** ```";

fn state(error: &str) -> State {
    let object = |kind: &str, name: &str| {
        json!({"apiVersion": if kind == "Deployment" { "apps/v1" } else { "v1" }, "kind": kind,
            "metadata": {"name": name, "namespace": "shop"}})
    };
    let mut secret = object("Secret", "db");
    secret["stringData"] = json!({"password": "hunter2hunter2"});
    State {
        last: vec![object("Deployment", "web"), secret],
        history: vec![Summary {
            commit: "a".repeat(40),
            status: "failed".into(),
            error: Some(error.into()),
            rendered: None,
            started: Some(T),
            finished: Some(T + 60),
            approved_by: None,
        }],
        record: None,
    }
}

fn event(message: &str, reason: &str, at: &str) -> Value {
    json!({"type": "Warning", "reason": reason, "message": message,
        "involvedObject": {"kind": "Deployment", "name": "web", "namespace": "shop"},
        "firstTimestamp": at})
}

fn timeline(error: &str, events: &[Value]) -> Timeline {
    build("shop", &state(error), events, Options::default())
}

fn status(path: &str, holder: &str) -> AppStatus {
    AppStatus {
        applied: Some("b".repeat(40)),
        latest: None,
        unfinished: true,
        locked_by: Some(holder.into()),
        objects: vec![ObjectStatus {
            object: ObjectRef {
                api_version: "apps/v1".into(),
                kind: "Deployment".into(),
                namespace: "shop".into(),
                name: "web".into(),
            },
            state: ObjectState::Differs(vec![path.into()]),
            health: Some(Health::Failed("not shown".into())),
        }],
    }
}

fn explanation(summary: &str, fact: &str) -> Explanation {
    Explanation {
        summary: vec![
            format!("the latest run, of commit {}, failed", "a".repeat(40)),
            summary.into(),
        ],
        findings: vec![Finding {
            object: "Deployment/shop/web".into(),
            facts: vec![fact.into()],
        }],
    }
}

fn make(timeline: &Timeline, status: &AppStatus, explanation: &Explanation) -> String {
    draft(&Evidence {
        timeline,
        status: Ok(status),
        explanation: Ok(explanation),
        window: 900,
        made_at: T + 500,
    })
}

/// What a Markdown reader would interpret: each line without its code spans.
fn outside_code(markdown: &str) -> String {
    let run = |s: &str| s.len() - s.trim_start_matches('`').len();
    let mut out = String::new();
    for line in markdown.lines() {
        let mut rest = line;
        while let Some(start) = rest.find('`') {
            out.push_str(&rest[..start]);
            let opening = run(&rest[start..]);
            let mut inside = &rest[start + opening..];
            loop {
                let at = inside.find('`').expect("every code span ends on its line");
                let closing = run(&inside[at..]);
                inside = &inside[at + closing..];
                if closing == opening {
                    break;
                }
            }
            rest = inside;
        }
        out.push_str(rest);
        out.push('\n');
    }
    out
}

#[test]
fn untrusted_text_cannot_add_markdown_or_html() {
    let found = timeline(HOSTILE, &[event(HOSTILE, HOSTILE, "2026-01-01T00:01:40Z")]);
    let mut found = found;
    found.gaps = vec![HOSTILE.into()];
    let text = make(
        &found,
        &status(HOSTILE, HOSTILE),
        &explanation(HOSTILE, HOSTILE),
    );
    let read = outside_code(&text);
    for bad in ["<", "[click", "](", "@someone", "**b**", "# Owned", "evil"] {
        assert!(!read.contains(bad), "{bad} in\n{read}");
    }
    let headings = text.lines().filter(|l| l.starts_with('#')).count();
    assert_eq!(headings, 10, "{text}");

    let failed = draft(&Evidence {
        timeline: &found,
        status: Err(HOSTILE.into()),
        explanation: Err(HOSTILE.into()),
        window: 900,
        made_at: T,
    });
    assert!(!outside_code(&failed).contains('<'), "{failed}");
}

#[test]
fn code_spans_cannot_be_ended_from_inside() {
    assert_eq!(code("a"), "`a`");
    assert_eq!(code("a``b"), "```a``b```");
    assert_eq!(code("`a"), "`` `a ``");
    assert_eq!(code(" a "), "`  a  `");
    assert_eq!(code("a\n\u{202e}\u{1b}"), "`a\\n\\u{202e}\\u{1b}`");
    assert_eq!(code(""), "(empty)");
}

#[test]
fn credentials_are_withheld_and_known_secrets_removed() {
    let message = "login with token=abcdef failed";
    let found = timeline(
        "dial postgres://app:s3cr3t@db/x",
        &[
            event(message, "BackOff", "2026-01-01T00:01:40Z"),
            event("bad value hunter2hunter2", "Failed", "2026-01-01T00:01:41Z"),
        ],
    );
    let text = make(
        &found,
        &status("data.password", "ghp_0123456789abcdef0123"),
        &explanation(
            "first error: password: letmein",
            "recorded: Bearer abc.def.ghi",
        ),
    );
    for secret in ["abcdef", "s3cr3t", "hunter2", "ghp_", "letmein", "abc.def"] {
        assert!(!text.contains(secret), "{secret} in\n{text}");
    }
    assert!(text.contains(WITHHELD));
    assert!(text.contains("bad value [redacted]"));
    // Paths and commit IDs are not taken for credentials.
    assert!(text.contains("differs at `data.password`"));
    assert!(text.contains(&"a".repeat(40)));
}

#[test]
fn a_credential_cut_short_by_its_source_is_dropped() {
    // Cut at 300 characters, before the `@` that would give it away.
    let message = format!("{} postgres://app:s3cr3tpassword@db/x", "x ".repeat(136));
    let found = timeline(&message, &[]);
    let error = found.deployments[0].error.as_deref().unwrap();
    assert!(error.ends_with("..."), "{error}");
    assert!(error.contains("s3cr3t"), "{error}");
    let text = make(&found, &status("spec", "me"), &explanation("", ""));
    assert!(!text.contains("s3cr3t"), "{text}");
    assert!(text.contains("x x ...`"));
}

#[test]
fn says_what_it_is_and_that_correlation_is_not_cause() {
    let events = [event("boom", "BackOff", "2026-01-01T00:01:40Z")];
    let found = timeline("web: timed out", &events);
    let (status, explanation) = (
        status("spec.replicas", "me"),
        explanation("first error: x", "event: y"),
    );
    let text = make(&found, &status, &explanation);
    assert_eq!(text, make(&found, &status, &explanation));
    for part in [
        "# Incident report draft: `shop`",
        "**Draft, not published.**",
        "without a model",
        CAUTION,
        "## Root cause\n\n_To be written by a person._",
        "correlation, not cause: began 40s after `aaaaaaaaaaaa` was deployed",
        "error: `web: timed out`",
        "Applied commit: `bbbbbbbbbbbb",
        "`Deployment/shop/web`: differs at `spec.replicas`, failed",
        "`event: y`",
    ] {
        assert!(text.contains(part), "{part} not in\n{text}");
    }
    let deployed = text.find("deployment of `aaaa").unwrap();
    assert!(deployed < text.find("`boom`").unwrap());
}

#[test]
fn counts_what_it_leaves_out() {
    let events: Vec<Value> = (0..MOST + 3)
        .map(|i| event(&format!("m{i}"), "BackOff", &rfc3339(T + i as u64)))
        .collect();
    let found = timeline("e", &events);
    let text = make(&found, &status("spec", "me"), &explanation("", ""));
    assert!(text.contains("- 3 more older event(s) left out of this draft"));
    assert!(!text.contains("`m2`"));
    assert!(text.contains("`m3`"));
}

#[test]
fn an_application_with_no_history_says_so() {
    let found = build("shop", &State::default(), &[], Options::default());
    let text = draft(&Evidence {
        timeline: &found,
        status: Err("forbidden".into()),
        explanation: Err("forbidden".into()),
        window: 900,
        made_at: T,
    });
    assert!(text.contains("- no history for this application"));
    assert!(text.contains("- nothing recorded and no events read"));
    assert!(text.contains("- not read: `forbidden`"));
}
