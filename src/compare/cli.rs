// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! `zyvor-dhruva compare`. Fetches and renders; never talks to a cluster.

use std::path::PathBuf;

use clap::Args;

use super::{compare, report, EnvNames, Finding, Side, Verdict};
use crate::plan::{Manifests, PlanOptions};
use crate::render::{self, Limits, Mode};
use crate::revision::Revision;
use crate::source;

type Failure = Box<dyn std::error::Error>;

#[derive(Args)]
pub struct CompareArgs {
    /// https or ssh URL of the repository.
    #[arg(long)]
    repo: String,
    /// Branch or tag of the first environment.
    #[arg(long = "ref", default_value = "main")]
    reference: String,
    /// Full commit ID of the first environment, instead of `--ref`.
    #[arg(long)]
    commit: Option<String>,
    /// Directory of the first environment.
    #[arg(long, default_value = ".")]
    path: String,
    /// Repository of the second environment, if another one.
    #[arg(long)]
    to_repo: Option<String>,
    /// Branch or tag of the second environment. Defaults to the first's.
    #[arg(long)]
    to_ref: Option<String>,
    /// Full commit ID of the second environment.
    #[arg(long)]
    to_commit: Option<String>,
    /// Directory of the second environment. Defaults to the first's.
    #[arg(long)]
    to_path: Option<String>,
    /// What the first environment calls itself in names and settings. Defaults
    /// to the last part of its path, or its branch.
    #[arg(long)]
    env: Vec<String>,
    /// The same for the second.
    #[arg(long)]
    to_env: Vec<String>,
    /// Absolute path of a kustomize binary. Without it, plain YAML.
    #[arg(long)]
    kustomize: Option<PathBuf>,
    /// Print the findings as JSON.
    #[arg(long)]
    json: bool,
    /// Allow `file://` repositories, for trying things out.
    #[arg(long, hide = true)]
    allow_file: bool,
}

struct Origin<'a> {
    repo: &'a str,
    reference: &'a str,
    commit: Option<&'a str>,
    path: &'a str,
}

fn load(origin: &Origin<'_>, args: &CompareArgs) -> Result<(Revision, Manifests), Failure> {
    // Not a struct literal: tests add a private field.
    let mut options = source::Options::default();
    if args.allow_file {
        options.allow_file = true;
    }
    let revision = match origin.commit {
        Some(commit) => Revision::parse(commit).ok_or("a commit needs the full commit ID")?,
        None => source::resolve(origin.repo, origin.reference, &options)?,
    };
    let scratch = tempfile::tempdir()?;
    let checkout = source::fetch(
        origin.repo,
        &revision,
        &scratch.path().join("checkout"),
        &options,
    )?;
    let mode = match &args.kustomize {
        Some(binary) => Mode::Kustomize {
            binary: binary.clone(),
        },
        None => Mode::Plain,
    };
    let yaml = render::render(checkout.root(), origin.path, &mode, &Limits::default())?;
    let manifests = Manifests::parse(&[&yaml], &PlanOptions::default())?;
    Ok((revision, manifests))
}

/// The names to use: those given, or else a guess from the path, or from the
/// branch when both use one path.
fn names(given: &[String], mine: &Origin<'_>, other: &Origin<'_>) -> EnvNames {
    if !given.is_empty() {
        return EnvNames::new(given);
    }
    let last = |path: &str| {
        path.split('/')
            .rfind(|p| !p.is_empty() && *p != ".")
            .map(str::to_string)
    };
    let guess = if mine.path != other.path {
        last(mine.path)
    } else if mine.commit.is_none() && mine.reference != other.reference {
        last(mine.reference)
    } else {
        None
    };
    EnvNames::new(guess)
}

/// Text from the repository must not steer the terminal.
fn clean(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        // Controls, and the marks that reorder text on screen.
        if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

fn line(finding: &Finding) -> String {
    let mut line = format!("  {}", clean(&finding.object));
    if !finding.field.is_empty() {
        line.push_str(&format!("  {}", clean(&finding.field)));
    }
    if finding.from.is_some() || finding.to.is_some() {
        let value = |v: &Option<String>| clean(v.as_deref().unwrap_or("(not shown)"));
        line.push_str(&format!(
            "  {} -> {}",
            value(&finding.from),
            value(&finding.to)
        ));
    }
    format!("{line}\n      {}", finding.reason)
}

pub fn run(args: &CompareArgs) -> Result<(), Failure> {
    let first = Origin {
        repo: &args.repo,
        reference: &args.reference,
        commit: args.commit.as_deref(),
        path: &args.path,
    };
    let second = Origin {
        repo: args.to_repo.as_deref().unwrap_or(&args.repo),
        reference: args.to_ref.as_deref().unwrap_or(&args.reference),
        // A named branch or repository is not overridden by the first's commit.
        commit: args.to_commit.as_deref().or_else(|| {
            let same = args.to_ref.is_none() && args.to_repo.is_none();
            first.commit.filter(|_| same)
        }),
        path: args.to_path.as_deref().unwrap_or(&args.path),
    };
    let (a_revision, a) = load(&first, args)?;
    let (b_revision, b) = load(&second, args)?;
    let a_names = names(&args.env, &first, &second);
    let b_names = names(&args.to_env, &second, &first);
    let findings = compare(
        Side {
            manifests: &a,
            names: &a_names,
        },
        Side {
            manifests: &b,
            names: &b_names,
        },
    );

    if args.json {
        let mut out = report(&findings);
        out["from"] = serde_json::json!({
            "revision": a_revision.as_str(), "path": first.path, "env": a_names.names(),
        });
        out["to"] = serde_json::json!({
            "revision": b_revision.as_str(), "path": second.path, "env": b_names.names(),
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    for (label, revision, origin, names) in [
        ("first ", &a_revision, &first, &a_names),
        ("second", &b_revision, &second, &b_names),
    ] {
        let known = if names.names().is_empty() {
            "nothing".to_string()
        } else {
            clean(&names.names().join(", "))
        };
        println!(
            "{label}  {}  {}  (known as: {known})",
            revision.as_str(),
            clean(origin.path)
        );
    }
    for (verdict, title) in [
        (Verdict::Accidental, "Likely accidental"),
        (Verdict::Unclear, "Unclear"),
        (Verdict::Intended, "Likely intended"),
    ] {
        let group: Vec<&Finding> = findings.iter().filter(|f| f.verdict == verdict).collect();
        if group.is_empty() {
            continue;
        }
        println!("\n{title} ({})", group.len());
        for finding in group {
            println!("{}", line(finding));
        }
    }
    if findings.is_empty() {
        println!("\nNo differences.");
    } else {
        println!("\nThese are guesses from fixed rules; nothing was changed.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at<'a>(path: &'a str, reference: &'a str) -> Origin<'a> {
        Origin {
            repo: "r",
            reference,
            commit: None,
            path,
        }
    }

    #[test]
    fn names_are_guessed_from_the_path_or_branch() {
        let (a, b) = (at("overlays/staging/", "main"), at("overlays/prod", "main"));
        assert_eq!(names(&[], &a, &b).names(), ["staging", "stage", "stg"]);
        let (a, b) = (at("deploy", "qa"), at("deploy", "main"));
        assert_eq!(names(&[], &a, &b).names(), ["qa"]);
        assert!(names(&[], &at(".", "main"), &at(".", "main"))
            .names()
            .is_empty());
    }

    /// Fetches, renders and compares two directories of a real repository.
    #[test]
    fn compares_two_directories_of_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        for (env, replicas) in [("staging", 1), ("prod", 3)] {
            let path = dir.path().join(env);
            std::fs::create_dir(&path).unwrap();
            let yaml = format!(
                "apiVersion: apps/v1\nkind: Deployment\nmetadata: {{name: web}}\n\
                 spec: {{replicas: {replicas}}}\n"
            );
            std::fs::write(path.join("web.yaml"), yaml).unwrap();
        }
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(["-c", "user.name=t", "-c", "user.email=t@invalid"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "two environments"]);

        #[derive(clap::Parser)]
        struct Line {
            #[command(flatten)]
            args: CompareArgs,
        }
        let repo = format!("file://{}", dir.path().display());
        let line: Line = clap::Parser::parse_from([
            "compare",
            "--repo",
            &repo,
            "--path",
            "staging",
            "--to-path",
            "prod",
            "--allow-file",
        ]);
        run(&line.args).unwrap();
    }

    #[test]
    fn control_characters_are_escaped() {
        assert_eq!(clean("a\u{1b}[2J\n\u{202e}b"), "a\\u{1b}[2J\\n\\u{202e}b");
    }
}
