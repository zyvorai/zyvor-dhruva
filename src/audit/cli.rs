// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The `audit` subcommand. It reads Git and prints; it needs no cluster.

use crate::term;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{audit, draft, Draft, Report};
use crate::plan::PlanOptions;
use crate::render::{self, Limits, Mode, RenderError};
use crate::revision::Revision;
use crate::source;

type Failure = Box<dyn std::error::Error>;

/// Audit a repository and draft policies that only audit.
#[derive(clap::Args)]
pub struct Args {
    /// https or ssh URL of the repository.
    #[arg(long)]
    repo: String,
    /// Branch or tag. Ignored when `--commit` is given.
    #[arg(long = "ref", default_value = "main")]
    reference: String,
    /// The full commit ID.
    #[arg(long)]
    commit: Option<String>,
    /// Directory in the repository.
    #[arg(long, default_value = ".")]
    path: String,
    /// Absolute path of a kustomize binary. Without it, plain YAML.
    #[arg(long)]
    kustomize: Option<PathBuf>,
    /// Namespace for objects that name none.
    #[arg(long, default_value = "default")]
    namespace: String,
    /// Start of the policy names; give each repository its own.
    #[arg(long, default_value = "dhruva-audit", value_parser = prefix)]
    policy_prefix: String,
    /// Print the drafted policies as YAML instead of the findings.
    #[arg(long, conflicts_with = "json")]
    policies: bool,
    /// Print findings and drafted policies as JSON.
    #[arg(long)]
    json: bool,
    /// Allow `file://` repositories, for trying things out.
    #[arg(long, hide = true)]
    allow_file: bool,
}

fn prefix(text: &str) -> Result<String, String> {
    let ok = (1..=40).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !text.starts_with('-')
        && !text.ends_with('-');
    ok.then(|| text.to_string())
        .ok_or_else(|| "up to 40 lowercase letters, digits and inner hyphens".into())
}

impl Args {
    pub fn run(&self) -> Result<(), Failure> {
        let (revision, yaml) = Checkout {
            repo: &self.repo,
            reference: &self.reference,
            commit: self.commit.as_deref(),
            path: &self.path,
            kustomize: self.kustomize.as_deref(),
            allow_file: self.allow_file,
        }
        .render()?;
        let report = audit(
            &yaml,
            &PlanOptions {
                default_namespace: self.namespace.clone(),
                ..PlanOptions::default()
            },
        )?;
        let drafts = draft(&report, &self.policy_prefix);
        if self.json {
            let out = as_json(&revision, &report, &drafts);
            println!("{}", term::json(&serde_json::to_string_pretty(&out)?));
        } else if self.policies {
            if drafts.is_empty() {
                return Err("no workloads, so there is nothing to draft".into());
            }
            println!(
                "# Drafted from commit {}. These policies only audit: results are in the\n\
                 # API server's audit log, if it has one, and in its admission metrics.\n\
                 # They need Kubernetes 1.30 or later. Review before committing.",
                revision.as_str()
            );
            for draft in &drafts {
                print!("---\n{}", term::block(&draft.yaml()?));
            }
        } else {
            for finding in &report.findings {
                let text = format!(
                    "{:<22}{}: {}",
                    finding.rule.id(),
                    finding.object,
                    finding.detail
                );
                println!("{}", term::line(&text));
            }
            println!(
                "commit {}: {} objects, {} workloads, {} findings, {} audit policies drafted \
                 (see --policies)",
                revision.as_str(),
                report.objects,
                report.workloads,
                report.findings.len(),
                drafts.len()
            );
        }
        Ok(())
    }
}

/// One commit of a repository, to be rendered without a cluster.
pub(crate) struct Checkout<'a> {
    pub repo: &'a str,
    pub reference: &'a str,
    pub commit: Option<&'a str>,
    pub path: &'a str,
    pub kustomize: Option<&'a Path>,
    pub allow_file: bool,
}

impl Checkout<'_> {
    pub(crate) fn render(&self) -> Result<(Revision, String), Failure> {
        let mut options = source::Options::default();
        if self.allow_file {
            options.allow_file = true;
        }
        let options = options.ssh_from_env(self.repo).https_from_env(self.repo)?;
        let revision = match self.commit {
            Some(commit) => Revision::parse(commit).ok_or("--commit needs the full commit ID")?,
            None => source::resolve(self.repo, self.reference, &options)?,
        };
        let scratch = tempfile::tempdir()?;
        let checkout = source::fetch(
            self.repo,
            &revision,
            &scratch.path().join("checkout"),
            &options,
        )?;
        let mode = match self.kustomize {
            Some(binary) => Mode::Kustomize {
                binary: binary.to_path_buf(),
            },
            None => Mode::Plain,
        };
        let yaml =
            render::render(checkout.root(), self.path, &mode, &Limits::default()).map_err(|e| {
                match e {
                    // Its message may quote a file, and the file may be a Secret.
                    RenderError::Kustomize(_) => {
                        "kustomize failed; run it yourself to see why".into()
                    }
                    other => Failure::from(other),
                }
            })?;
        Ok((revision, yaml))
    }
}

fn as_json(revision: &Revision, report: &Report, drafts: &[Draft]) -> Value {
    let findings: Vec<Value> = report
        .findings
        .iter()
        .map(|f| json!({"rule": f.rule.id(), "object": f.object, "detail": f.detail}))
        .collect();
    let policies: Vec<Value> = drafts
        .iter()
        .map(|d| {
            json!({"rule": d.rule.id(), "flagged": d.flagged,
                "policy": d.policy, "binding": d.binding})
        })
        .collect();
    json!({
        "revision": revision.as_str(),
        "objects": report.objects,
        "workloads": report.workloads,
        "findings": findings,
        "policies": policies,
    })
}
