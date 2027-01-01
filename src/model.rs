// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Asking a model, through a program the user chooses. Any model will do, a
//! local one included, and everything else works without one.
//!
//! The program reads one JSON request on standard input and writes its answer
//! on standard output. It is given only what is in the [`Bundle`], and an
//! environment without the caller's credentials: `PATH`, `HOME` and variables
//! starting `ZYVOR_DHRUVA_MODEL_`. It still runs as the user and can read the
//! user's files, so choose it as you would any program.
//!
//! An answer is untrusted text. Nothing it says can approve or change
//! anything. Escape it with [`crate::term`] before showing it.
//!
//! [`Bundle`]: crate::advice::Bundle

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Names the program to ask, as an absolute path.
pub const COMMAND_VAR: &str = "ZYVOR_DHRUVA_MODEL_COMMAND";
/// Only variables starting with this reach the program, besides `PATH` and `HOME`.
const PASSED: &str = "ZYVOR_DHRUVA_MODEL_";
const ANSWER_BYTES: u64 = 16 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum ModelError {
    /// The program is not an absolute path.
    NotAbsolute,
    Start(String),
    /// It ended with a failure. What it wrote is not shown, as it may hold a key.
    Failed,
    TooSlow,
    Empty,
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAbsolute => f.write_str("the model command needs an absolute path"),
            Self::Start(why) => write!(f, "the model command did not start: {why}"),
            Self::Failed => f.write_str("the model command failed; run it yourself to see why"),
            Self::TooSlow => f.write_str("the model command took too long and was stopped"),
            Self::Empty => f.write_str("the model command gave no answer"),
        }
    }
}

impl std::error::Error for ModelError {}

#[derive(Debug, Clone)]
pub struct Model {
    program: PathBuf,
    timeout: Duration,
}

#[derive(Debug)]
pub struct Answer {
    /// Untrusted text, at most 16 KiB.
    pub text: String,
    /// `true` when there was more.
    pub truncated: bool,
    /// Exactly what the program was sent.
    pub sent: String,
}

impl Model {
    pub fn new(program: impl Into<PathBuf>) -> Result<Self, ModelError> {
        let program = program.into();
        if !program.is_absolute() {
            return Err(ModelError::NotAbsolute);
        }
        Ok(Self {
            program,
            timeout: Duration::from_secs(120),
        })
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn program(&self) -> &std::path::Path {
        &self.program
    }

    /// Sends `instructions`, written by this tool, and `context`, which is a
    /// finished [`crate::advice::Bundle`]. Blocks until there is an answer.
    pub fn ask(&self, instructions: &str, context: &Value) -> Result<Answer, ModelError> {
        let sent = json!({"instructions": instructions, "context": context}).to_string();
        let mut command = Command::new(&self.program);
        command
            .env_clear()
            .envs(std::env::vars_os().filter(|(name, _)| {
                name.to_str()
                    .is_some_and(|n| n == "PATH" || n == "HOME" || n.starts_with(PASSED))
            }));
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| ModelError::Start(e.to_string()))?;
        let deadline = Instant::now() + self.timeout;

        let stdin = child.stdin.take();
        let request = sent.clone();
        std::thread::spawn(move || {
            // A program that does not read it all still gets to answer.
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(request.as_bytes());
            }
        });
        let stdout = child.stdout.take();
        let (done, read) = mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(mut stdout) = stdout {
                let _ = (&mut stdout).take(ANSWER_BYTES + 1).read_to_end(&mut out);
                let _ = done.send(out);
                // Keeps it from blocking on a full pipe.
                let _ = std::io::copy(&mut stdout, &mut std::io::sink());
            }
        });

        let mut stop = |why| {
            let _ = child.kill();
            let _ = child.wait();
            why
        };
        let mut out = read
            .recv_timeout(self.timeout)
            .map_err(|_| stop(ModelError::TooSlow))?;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ModelError::TooSlow);
                }
            }
        };
        if !status.success() {
            return Err(ModelError::Failed);
        }
        let truncated = out.len() as u64 > ANSWER_BYTES;
        out.truncate(ANSWER_BYTES as usize);
        let text = String::from_utf8_lossy(&out).trim().to_string();
        if text.is_empty() {
            return Err(ModelError::Empty);
        }
        Ok(Answer {
            text,
            truncated,
            sent,
        })
    }
}

#[cfg(all(test, unix))]
mod tests;
