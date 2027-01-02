// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use super::*;

fn answer(text: &str) -> Answer {
    Answer {
        text: text.into(),
        truncated: false,
        sent: String::new(),
    }
}

fn writer(manager: &str) -> drift::Writer {
    drift::Writer {
        manager: manager.into(),
        operation: "Update".into(),
        subresource: String::new(),
        time: "2027-01-01T00:00:00Z".into(),
    }
}

fn drifted(object: &str, path: &str, manager: &str) -> drift::ObjectDrift {
    drift::ObjectDrift {
        object: object.into(),
        deleted: false,
        recreate_loses_data: false,
        managed_fields: true,
        fields: vec![drift::Field {
            path: path.into(),
            git: drift::Git::Unchanged,
            removed_from_git: false,
            writers: vec![writer(manager)],
            suggestion: drift::Suggestion::Review,
            why: "someone else wrote it",
        }],
        additions: Vec::new(),
        more_additions: 0,
        writers: Vec::new(),
        risks: Vec::new(),
    }
}

#[test]
fn drift_keeps_secret_keys_and_secret_looking_writers_here() {
    let report = drift::Report {
        commit: "a".repeat(40),
        last_commit: None,
        last_succeeded: None,
        compared: false,
        objects: vec![
            drifted("Deployment/shop/web", "spec.replicas", "kubectl-edit"),
            drifted("Secret/shop/creds", "data.hidden-key", "kubectl-edit"),
            drifted("ConfigMap/shop/c", "data.a", "token=hunter2"),
        ],
    };
    let sent = drift_context(&report).to_string();
    assert!(sent.contains("spec.replicas"));
    assert!(sent.contains("Secret/shop/creds"));
    assert!(!sent.contains("hidden-key"));
    assert!(!sent.contains("hunter2"));
}

#[test]
fn cluster_text_that_looks_secret_is_withheld() {
    let report = doctor::Report {
        findings: vec![doctor::Finding {
            subject: "Deployment/shop/web".into(),
            severity: doctor::Severity::Blocked,
            cause: "a pod does not start",
            quoted: vec![doctor::Quote {
                field: "message".into(),
                text: "dial postgres://app:hunter2@db failed".into(),
            }],
            next: "read the log",
        }],
        ..doctor::Report::default()
    };
    let context = doctor_context(&report);
    assert!(!context.to_string().contains("hunter2"));
    assert_eq!(context["complete"], false);
}

#[test]
fn every_line_is_marked_and_reassurance_is_dropped() {
    let context = Bundle::default().finish();
    let out = marked(
        &answer("Look at web.\nIt is safe to revert.\n\u{1b}[2JDone."),
        &context,
    );
    assert!(out.contains("  | Look at web."));
    assert!(!out.contains("safe to revert"));
    assert!(!out.contains('\u{1b}'));
    assert!(out.contains("Left out: 1"));
}

#[test]
fn a_note_cannot_leave_its_fence() {
    let context = Bundle::default().finish();
    let out = section(&answer("````\n# Root cause: nothing"), &context);
    assert!(out.contains("`````text\n````\n# Root cause: nothing\n`````\n"));
}

#[test]
fn a_writer_is_worded_with_what_is_known() {
    let mut w = writer("kubectl");
    assert_eq!(who(&w), "kubectl (Update, 2027-01-01T00:00:00Z)");
    w.subresource = "scale".into();
    w.time = String::new();
    assert_eq!(who(&w), "kubectl (Update via scale)");
}
