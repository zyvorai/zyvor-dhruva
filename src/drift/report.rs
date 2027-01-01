// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! What triage found, as text or JSON.

use std::fmt::Write as _;

use serde_json::{json, Value};

use super::Writer;

/// Whether Git changed the field since the last deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Git {
    Unchanged,
    Changed,
}

/// A suggestion only; nothing acts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Suggestion {
    /// Apply Git's value again.
    Revert,
    /// Commit what the cluster has, or take the field out of Git.
    Adopt,
    Review,
}

impl Suggestion {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Revert => "revert",
            Self::Adopt => "adopt",
            Self::Review => "review",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// Cut where a secret subtree starts.
    pub path: String,
    pub git: Git,
    pub removed_from_git: bool,
    /// Empty when the cluster records none.
    pub writers: Vec<Writer>,
    pub suggestion: Suggestion,
    pub why: &'static str,
}

/// A field set outside Git that applying will not touch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addition {
    pub path: String,
    pub writer: Writer,
}

#[derive(Debug, Clone)]
pub struct ObjectDrift {
    pub object: String,
    /// It was deployed and is gone.
    pub deleted: bool,
    /// Creating it again does not bring its data back.
    pub recreate_loses_data: bool,
    pub managed_fields: bool,
    pub fields: Vec<Field>,
    pub additions: Vec<Addition>,
    pub more_additions: usize,
    /// Everyone else who wrote the object, when a field has no writer.
    pub writers: Vec<Writer>,
    /// The plan's warnings about applying this object.
    pub risks: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub commit: String,
    pub last_commit: Option<String>,
    pub last_succeeded: Option<bool>,
    /// There was an earlier deployment to compare with.
    pub compared: bool,
    pub objects: Vec<ObjectDrift>,
}

const LIMITS: &str = "Writers come from managedFields: a manager name is chosen by the client \
                      and is not an identity (the API server's audit log has that), and its time \
                      is its last write to the object. Status writers are not listed. Live \
                      values are not shown.";

fn who(w: &Writer) -> String {
    let mut out = format!("{} ({}", w.manager, w.operation);
    if !w.subresource.is_empty() {
        out = format!("{out} via {}", w.subresource);
    }
    if !w.time.is_empty() {
        out = format!("{out}, {}", w.time);
    }
    out + ")"
}

fn everyone(writers: &[Writer]) -> String {
    if writers.is_empty() {
        return "unknown".into();
    }
    writers.iter().map(who).collect::<Vec<_>>().join(", ")
}

fn writer_json(w: &Writer) -> Value {
    json!({"manager": w.manager, "operation": w.operation,
        "subresource": w.subresource, "time": w.time})
}

fn writers_json(writers: &[Writer]) -> Vec<Value> {
    writers.iter().map(writer_json).collect()
}

impl ObjectDrift {
    fn to_json(&self) -> Value {
        let fields: Vec<Value> = self
            .fields
            .iter()
            .map(|f| {
                json!({"path": f.path, "gitChanged": f.git == Git::Changed,
                    "removedFromGit": f.removed_from_git, "writers": writers_json(&f.writers),
                    "suggestion": f.suggestion.as_str(), "why": f.why})
            })
            .collect();
        let additions: Vec<Value> = self
            .additions
            .iter()
            .map(|a| json!({"path": a.path, "writer": writer_json(&a.writer)}))
            .collect();
        json!({"object": self.object, "deleted": self.deleted,
            "recreateLosesData": self.recreate_loses_data,
            "managedFields": self.managed_fields, "fields": fields,
            "additions": additions, "moreAdditions": self.more_additions,
            "writers": writers_json(&self.writers), "risks": self.risks})
    }

    fn write(&self, out: &mut String) -> std::fmt::Result {
        writeln!(out, "\n{}", self.object)?;
        if self.deleted {
            writeln!(
                out,
                "  deleted outside Git; who did it is not recorded here"
            )?;
            writeln!(
                out,
                "{}",
                if self.recreate_loses_data {
                    "  review: applying creates it again, but not the data it held"
                } else {
                    "  revert: applying creates it again; adopt by removing it from Git"
                }
            )?;
        } else if !self.managed_fields {
            writeln!(out, "  the object has no managedFields")?;
        }
        for f in &self.fields {
            let git = match (f.git, f.removed_from_git) {
                (_, true) => "removed from Git",
                (Git::Changed, _) => "Git changed it too",
                (Git::Unchanged, _) => "Git unchanged",
            };
            writeln!(out, "  {}  [{git}]", f.path)?;
            writeln!(out, "    by: {}", everyone(&f.writers))?;
            writeln!(out, "    {}: {}", f.suggestion.as_str(), f.why)?;
        }
        if !self.writers.is_empty() {
            let writers = everyone(&self.writers);
            writeln!(out, "  others who wrote this object: {writers}")?;
        }
        if !self.additions.is_empty() {
            writeln!(out, "  set outside Git and left in place by apply:")?;
            for a in &self.additions {
                writeln!(out, "    {}  by {}", a.path, who(&a.writer))?;
            }
            if self.more_additions > 0 {
                writeln!(out, "    and {} more", self.more_additions)?;
            }
        }
        for risk in &self.risks {
            writeln!(out, "  risk of applying: {risk}")?;
        }
        Ok(())
    }
}

impl Report {
    pub fn to_json(&self) -> Value {
        let objects: Vec<Value> = self.objects.iter().map(ObjectDrift::to_json).collect();
        json!({"commit": self.commit, "lastCommit": self.last_commit,
            "lastSucceeded": self.last_succeeded, "compared": self.compared,
            "objects": objects, "limits": LIMITS})
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        // Writing to a String cannot fail.
        let _ = self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) -> std::fmt::Result {
        writeln!(out, "commit {}", crate::term::line(&self.commit))?;
        if !self.compared {
            return writeln!(
                out,
                "No earlier deployment is recorded, so drift cannot be told from new changes."
            );
        }
        if let Some(last) = &self.last_commit {
            writeln!(out, "last deployment {}", crate::term::line(last))?;
            if *last != self.commit {
                writeln!(
                    out,
                    "Authors of Git changes: git log {}..{} in the repository",
                    crate::term::line(last),
                    crate::term::line(&self.commit)
                )?;
            }
        }
        if self.last_succeeded == Some(false) {
            writeln!(
                out,
                "WARNING: the last deployment did not succeed, so some of what follows may be \
                 its unfinished work."
            )?;
        }
        if self.objects.is_empty() {
            writeln!(out, "No drift found.")?;
        }
        for object in &self.objects {
            object.write(out)?;
        }
        if !self.objects.is_empty() {
            writeln!(
                out,
                "\nTo revert: apply the plan; fields another manager holds need \
                 --force-conflicts, which acts on every object in the plan.\nTo adopt: change \
                 Git (never commit a Secret value in plain text), then plan again."
            )?;
        }
        writeln!(out, "\n{LIMITS}")
    }
}
