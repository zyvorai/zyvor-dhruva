// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::time::Duration;

use serde_json::json;

use super::*;

fn sh(args_free_script: &str) -> (tempfile::TempDir, Model) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model");
    std::fs::write(&path, format!("#!/bin/sh\n{args_free_script}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let model = Model::new(path).unwrap();
    (dir, model)
}

#[test]
fn sends_the_request_and_returns_the_answer() {
    let (_dir, model) = sh("cat");
    let answer = model.ask("say", &json!({"items": []})).unwrap();
    assert_eq!(answer.text, answer.sent);
    assert!(answer.sent.contains("\"instructions\":\"say\""));
    assert!(!answer.truncated);
}

#[test]
fn does_not_pass_on_other_variables() {
    let (_dir, model) = sh("env");
    let text = model.ask("x", &json!({})).unwrap().text;
    assert!(text.contains("PATH="));
    assert!(!text.contains("CARGO_PKG_NAME="), "{text}");
}

#[test]
fn a_long_answer_is_cut_and_failures_are_errors() {
    let (_dir, model) = sh("head -c 40000 /dev/zero | tr '\\0' a");
    let answer = model.ask("x", &json!({})).unwrap();
    assert!(answer.truncated);
    assert_eq!(answer.text.len(), 16 * 1024);
    let (_dir, model) = sh("echo secret >&2; exit 1");
    assert_eq!(model.ask("x", &json!({})).unwrap_err(), ModelError::Failed);
    let (_dir, model) = sh("true");
    assert_eq!(model.ask("x", &json!({})).unwrap_err(), ModelError::Empty);
    assert_eq!(Model::new("model").unwrap_err(), ModelError::NotAbsolute);
}

#[test]
fn a_slow_program_is_stopped() {
    let (_dir, model) = sh("exec sleep 30");
    let model = model.timeout(Duration::from_millis(300));
    assert_eq!(model.ask("x", &json!({})).unwrap_err(), ModelError::TooSlow);
}
