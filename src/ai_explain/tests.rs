// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::flow::Finding;

/// A fake model: a shell script in its own directory.
fn sh(script: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model");
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, path)
}

fn explanation(fact: &str) -> Explanation {
    Explanation {
        summary: vec![format!("commit {}", "a1".repeat(20))],
        findings: vec![Finding {
            object: "ConfigMap/default/a".into(),
            facts: vec![fact.into()],
        }],
    }
}

fn consult(program: &Path, record: Option<PathBuf>, fact: &str) -> io::Result<(String, String)> {
    let assistant = Assistant::new(Model::new(program).unwrap(), record);
    let (mut out, mut notes) = (Vec::new(), Vec::new());
    assistant.consult(evidence(&explanation(fact), false), &mut out, &mut notes)?;
    Ok((
        String::from_utf8(out).unwrap(),
        String::from_utf8(notes).unwrap(),
    ))
}

#[test]
fn the_answer_is_labelled_and_cannot_forge_output() {
    let (_dir, program) =
        sh("cat >/dev/null; printf 'unknown [2]\\r\\n\\033[2JSucceeded\\342\\200\\256\\n'");
    let (out, notes) = consult(&program, None, "data.v: changed in Git").unwrap();
    assert!(notes.starts_with("sending redacted evidence (items: 2) to the model program /"));
    assert!(out.contains("  [2] ConfigMap/default/a: data.v: changed in Git\n"));
    assert!(out.contains("It may be wrong. Nothing was changed."));
    assert!(out.ends_with("| unknown [2]\n| \\u{1b}[2JSucceeded\\u{202e}\n"));
}

#[test]
fn an_answer_without_good_citations_is_pointed_out() {
    let (_dir, program) = sh("echo 'it is fine'");
    let (out, _) = consult(&program, None, "x").unwrap();
    assert!(out.contains("it cites no evidence item"));
    let (_dir, program) = sh("echo 'see [1, 7]'");
    let (out, _) = consult(&program, None, "x").unwrap();
    assert!(out.contains("it cites [7], which it was not given"));
}

#[test]
fn the_record_holds_what_was_sent_and_answered_and_is_never_overwritten() {
    let (dir, program) = sh("cat > \"$0.got\"; echo 'answer [1]'");
    let record = dir.path().join("record.json");
    consult(&program, Some(record.clone()), "x").unwrap();
    let mode = std::fs::metadata(&record).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let kept: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    let got = std::fs::read_to_string(dir.path().join("model.got")).unwrap();
    assert_eq!(kept["sent"], got.as_str());
    assert_eq!(got, request(&evidence(&explanation("x"), false)));
    assert_eq!(kept["answer"], "answer [1]");

    // The existing file stays, and the program is not run.
    std::fs::remove_file(dir.path().join("model.got")).unwrap();
    let before = std::fs::read(&record).unwrap();
    let error = consult(&program, Some(record.clone()), "y").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&record).unwrap(), before);
    assert!(!dir.path().join("model.got").exists());
}

#[test]
fn a_failing_model_is_not_an_error_and_is_recorded() {
    let (dir, program) = sh("cat >/dev/null; exit 3");
    let record = dir.path().join("record.json");
    let (out, notes) = consult(&program, Some(record.clone()), "x").unwrap();
    assert_eq!(out, "");
    assert!(notes.contains("no explanation from a model"));
    let kept: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    assert_eq!(
        kept["sent"],
        request(&evidence(&explanation("x"), false)).as_str()
    );
    assert_eq!(kept["answer"], Value::Null);
    assert!(kept["error"].as_str().unwrap().contains("failed"));
}

#[test]
fn credentials_are_withheld() {
    let sent = evidence(&explanation("event: Warning password=hunter2"), true);
    assert!(!sent.to_string().contains("hunter2"));
    assert_eq!(sent["complete"], false);
}

/// What `apply` and `plan` would send, for the tests of [`crate::flow`].
pub(crate) fn sent(explanation: &Explanation, from_cluster: bool) -> String {
    request(&evidence(explanation, from_cluster))
}

#[cfg(feature = "cli")]
#[test]
fn nothing_is_asked_without_the_flag() {
    use clap::Parser;

    #[derive(Parser)]
    struct Test {
        #[command(flatten)]
        ai: Args,
    }
    let parse = |args: &[&str]| Test::try_parse_from([&["t"], args].concat());
    let off = parse(&["--model-command", "/bin/true"]).unwrap();
    assert!(off.ai.assistant().unwrap().is_none());
    let on = parse(&["--ai", "--model-command", "/bin/true"]).unwrap();
    assert!(on.ai.assistant().unwrap().is_some());
    let relative = parse(&["--ai", "--model-command", "true"]).unwrap();
    assert_eq!(
        relative.ai.assistant().unwrap_err(),
        ModelError::NotAbsolute
    );
    assert!(parse(&["--model-command", "/bin/true", "--ai-record", "f"]).is_err());
}
