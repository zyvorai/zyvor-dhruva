// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The `lint` subcommand. It reads Git and prints; it needs no cluster.

use std::path::PathBuf;

use serde_json::{json, Value};

use super::{lint, Report};
use crate::audit::cli::Checkout;
use crate::plan::PlanOptions;
use crate::revision::Revision;
use crate::term;

type Failure = Box<dyn std::error::Error>;

/// Check the virtual machines and cloud-init data of a commit.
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
    /// Print the findings as JSON.
    #[arg(long)]
    json: bool,
    /// Allow `file://` repositories, for trying things out.
    #[arg(long, hide = true)]
    allow_file: bool,
}

impl Args {
    /// Whether there were no findings.
    pub fn run(&self) -> Result<bool, Failure> {
        let (revision, yaml) = Checkout {
            repo: &self.repo,
            reference: &self.reference,
            commit: self.commit.as_deref(),
            path: &self.path,
            kustomize: self.kustomize.as_deref(),
            allow_file: self.allow_file,
        }
        .render()?;
        let report = lint(
            &yaml,
            &PlanOptions {
                default_namespace: self.namespace.clone(),
                ..PlanOptions::default()
            },
        )?;
        if self.json {
            let out = as_json(&revision, &report);
            println!("{}", term::json(&serde_json::to_string_pretty(&out)?));
        } else {
            for finding in &report.findings {
                let text = format!(
                    "{:<23}{}: {}",
                    finding.rule.id(),
                    finding.object,
                    finding.detail
                );
                println!("{}", term::line(&text));
            }
            let summary = format!(
                "commit {}: {} objects, {} machines, {} findings",
                revision.as_str(),
                report.objects,
                report.machines,
                report.findings.len()
            );
            println!("{}", term::line(&summary));
        }
        Ok(report.findings.is_empty())
    }
}

fn as_json(revision: &Revision, report: &Report) -> Value {
    let findings: Vec<Value> = report
        .findings
        .iter()
        .map(|f| json!({"rule": f.rule.id(), "object": f.object, "detail": f.detail}))
        .collect();
    json!({
        "revision": revision.as_str(),
        "objects": report.objects,
        "machines": report.machines,
        "findings": findings,
    })
}
