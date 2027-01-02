// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Deploy a Git commit: `plan`, review, then `apply --approve <digest>`.
//! `rollback` and `remove` are approved the same way; `status` and `explain`
//! only read.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Args, Parser, Subcommand};
use serde_json::Value;
use zyvor_dhruva::ai_explain;
use zyvor_dhruva::ai_review;
use zyvor_dhruva::ai_triage;
use zyvor_dhruva::approval::{Approvers, Seal};
use zyvor_dhruva::ask;
use zyvor_dhruva::console::{approve::Desk, serve as http, Console};
use zyvor_dhruva::controller::{self, JobSpec, Keys, Managed, Repository};
use zyvor_dhruva::data_loss;
use zyvor_dhruva::depmap;
use zyvor_dhruva::doctor;
use zyvor_dhruva::engine::{CancelToken, Clock, Options, Record, Status};
use zyvor_dhruva::flow::{self, Approval, Deployment, Explanation, History, ObjectState, Removal};
use zyvor_dhruva::health::Health;
use zyvor_dhruva::incident;
use zyvor_dhruva::kube::KubeCluster;
use zyvor_dhruva::mcp;
use zyvor_dhruva::model::{self, Model};
use zyvor_dhruva::noise;
use zyvor_dhruva::plan::{DigestKey, Manifests, PlanOptions};
use zyvor_dhruva::render::{self, Limits, Mode, Policy};
use zyvor_dhruva::rollback_advice;
use zyvor_dhruva::source;
use zyvor_dhruva::term;
use zyvor_dhruva::timeline::{self, KubeEvents};
use zyvor_dhruva::upgrade::{self, Release};
use zyvor_dhruva::vm_migration;
use zyvor_dhruva::{Cluster, ObjectRef, Revision};

/// Prints one line. Text from a repository or a cluster cannot add another.
macro_rules! say {
    () => {
        println!()
    };
    ($($arg:tt)*) => {
        println!("{}", term::line(&format!($($arg)*)))
    };
}

macro_rules! warn_line {
    ($($arg:tt)*) => {
        eprintln!("{}", term::line(&format!($($arg)*)))
    };
}

fn emit_block(text: &str) {
    print!("{}", term::block(text));
}

fn emit_json(text: &str) {
    println!("{}", term::json(text));
}

type Failure = Box<dyn std::error::Error>;

#[derive(Parser)]
#[command(
    name = "dhruva",
    version,
    about = "GitOps: preview one commit, approve it, apply it"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Command {
    /// List the disks, claims and snapshots that applying a commit would
    /// destroy or orphan. Changes nothing.
    DataLoss {
        #[command(flatten)]
        target: Target,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show what applying a commit would do, and its digest.
    Plan {
        #[command(flatten)]
        target: Target,
        /// Print the whole preview as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Apply the plan with this digest, and nothing else.
    Apply {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        approve: String,
        /// Who approved, to keep in the history. A note, not a check.
        #[arg(long, value_name = "NAME")]
        approved_by: Option<String>,
        #[command(flatten)]
        run: Run,
    },
    /// Go back to a commit that was applied before. Without `--approve` it only
    /// shows the plan.
    Rollback {
        #[command(flatten)]
        target: Target,
        /// The digest of the rollback plan. Needs `--commit`.
        #[arg(long, requires = "commit")]
        approve: Option<String>,
        #[command(flatten)]
        run: Run,
    },
    /// Say which commit to roll back to and what a rollback will not revert.
    /// Changes nothing.
    RollbackAdvice {
        #[command(flatten)]
        target: Target,
        /// Also send the findings to a model for a plain-language note.
        #[arg(long)]
        ai: bool,
        /// Absolute path of the program that asks the model.
        #[arg(long, env = zyvor_dhruva::model::COMMAND_VAR)]
        model_command: Option<PathBuf>,
    },
    /// Delete an application's objects. Without `--approve` it only shows what
    /// would be deleted. Git is not read.
    Remove {
        #[command(flatten)]
        state: AppState,
        /// The digest of the removal preview.
        #[arg(long)]
        approve: Option<String>,
        /// File holding the digest key; created on first use.
        #[arg(long, env = "ZYVOR_DHRUVA_KEY_FILE")]
        key_file: Option<PathBuf>,
        /// Seconds allowed for each call to the cluster.
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// Continue although an earlier run is still marked as running.
        #[arg(long)]
        resume: bool,
        /// An object whose data may be destroyed, as the preview names it. Give
        /// it once for each.
        #[arg(long, value_name = "OBJECT")]
        accept_data_loss: Vec<String>,
    },
    /// Show what was changed outside Git, by whom, and whether to adopt or
    /// revert it. Changes nothing.
    Drift {
        #[command(flatten)]
        target: Target,
        /// Print the report as JSON.
        #[arg(long, conflicts_with = "ai")]
        json: bool,
        #[command(flatten)]
        ai: ai_triage::Args,
    },
    /// Show what is applied and whether the cluster still matches it.
    Status {
        #[command(flatten)]
        state: AppState,
    },
    /// Say why a plan, or the last apply, looks the way it does.
    Explain {
        #[command(subcommand)]
        what: Explain,
    },
    /// Watch each application's ref, plan new commits and apply, in a Job,
    /// what an approver approved. Applications with `autoSync` are applied
    /// without approval when nothing needs confirming.
    Controller(ControllerArgs),
    /// Serve a web console that shows applications, plans and drift. It only
    /// reads, unless approvers are named.
    Console {
        /// The applications, as for `mcp`.
        #[arg(long)]
        config: PathBuf,
        /// Address and port. Anything but loopback needs a token and TLS.
        #[arg(long, default_value = "127.0.0.1:8090")]
        listen: std::net::SocketAddr,
        /// File holding the access token, at least 32 characters.
        #[arg(long, env = "ZYVOR_DHRUVA_CONSOLE_TOKEN_FILE")]
        token_file: Option<PathBuf>,
        /// Certificate chain, PEM.
        #[arg(long, requires = "tls_key")]
        tls_cert: Option<PathBuf>,
        /// Private key, PEM.
        #[arg(long, requires = "tls_cert")]
        tls_key: Option<PathBuf>,
        /// Lets the people in this file approve what the controller holds.
        #[arg(long, requires = "approval_key_file")]
        approvers_file: Option<PathBuf>,
        /// The key shared with the controller, at least 32 bytes.
        #[arg(long, requires = "approvers_file")]
        approval_key_file: Option<PathBuf>,
        /// The controller's namespace.
        #[arg(long, default_value = "zyvor-dhruva")]
        controller_namespace: String,
    },
    /// Serve the Model Context Protocol on standard input and output, for an
    /// agent to read. It cannot approve or change anything.
    Mcp {
        /// JSON file naming the applications the agent may ask about.
        #[arg(long)]
        config: PathBuf,
        /// Also send the free text of cluster messages, which may hold secrets
        /// this tool does not know.
        #[arg(long)]
        cluster_messages: bool,
    },
    /// Have a model turn a question into a read-only query, then run it. The
    /// model is sent the question and the application names only.
    Ask {
        question: String,
        /// The applications, as for `mcp`.
        #[arg(long)]
        config: PathBuf,
        /// Absolute path of the program that asks the model.
        #[arg(long, env = model::COMMAND_VAR)]
        model_command: PathBuf,
        /// Print the chosen query and do not run it.
        #[arg(long)]
        show_query: bool,
    },
    /// Say in plain words what applying a commit would do, then show the
    /// exact changes. Changes nothing.
    Summarize {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        ai: ai_review::Args,
    },
    /// Show what depends on what, from files. Reads no cluster.
    Map(depmap::Args),
    /// Suggest rules for fields that differ on every plan. Changes nothing.
    Noise {
        #[command(flatten)]
        target: Target,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Write each rule, with its test cases, to a new file here.
        #[arg(long, value_name = "DIRECTORY")]
        out: Option<PathBuf>,
    },
    /// Run the test cases of rule files. Needs no cluster.
    NoiseCheck {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Say whether VMs are stopped on purpose or broken. Changes nothing.
    VmHealth {
        #[arg(required = true)]
        names: Vec<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long)]
        json: bool,
    },
    /// Say whether VMs can live migrate, and why not. Starts no migration.
    VmMigratable {
        #[arg(required = true)]
        names: Vec<String>,
        #[arg(long, short = 'n', default_value = "default")]
        namespace: String,
        #[arg(long)]
        json: bool,
    },
    /// Write a running VM as a manifest to commit to Git. Changes nothing.
    ImportVm {
        name: String,
        #[arg(long, short = 'n', default_value = "default")]
        namespace: String,
        /// Accept cloud-init data written inline, if it holds no credential.
        #[arg(long)]
        allow_inline_user_data: bool,
    },
    /// Compare two environments' manifests. Reads Git only.
    Compare(Box<zyvor_dhruva::compare::cli::CompareArgs>),
    /// Check a commit for removed Kubernetes APIs and risky CRD changes.
    Upgrade {
        #[command(flatten)]
        target: Target,
        /// The Kubernetes release to check against, such as 1.34.
        #[arg(long)]
        kube_version: String,
        /// Compare definitions with those of this earlier commit.
        #[arg(long, conflicts_with = "live")]
        against: Option<String>,
        /// Compare definitions with those in the cluster. Only reads them.
        #[arg(long)]
        live: bool,
        #[arg(long)]
        json: bool,
    },
    Audit(zyvor_dhruva::audit::cli::Args),
    Lint(zyvor_dhruva::lint::cli::Args),
    /// List the deployments of an application.
    History {
        #[command(flatten)]
        state: AppState,
    },
    /// Deployments and Kubernetes events in order of time. Changes nothing.
    Timeline {
        #[arg(long)]
        app: String,
        #[arg(long, default_value = "default")]
        state_namespace: String,
        /// Seconds after a deployment in which an event is shown with it.
        #[arg(long, default_value_t = 900)]
        window: u64,
        /// Show normal events too, not only warnings.
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Draft an incident report in Markdown, for a person to finish and
    /// publish. Changes nothing in the cluster and sends nothing anywhere.
    Incident {
        #[command(flatten)]
        state: AppState,
        /// Seconds after a deployment in which an event is shown with it.
        #[arg(long, default_value_t = 900)]
        window: u64,
        /// Include normal events too, not only warnings.
        #[arg(long)]
        all: bool,
        /// Write to this new file instead of standard output.
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        #[command(flatten)]
        ai: ai_triage::Args,
    },
    /// Explain why a deployment or deletion is stuck. Changes nothing.
    Doctor {
        #[arg(long)]
        app: String,
        #[arg(long, default_value = "default")]
        state_namespace: String,
        /// Also examine this object, as "apiVersion Kind [namespace/]name".
        /// Give it once for each.
        #[arg(long, value_name = "OBJECT")]
        object: Vec<String>,
        /// Print the report as JSON.
        #[arg(long, conflicts_with = "ai")]
        json: bool,
        #[command(flatten)]
        ai: ai_triage::Args,
    },
}

#[derive(Args)]
struct ControllerArgs {
    /// The applications, as for `mcp`, each with `autoSync`, `serviceAccount`
    /// and `timeout` if wanted.
    #[arg(long)]
    config: PathBuf,
    /// Where the controller keeps its ConfigMaps and runs Jobs.
    #[arg(long, default_value = "zyvor-dhruva")]
    namespace: String,
    /// The image of the deploy Job.
    #[arg(long)]
    image: String,
    /// The digest key. It is not created here.
    #[arg(long, env = "ZYVOR_DHRUVA_KEY_FILE")]
    key_file: PathBuf,
    /// The key shared with the console, at least 32 bytes.
    #[arg(long)]
    approval_key_file: PathBuf,
    /// Secret the Job reads the digest key from, under `key`.
    #[arg(long, default_value = "dhruva-digest-key")]
    key_secret: String,
    /// Secret with `username`, `token` and `host` for the Job.
    #[arg(long)]
    git_https_secret: Option<String>,
    /// Secret with `key` and `known_hosts` for the Job.
    #[arg(long)]
    git_ssh_secret: Option<String>,
    /// Seconds between looks at each application.
    #[arg(long, default_value_t = 60)]
    interval: u64,
    /// Seconds after which a deploy Job is stopped.
    #[arg(long, default_value_t = 3600)]
    job_deadline: u32,
    /// Look at every application once and exit.
    #[arg(long)]
    once: bool,
}

#[derive(Subcommand)]
// Parsed once, so the size difference costs nothing.
#[allow(clippy::large_enum_variant)]
enum Explain {
    /// Why each object would be created, changed, deleted or kept.
    Plan {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        ai: ai_explain::Args,
    },
    /// Why the last apply or removal failed, or what is unwell since.
    Apply {
        #[command(flatten)]
        state: AppState,
        #[command(flatten)]
        ai: ai_explain::Args,
    },
    /// Why a `VirtualMachineInstanceMigration` failed, or where it stands.
    Migration {
        name: String,
        #[arg(long, short = 'n', default_value = "default")]
        namespace: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args)]
struct AppState {
    #[arg(long)]
    app: String,
    /// Where the history Secret is kept.
    #[arg(long, default_value = "default")]
    state_namespace: String,
}

#[derive(Args)]
struct Run {
    /// Seconds allowed for each wave to become healthy.
    #[arg(long, default_value_t = 300)]
    timeout: u64,
    /// Keep objects that left Git.
    #[arg(long)]
    no_prune: bool,
    /// Take over existing objects that no application owns.
    #[arg(long)]
    adopt: bool,
    /// Take back fields that another tool or person has since set. The plan
    /// lists them as changes.
    #[arg(long)]
    force_conflicts: bool,
    /// Continue although an earlier run is still marked as running.
    #[arg(long)]
    resume: bool,
    /// An object whose data may be destroyed, as the plan names it. Give it
    /// once for each.
    #[arg(long, value_name = "OBJECT")]
    accept_data_loss: Vec<String>,
}

#[derive(Args, Clone)]
struct Target {
    #[arg(long)]
    app: String,
    /// https or ssh URL of the repository.
    #[arg(long)]
    repo: String,
    /// Branch or tag. Ignored when `--commit` is given.
    #[arg(long = "ref", default_value = "main")]
    reference: String,
    /// The full commit ID, to apply exactly what was planned.
    #[arg(long)]
    commit: Option<String>,
    /// Directory in the repository.
    #[arg(long, default_value = ".")]
    path: String,
    /// Absolute path of a kustomize binary. Without it, plain YAML.
    #[arg(long)]
    kustomize: Option<PathBuf>,
    /// Namespace for objects that name none. The only one allowed unless
    /// `--allow-namespace` adds others.
    #[arg(long, default_value = "default")]
    namespace: String,
    #[arg(long)]
    allow_namespace: Vec<String>,
    /// Permit a further namespaced kind, as `group/Kind`.
    #[arg(long)]
    allow_kind: Vec<String>,
    /// Permit a cluster-scoped kind, as `group/Kind` (`/Namespace` for core).
    #[arg(long)]
    allow_cluster_kind: Vec<String>,
    /// Where the history Secret is kept.
    #[arg(long, default_value = "default")]
    state_namespace: String,
    /// File holding the digest key; created on first use.
    #[arg(long, env = "ZYVOR_DHRUVA_KEY_FILE")]
    key_file: Option<PathBuf>,
    /// Allow `file://` repositories, for trying things out.
    #[arg(long, hide = true)]
    allow_file: bool,
    // Only a configuration file sets these, for the controller.
    #[arg(skip)]
    auto_sync: bool,
    #[arg(skip)]
    service_account: Option<String>,
    #[arg(skip)]
    timeout: Option<u64>,
}

struct Tokio(Instant);

impl Clock for Tokio {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse().command).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            warn_line!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn cluster() -> Result<KubeCluster, Failure> {
    Ok(KubeCluster::new(kube::Client::try_default().await?))
}

/// The key that makes digests unguessable. The same one must be used to plan
/// and to apply.
fn key(path: Option<PathBuf>) -> Result<DigestKey, Failure> {
    let path = match path {
        Some(path) => path,
        None => PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?)
            .join(".config/zyvor-dhruva/key"),
    };
    if !path.exists() {
        use std::os::unix::fs::OpenOptionsExt;
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?
            .write_all(&bytes)?;
    }
    DigestKey::new(&std::fs::read(&path)?)
        .ok_or_else(|| "the key file needs at least 32 bytes".into())
}

/// Fetches the commit and renders it.
fn rendered(target: &Target) -> Result<(Revision, String), Failure> {
    let options = source::Options {
        allow_file: target.allow_file,
        ..source::Options::default()
    }
    .ssh_from_env(&target.repo)
    .https_from_env(&target.repo)?;
    let revision = match &target.commit {
        Some(commit) => Revision::parse(commit).ok_or("--commit needs the full commit ID")?,
        None => source::resolve(&target.repo, &target.reference, &options)?,
    };
    let scratch = tempfile::tempdir()?;
    let checkout = source::fetch(
        &target.repo,
        &revision,
        &scratch.path().join("checkout"),
        &options,
    )?;
    let mode = match &target.kustomize {
        Some(binary) => Mode::Kustomize {
            binary: binary.clone(),
        },
        None => Mode::Plain,
    };
    let yaml = render::render(checkout.root(), &target.path, &mode, &Limits::default())?;
    Ok((revision, yaml))
}

fn deployment<'a>(
    target: &'a Target,
    revision: Revision,
    yaml: &'a str,
) -> Result<Deployment<'a>, Failure> {
    let mut namespaces = vec![target.namespace.clone()];
    namespaces.extend(target.allow_namespace.clone());
    let mut policy = Policy::new(namespaces);
    let kind = |text: &str| -> Result<(String, String), Failure> {
        let (group, kind) = text
            .rsplit_once('/')
            .ok_or("kinds are written group/Kind")?;
        Ok((group.to_string(), kind.to_string()))
    };
    for text in &target.allow_kind {
        let (group, name) = kind(text)?;
        policy = policy.allow_kind(&group, &name);
    }
    for text in &target.allow_cluster_kind {
        let (group, name) = kind(text)?;
        policy = policy.allow_cluster_kind(&group, &name);
    }
    Ok(Deployment {
        app: &target.app,
        revision,
        yaml,
        plan_options: PlanOptions {
            default_namespace: target.namespace.clone(),
            ..PlanOptions::default()
        },
        policy,
    })
}

/// The objects of a rendered commit.
fn manifests(target: &Target, yaml: &str) -> Result<Manifests, Failure> {
    let options = PlanOptions {
        default_namespace: target.namespace.clone(),
        ..PlanOptions::default()
    };
    Ok(Manifests::parse(&[yaml], &options)?)
}

/// The cluster's copy of each definition, where it has one.
async fn live_definitions(new: &Manifests) -> Result<Vec<Value>, Failure> {
    let cluster = cluster().await?;
    let mut found = Vec::new();
    for definition in upgrade::definitions(new.objects()) {
        let Some(mut name) = ObjectRef::of(definition) else {
            continue;
        };
        // The only version current clusters serve.
        name.api_version = "apiextensions.k8s.io/v1".into();
        found.extend(cluster.get(&name).await?);
    }
    Ok(found)
}

async fn run(command: Command) -> Result<bool, Failure> {
    match command {
        Command::Plan { target, json } => {
            let key = key(target.key_file.clone())?;
            let (revision, yaml) = rendered(&target)?;
            let deployment = deployment(&target, revision, &yaml)?;
            let cluster = cluster().await?;
            let state = History::new(&cluster, &target.state_namespace)
                .load(&target.app)
                .await?;
            let plan = flow::plan(&cluster, &deployment, &state).await?;
            let preview = plan.preview(&key);
            if json {
                emit_json(&serde_json::to_string_pretty(&preview)?);
            } else {
                summary(&preview);
                let accept = accept_flags(&plan.data_at_risk(true));
                say!();
                say!("To apply exactly this:");
                say!(
                    "  dhruva apply <same options> --commit {} --approve {}{accept}",
                    plan.revision().as_str(),
                    plan.digest(&key)
                );
            }
            Ok(true)
        }
        Command::DataLoss { target, json } => {
            let (revision, yaml) = rendered(&target)?;
            let deployment = deployment(&target, revision, &yaml)?;
            let cluster = cluster().await?;
            let state = History::new(&cluster, &target.state_namespace)
                .load(&target.app)
                .await?;
            let plan = flow::plan(&cluster, &deployment, &state).await?;
            let report = data_loss::review(&cluster, &plan).await?;
            if json {
                emit_json(&serde_json::to_string_pretty(&report.to_json())?);
            } else {
                say!("commit {}", plan.revision().as_str());
                emit_block(&report.text());
            }
            Ok(report.safe())
        }
        Command::Apply {
            target,
            approve,
            approved_by,
            run,
        } => apply(target, &approve, approved_by, run, false).await,
        // `--approve` requires `--commit`, so the target cannot move.
        Command::Rollback {
            target,
            approve: Some(approve),
            run,
        } => apply(target, &approve, None, run, true).await,
        Command::Rollback {
            mut target,
            approve: None,
            ..
        } => {
            let key = key(target.key_file.clone())?;
            let cluster = cluster().await?;
            let state = History::new(&cluster, &target.state_namespace)
                .load(&target.app)
                .await?;
            let commit = flow::rollback_target(&state, target.commit.as_deref())?;
            target.commit = Some(commit.as_str().to_string());
            let (revision, yaml) = rendered(&target)?;
            let deployment = deployment(&target, revision, &yaml)?;
            let plan = flow::rollback_plan(&cluster, &deployment, &state).await?;
            let unverified = state
                .history
                .iter()
                .rev()
                .find(|s| s.status == "succeeded" && s.commit == commit.as_str())
                .is_some_and(|s| s.rendered.is_none());
            say!(
                "ROLLBACK from {} to {}",
                state.applied_commit().unwrap_or("(nothing applied)"),
                commit.as_str()
            );
            if unverified {
                say!(
                    "note: this deployment predates render records, so it cannot be \
                     checked that these are the objects applied then"
                );
            }
            summary(&plan.preview(&key));
            say!("A rollback does not revert:");
            for item in flow::NOT_REVERTED {
                say!("  - {item}");
            }
            say!();
            say!("To roll back exactly this:");
            say!(
                "  dhruva rollback <same options> --commit {} --approve {}{}",
                commit.as_str(),
                plan.digest(&key),
                accept_flags(&plan.data_at_risk(true))
            );
            Ok(true)
        }
        Command::RollbackAdvice {
            target,
            ai,
            model_command,
        } => advise_rollback(target, ai, model_command).await,
        Command::Remove {
            state,
            approve,
            key_file,
            timeout,
            resume,
            accept_data_loss,
        } => {
            let key = key(key_file)?;
            let cluster = cluster().await?;
            let history = History::new(&cluster, &state.state_namespace);
            let Some(approve) = approve else {
                let loaded = history.load(&state.app).await?;
                let removal = flow::removal(&cluster, &state.app, &loaded).await?;
                show_removal(&removal, &key);
                return Ok(true);
            };
            let cancel = cancel_on_interrupt();
            let options = Options {
                timeout: Duration::from_secs(timeout),
                ..Options::default()
            };
            let approval = Approval {
                digest: &approve,
                key: &key,
                resume,
                accept_data_loss: &accept_data_loss,
            };
            let record = flow::remove(
                &cluster,
                &Tokio(Instant::now()),
                &history,
                &state.app,
                approval,
                options,
                &cancel,
            )
            .await?;
            report(&record);
            if record.status == Status::Succeeded {
                say!("Deletion was accepted by the cluster; finalizers may still be running.");
            }
            Ok(record.status == Status::Succeeded)
        }
        Command::Drift { target, json, ai } => {
            let model = ai.model()?;
            let (revision, yaml) = rendered(&target)?;
            let deployment = deployment(&target, revision, &yaml)?;
            let cluster = cluster().await?;
            let state = History::new(&cluster, &target.state_namespace)
                .load(&target.app)
                .await?;
            let report = zyvor_dhruva::drift::triage(&cluster, &deployment, &state).await?;
            if json {
                emit_json(&serde_json::to_string_pretty(&report.to_json())?);
            } else {
                emit_block(&report.text());
            }
            if let Some(model) = model.filter(|_| !report.objects.is_empty()) {
                sending(
                    &model,
                    "changed object names, field paths and writers (no values)",
                );
                let note = tokio::task::block_in_place(|| ai_triage::drift_note(&model, &report));
                show_note(note);
            }
            Ok(true)
        }
        Command::Status { state } => {
            let cluster = cluster().await?;
            let history = History::new(&cluster, &state.state_namespace);
            show_status(&flow::status(&cluster, &history, &state.app).await?);
            Ok(true)
        }
        Command::Explain {
            what: Explain::Plan { target, ai },
        } => {
            let ai = ai.assistant()?;
            let (revision, yaml) = rendered(&target)?;
            let deployment = deployment(&target, revision, &yaml)?;
            let cluster = cluster().await?;
            let state = History::new(&cluster, &target.state_namespace)
                .load(&target.app)
                .await?;
            let (_, explanation) = flow::explain_plan(&cluster, &deployment, &state).await?;
            show_explanation(&explanation);
            if let Some(ai) = ai {
                ai.plan(&explanation)?;
            }
            Ok(true)
        }
        Command::Explain {
            what: Explain::Apply { state, ai },
        } => {
            let ai = ai.assistant()?;
            let cluster = cluster().await?;
            let loaded = History::new(&cluster, &state.state_namespace)
                .load(&state.app)
                .await?;
            show_explanation(&flow::explain_apply(&cluster, &loaded).await?);
            if let Some(ai) = ai {
                ai.apply(&cluster, &loaded).await?;
            }
            Ok(true)
        }
        Command::Console {
            config,
            listen,
            token_file,
            tls_cert,
            tls_key,
            approvers_file,
            approval_key_file,
            controller_namespace,
        } => {
            let approvals = approvers_file
                .zip(approval_key_file)
                .map(|(people, key)| (people, key, controller_namespace));
            web(config, listen, token_file, tls_cert.zip(tls_key), approvals).await
        }
        Command::Controller(args) => control(args).await,
        Command::Explain {
            what:
                Explain::Migration {
                    name,
                    namespace,
                    json,
                },
        } => explain_migration(&namespace, &name, json).await,
        Command::Mcp {
            config,
            cluster_messages,
        } => serve(config, cluster_messages).await,
        Command::Ask {
            question,
            config,
            model_command,
            show_query,
        } => ask_model(&question, config, model_command, show_query).await,
        Command::Summarize { target, ai } => {
            let model = ai.model()?;
            let key = key(target.key_file.clone())?;
            let (revision, yaml) = rendered(&target)?;
            let deployment = deployment(&target, revision, &yaml)?;
            let cluster = cluster().await?;
            let state = History::new(&cluster, &target.state_namespace)
                .load(&target.app)
                .await?;
            let plan = flow::plan(&cluster, &deployment, &state).await?;
            emit_block(&zyvor_dhruva::plain::describe(&plan, &key));
            if let Some(model) = model {
                ai_review::print(&model, &plan.preview(&key));
            }
            Ok(true)
        }
        Command::Map(args) => {
            emit_block(&depmap::run(&args)?);
            Ok(true)
        }
        Command::Noise { target, json, out } => {
            let (revision, yaml) = rendered(&target)?;
            let deployment = deployment(&target, revision, &yaml)?;
            let cluster = cluster().await?;
            let state = History::new(&cluster, &target.state_namespace)
                .load(&target.app)
                .await?;
            let report = noise::analyse(&cluster, &deployment, &state).await?;
            if json {
                emit_json(&format!("{:#}", report.to_json()));
            } else {
                emit_block(&report.text());
            }
            if let Some(directory) = out {
                for file in report.write_rules(&directory)? {
                    warn_line!("wrote {file}");
                }
            }
            Ok(true)
        }
        Command::NoiseCheck { files } => {
            let mut passed = true;
            for file in files {
                let result = std::fs::read(&file)
                    .map_err(|e| e.to_string())
                    .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
                    .and_then(|value| noise::Rule::from_json(&value))
                    .and_then(|rule| rule.check());
                match result {
                    Ok(()) => say!("ok      {}", file.display()),
                    Err(e) => {
                        passed = false;
                        say!("failed  {}: {e}", file.display());
                    }
                }
            }
            Ok(passed)
        }
        Command::VmHealth {
            names,
            namespace,
            json,
        } => vm_health(&namespace, &names, json).await,
        Command::VmMigratable {
            names,
            namespace,
            json,
        } => vm_migratable(&namespace, &names, json).await,
        Command::ImportVm {
            name,
            namespace,
            allow_inline_user_data,
        } => import_vm(&namespace, &name, allow_inline_user_data).await,
        Command::Compare(args) => {
            zyvor_dhruva::compare::cli::run(&args)?;
            Ok(true)
        }
        Command::Upgrade {
            mut target,
            kube_version,
            against,
            live,
            json,
        } => {
            let release = Release::parse(&kube_version).ok_or("--kube-version is written 1.34")?;
            let (revision, yaml) = rendered(&target)?;
            let new = manifests(&target, &yaml)?;
            let previous = if let Some(commit) = against {
                target.commit = Some(commit);
                let (_, yaml) = rendered(&target)?;
                manifests(&target, &yaml)?.objects().to_vec()
            } else if live {
                live_definitions(&new).await?
            } else {
                Vec::new()
            };
            let report = upgrade::advise(new.objects(), &previous, release);
            if json {
                emit_json(&serde_json::to_string_pretty(&report.to_json())?);
            } else {
                say!("commit {} on Kubernetes {release}", revision.as_str());
                emit_block(&format!("{report}\n"));
            }
            Ok(!report.is_breaking())
        }
        Command::Audit(args) => {
            args.run()?;
            Ok(true)
        }
        Command::Lint(args) => Ok(args.run()?),
        Command::History { state } => {
            let cluster = cluster().await?;
            let state = History::new(&cluster, state.state_namespace)
                .load(&state.app)
                .await?;
            for entry in &state.history {
                let error = entry.error.as_deref().unwrap_or("");
                let by = match &entry.approved_by {
                    Some(name) => format!("  approved by {name}"),
                    None => String::new(),
                };
                say!("{}  {}{by}  {error}", entry.commit, entry.status);
            }
            Ok(true)
        }
        Command::Timeline {
            app,
            state_namespace,
            window,
            all,
            json,
        } => {
            let client = kube::Client::try_default().await?;
            let cluster = KubeCluster::new(client.clone());
            let state = History::new(&cluster, state_namespace).load(&app).await?;
            let options = timeline::Options { window, all };
            let found = timeline::timeline(&KubeEvents::new(client), &app, &state, options).await;
            if json {
                emit_json(&serde_json::to_string_pretty(&found.to_json())?);
            } else {
                emit_block(&found.to_text());
            }
            Ok(true)
        }
        Command::Incident {
            state,
            window,
            all,
            out,
            ai,
        } => incident_draft(state, window, all, out, ai.model()?).await,
        Command::Doctor {
            app,
            state_namespace,
            object,
            json,
            ai,
        } => {
            let model = ai.model()?;
            let extra = object
                .iter()
                .map(|text| {
                    doctor::parse_object(text)
                        .ok_or("--object is \"apiVersion Kind [namespace/]name\"")
                })
                .collect::<Result<Vec<_>, _>>()?;
            let cluster = cluster().await?;
            let history = History::new(&cluster, state_namespace);
            let report = doctor::examine(&cluster, &history, &app, &extra).await?;
            if json {
                emit_json(&serde_json::to_string_pretty(&report.to_json())?);
            } else {
                diagnosis(&report);
            }
            if let Some(model) = model.filter(|_| !report.findings.is_empty()) {
                sending(
                    &model,
                    "findings and the cluster's messages, secrets withheld,",
                );
                let note = tokio::task::block_in_place(|| ai_triage::doctor_note(&model, &report));
                show_note(note);
            }
            Ok(report.clear() && (report.known || !extra.is_empty()))
        }
    }
}

/// Says what leaves, before it does.
fn sending(model: &Model, what: &str) {
    warn_line!("sending {what} to {}", model.program().display());
}

/// A model that fails leaves the report as it is.
fn show_note(note: Result<String, model::ModelError>) {
    match note {
        Ok(note) => emit_block(&format!("\n{note}")),
        Err(e) => warn_line!("no note from a model: {e}; the report above is complete"),
    }
}

/// `false` when something asked about could not be read.
async fn ask_model(
    question: &str,
    config: PathBuf,
    command: PathBuf,
    show_query: bool,
) -> Result<bool, Failure> {
    let source = Configured::read(&config)?;
    let model = Model::new(command)?;
    let request = ask::Request::new(question, mcp::Source::apps(&source))?;
    warn_line!(
        "ask: sending the question and {} application names to {}",
        request.apps(),
        model.program().display()
    );
    let query = request.choose(&model)?;
    say!("query: {}", query.to_json());
    if show_query {
        return Ok(true);
    }
    let report = ask::run(cluster().await?, &source, &query).await?;
    emit_block(&report.text);
    Ok(report.complete)
}

/// Reads the history and the cluster. Data leaves only with `--ai`.
async fn advise_rollback(
    mut target: Target,
    ai: bool,
    model_command: Option<PathBuf>,
) -> Result<bool, Failure> {
    let model = rollback_advice::model(ai, model_command)?;
    let cluster = cluster().await?;
    let state = History::new(&cluster, &target.state_namespace)
        .load(&target.app)
        .await?;
    let commit = flow::rollback_target(&state, target.commit.as_deref())?;
    target.commit = Some(commit.as_str().to_string());
    let (revision, yaml) = rendered(&target)?;
    let deployment = deployment(&target, revision, &yaml)?;
    let advice = rollback_advice::advise(&cluster, &deployment, &state).await?;
    emit_block(&advice.text());
    if let Some(model) = model {
        let context = advice.bundle();
        warn_line!(
            "sending the findings (object names, field paths, commit IDs) to {}",
            model.program().display()
        );
        if context["complete"] != true {
            warn_line!("not every finding fits or may be sent; the note covers only a part");
        }
        let note = tokio::task::block_in_place(|| rollback_advice::note(&model, &context))?;
        emit_block(&note);
    }
    Ok(true)
}

/// Reads the history, events, status and evidence, and drafts a report.
async fn incident_draft(
    app: AppState,
    window: u64,
    all: bool,
    out: Option<PathBuf>,
    model: Option<Model>,
) -> Result<bool, Failure> {
    let client = kube::Client::try_default().await?;
    let cluster = KubeCluster::new(client.clone());
    let history = History::new(&cluster, &app.state_namespace);
    let state = history.load(&app.app).await?;
    let options = timeline::Options { window, all };
    let found = timeline::timeline(&KubeEvents::new(client), &app.app, &state, options).await;
    // A part that cannot be read is said in the draft, not a reason to stop.
    let status = flow::status(&cluster, &history, &app.app).await;
    let explanation = flow::explain_apply(&cluster, &state).await;
    let mut text = incident::draft(&incident::Evidence {
        timeline: &found,
        status: status.as_ref().map_err(ToString::to_string),
        explanation: explanation.as_ref().map_err(ToString::to_string),
        window,
        made_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs(),
    });
    if let Some(model) = model {
        sending(&model, "deployments and event messages, secrets withheld,");
        match tokio::task::block_in_place(|| ai_triage::incident_section(&model, &found)) {
            Ok(section) => text.push_str(&section),
            Err(e) => warn_line!("no questions from a model: {e}; the draft is complete"),
        }
    }
    match out {
        Some(path) => {
            use std::os::unix::fs::OpenOptionsExt;
            // Never over an existing file, which may have been edited.
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .and_then(|mut file| file.write_all(text.as_bytes()))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            warn_line!("wrote {}", path.display());
        }
        None => emit_block(&text),
    }
    Ok(true)
}

/// The applications of an MCP configuration file.
struct Configured(Vec<Target>);

impl Configured {
    /// `{"apps": [{"app": "shop", "repo": "...", ...}]}`, with the names of the
    /// command's options in camel case. Unknown names are refused.
    fn read(path: &std::path::Path) -> Result<Self, Failure> {
        let value: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        let apps = value["apps"]
            .as_array()
            .filter(|_| value.as_object().is_some_and(|o| o.len() == 1))
            .ok_or("the configuration is an object with only a list `apps`")?;
        apps.iter()
            .map(configured)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

fn configured(value: &Value) -> Result<Target, Failure> {
    let mut target = Target {
        app: String::new(),
        repo: String::new(),
        reference: "main".into(),
        commit: None,
        path: ".".into(),
        kustomize: None,
        namespace: "default".into(),
        allow_namespace: Vec::new(),
        allow_kind: Vec::new(),
        allow_cluster_kind: Vec::new(),
        state_namespace: "default".into(),
        key_file: None,
        allow_file: false,
        auto_sync: false,
        service_account: None,
        timeout: None,
    };
    for (name, value) in value.as_object().ok_or("each application is an object")? {
        let wrong = || format!("`{name}` is unknown or has the wrong type");
        let text = || value.as_str().map(str::to_string).ok_or_else(wrong);
        let list = || {
            value
                .as_array()
                .and_then(|l| l.iter().map(|v| v.as_str().map(str::to_string)).collect())
                .ok_or_else(wrong)
        };
        match name.as_str() {
            "app" => target.app = text()?,
            "repo" => target.repo = text()?,
            "ref" => target.reference = text()?,
            "path" => target.path = text()?,
            "kustomize" => target.kustomize = Some(text()?.into()),
            "namespace" => target.namespace = text()?,
            "allowNamespace" => target.allow_namespace = list()?,
            "allowKind" => target.allow_kind = list()?,
            "allowClusterKind" => target.allow_cluster_kind = list()?,
            "stateNamespace" => target.state_namespace = text()?,
            "autoSync" => target.auto_sync = value.as_bool().ok_or_else(wrong)?,
            "serviceAccount" => target.service_account = Some(text()?),
            "timeout" => target.timeout = Some(value.as_u64().ok_or_else(wrong)?),
            _ => return Err(wrong().into()),
        }
    }
    if target.app.is_empty() || target.repo.is_empty() {
        return Err("each application needs `app` and `repo`".into());
    }
    Ok(target)
}

impl mcp::Source for Configured {
    fn apps(&self) -> Vec<mcp::App> {
        self.0
            .iter()
            .map(|t| mcp::App {
                name: t.app.clone(),
                state_namespace: t.state_namespace.clone(),
            })
            .collect()
    }

    fn render(&self, app: &str, commit: Option<&Revision>) -> Result<mcp::Rendered, String> {
        let found = self.0.iter().find(|t| t.app == app);
        let mut target = found.ok_or("not a configured application")?.clone();
        target.commit = commit.map(|c| c.as_str().to_string());
        let (revision, yaml) = rendered(&target).map_err(|e| e.to_string())?;
        let made = deployment(&target, revision.clone(), &yaml).map_err(|e| e.to_string())?;
        let (plan_options, policy) = (made.plan_options, made.policy);
        Ok(mcp::Rendered {
            revision,
            yaml,
            plan_options,
            policy,
        })
    }
}

/// Applications whose fetching may block, for a server with more than one
/// thread.
struct Blocking(Configured);

impl mcp::Source for Blocking {
    fn apps(&self) -> Vec<mcp::App> {
        self.0.apps()
    }

    fn render(&self, app: &str, commit: Option<&Revision>) -> Result<mcp::Rendered, String> {
        tokio::task::block_in_place(|| self.0.render(app, commit))
    }
}

async fn web(
    config: PathBuf,
    listen: std::net::SocketAddr,
    token_file: Option<PathBuf>,
    tls: Option<(PathBuf, PathBuf)>,
    approvals: Option<(PathBuf, PathBuf, String)>,
) -> Result<bool, Failure> {
    let token = token_file
        .map(|path| std::fs::read_to_string(path).map(|t| t.trim().to_string()))
        .transpose()?;
    let approvals = approvals
        .map(|(people, key, namespace)| -> Result<_, Failure> {
            let people = Approvers::parse(&std::fs::read_to_string(people)?)?;
            Ok((people, approval_key(&key)?, namespace))
        })
        .transpose()?;
    let (approvers, desk) = match approvals {
        Some((people, seal, namespace)) => (Some(people), Some((seal, namespace))),
        None => (None, None),
    };
    let settings = http::Settings {
        listen,
        token,
        tls,
        approvers,
    };
    settings.check()?;
    let scheme = if settings.tls.is_some() {
        "https"
    } else {
        "http"
    };
    let source = Blocking(Configured::read(&config)?);
    let apps = source.0 .0.iter().map(|t| t.app.clone()).collect();
    let desk = match desk {
        Some((seal, namespace)) => {
            warn_line!("console: approvals are on, for the controller in {namespace}");
            Some(Desk::new(cluster().await?, namespace, seal, apps))
        }
        None => None,
    };
    let api = http::api(Console::new(cluster().await?, source), desk);
    http::serve(settings, api, |bound| {
        warn_line!("console: {scheme}://{bound}/");
    })
    .await?;
    Ok(true)
}

fn approval_key(path: &std::path::Path) -> Result<Seal, Failure> {
    Seal::new(&std::fs::read(path)?)
        .ok_or_else(|| "the approval key file needs at least 32 bytes".into())
}

/// The repository of one application, for the controller. Fetching blocks.
struct Watched(Target);

impl Repository for Watched {
    fn head(&self) -> Result<Revision, String> {
        tokio::task::block_in_place(|| {
            let target = &self.0;
            let options = source::Options {
                allow_file: target.allow_file,
                ..source::Options::default()
            }
            .ssh_from_env(&target.repo)
            .https_from_env(&target.repo)
            .map_err(|e| e.to_string())?;
            source::resolve(&target.repo, &target.reference, &options).map_err(|e| e.to_string())
        })
    }

    fn render(&self, commit: &Revision) -> Result<mcp::Rendered, String> {
        let source = Configured(vec![self.0.clone()]);
        tokio::task::block_in_place(|| mcp::Source::render(&source, &self.0.app, Some(commit)))
    }
}

/// The options of `apply` that plan exactly as the controller does. Written
/// `--name=value`, so that no value can be read as another option.
fn apply_args(target: &Target) -> Vec<String> {
    let mut args = vec!["apply".to_string()];
    let mut option = |name: &str, value: &str| args.push(format!("--{name}={value}"));
    option("app", &target.app);
    option("repo", &target.repo);
    option("path", &target.path);
    option("namespace", &target.namespace);
    option("state-namespace", &target.state_namespace);
    for namespace in &target.allow_namespace {
        option("allow-namespace", namespace);
    }
    for kind in &target.allow_kind {
        option("allow-kind", kind);
    }
    for kind in &target.allow_cluster_kind {
        option("allow-cluster-kind", kind);
    }
    if let Some(kustomize) = &target.kustomize {
        option("kustomize", &kustomize.to_string_lossy());
    }
    if let Some(timeout) = target.timeout {
        option("timeout", &timeout.to_string());
    }
    args
}

fn managed(target: &Target, args: &ControllerArgs) -> Managed {
    Managed {
        app: target.app.clone(),
        state_namespace: target.state_namespace.clone(),
        auto_sync: target.auto_sync,
        job: JobSpec {
            image: args.image.clone(),
            service_account: target
                .service_account
                .clone()
                .unwrap_or_else(|| format!("dhruva-deploy-{}", target.app)),
            args: apply_args(target),
            digest_key_secret: args.key_secret.clone(),
            git_https_secret: args.git_https_secret.clone(),
            git_ssh_secret: args.git_ssh_secret.clone(),
            deadline_seconds: args.job_deadline,
        },
    }
}

/// Looks at every application, forever unless `--once`. It keeps nothing in
/// memory that matters, so it can be stopped at any moment.
async fn control(args: ControllerArgs) -> Result<bool, Failure> {
    let keys = Keys {
        // Read, never created: a new key would match nothing the Job computes.
        digest: DigestKey::new(&std::fs::read(&args.key_file)?)
            .ok_or("the key file needs at least 32 bytes")?,
        approval: approval_key(&args.approval_key_file)?,
    };
    let apps: Vec<(Managed, Watched)> = Configured::read(&args.config)?
        .0
        .into_iter()
        .map(|target| (managed(&target, &args), Watched(target)))
        .collect();
    let mut names: Vec<&str> = apps.iter().map(|(m, _)| m.app.as_str()).collect();
    names.sort_unstable();
    if names.windows(2).any(|w| w[0] == w[1]) {
        return Err("two applications have the same name".into());
    }
    let cluster = cluster().await?;
    for (app, _) in apps.iter().filter(|(m, _)| m.auto_sync) {
        warn_line!(
            "controller: {}: auto-sync is on; commits nobody approved will be applied",
            app.app
        );
    }
    let mut last = std::collections::BTreeMap::new();
    loop {
        let mut fine = true;
        for (app, repository) in &apps {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            let found =
                controller::step(&cluster, repository, &args.namespace, app, &keys, now).await;
            let line = match found {
                Ok(state) => {
                    let by = state.attempt.as_ref().map_or("", |a| a.by.as_str());
                    let note = state.note.as_deref().unwrap_or("");
                    let commit = state.commit;
                    format!("{} {commit} {by} {note}", state.phase.as_str())
                }
                Err(e) => {
                    fine = false;
                    format!("error: {e}")
                }
            };
            // Said once, not at every look.
            if last.get(&app.app) != Some(&line) {
                warn_line!("controller: {}: {line}", app.app);
                last.insert(app.app.clone(), line);
            }
        }
        if args.once {
            return Ok(fine);
        }
        tokio::time::sleep(Duration::from_secs(args.interval.max(5))).await;
    }
}

/// One request per line, one answer per line. Standard output carries nothing
/// else; what was asked is logged to standard error.
async fn serve(config: PathBuf, cluster_messages: bool) -> Result<bool, Failure> {
    use std::io::BufRead;
    let source = Configured::read(&config)?;
    let mut server = mcp::Server::new(cluster().await?, source);
    if cluster_messages {
        server = server.with_cluster_messages();
    }
    let mut input = std::io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        // Never more than a request may be, and one byte to tell that it was.
        let limit = mcp::MAX_REQUEST as u64 + 1;
        if (&mut input).take(limit).read_until(b'\n', &mut line)? == 0 {
            return Ok(true);
        }
        if line.len() > mcp::MAX_REQUEST {
            return Err("a request is too large".into());
        }
        let text = String::from_utf8_lossy(&line);
        if text.trim().is_empty() {
            continue;
        }
        let mut log = |message: &str| warn_line!("mcp: {message}");
        if let Some(answer) = server.handle(text.trim(), &mut log).await {
            emit_json(&answer.to_string());
            std::io::stdout().flush()?;
        }
    }
}

fn cancel_on_interrupt() -> CancelToken {
    let cancel = CancelToken::new();
    let on_interrupt = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            on_interrupt.cancel();
        }
    });
    cancel
}

/// An approved apply, or rollback.
async fn apply(
    target: Target,
    approve: &str,
    approved_by: Option<String>,
    run: Run,
    back: bool,
) -> Result<bool, Failure> {
    let key = key(target.key_file.clone())?;
    let (revision, yaml) = rendered(&target)?;
    let deployment = deployment(&target, revision, &yaml)?;
    let mut cluster = cluster().await?;
    if run.force_conflicts {
        cluster = cluster.force_conflicts();
    }
    let history = History::new(&cluster, &target.state_namespace).approved_by(approved_by);
    let cancel = cancel_on_interrupt();
    let options = Options {
        timeout: Duration::from_secs(run.timeout),
        prune: !run.no_prune,
        adopt_unowned: run.adopt,
        ..Options::default()
    };
    let approval = Approval {
        digest: approve,
        key: &key,
        resume: run.resume,
        accept_data_loss: &run.accept_data_loss,
    };
    let clock = Tokio(Instant::now());
    let record = if back {
        flow::rollback(
            &cluster,
            &clock,
            &history,
            &deployment,
            approval,
            options,
            &cancel,
        )
        .await?
    } else {
        flow::apply(
            &cluster,
            &clock,
            &history,
            &deployment,
            approval,
            options,
            &cancel,
        )
        .await?
    };
    report(&record);
    if let Some(error) = &record.error {
        if !run.force_conflicts && error.contains("conflict with") {
            say!("To overwrite what was changed outside Git, add --force-conflicts.");
        }
        say!(
            "To see why: dhruva explain apply --app {} --state-namespace {}",
            target.app,
            target.state_namespace
        );
    }
    Ok(record.status == Status::Succeeded)
}

fn report(record: &Record) {
    for result in &record.results {
        say!("{:?}  {}", result.action, result.object);
        if let Some(message) = &result.message {
            say!("    {message}");
        }
    }
    say!("{:?}", record.status);
    if let Some(error) = &record.error {
        say!("{error}");
    }
}

fn accept_flags(objects: &[String]) -> String {
    objects
        .iter()
        .map(|object| format!(" --accept-data-loss {}", term::shell_word(object)))
        .collect()
}

fn show_removal(removal: &Removal, key: &DigestKey) {
    let preview = removal.plan().preview(key);
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    say!("REMOVE: nothing has been changed yet");
    for item in preview["delete"].as_array().into_iter().flatten() {
        say!("delete    {}", text(&item["object"]));
    }
    for object in preview["leftAlone"].as_array().into_iter().flatten() {
        say!(
            "release   {}  (not marked as this application's; it stays)",
            text(object)
        );
    }
    for item in preview["keep"].as_array().into_iter().flatten() {
        say!(
            "keep      {}  ({})",
            text(&item["object"]),
            text(&item["reason"])
        );
    }
    risks(&preview);
    say!();
    say!("To delete exactly what is listed as delete:");
    say!(
        "  dhruva remove <same options> --approve {}{}",
        removal.digest(key),
        accept_flags(&removal.plan().data_at_risk(true))
    );
}

fn show_status(status: &flow::AppStatus) {
    say!(
        "applied commit: {}",
        status.applied.as_deref().unwrap_or("none")
    );
    match &status.latest {
        Some(latest) => say!("latest run:     {} of {}", latest.status, latest.commit),
        None => say!("latest run:     none"),
    }
    if let Some(error) = status.latest.as_ref().and_then(|l| l.error.as_ref()) {
        say!("                {error}");
    }
    match &status.locked_by {
        Some(holder) => say!("locked:         by {holder}"),
        None => say!("locked:         no"),
    }
    if status.unfinished && status.locked_by.is_none() {
        say!("the latest run did not finish");
    }
    for o in &status.objects {
        let state = match &o.state {
            ObjectState::InSync => "in sync".to_string(),
            ObjectState::Differs(paths) => format!("differs: {}", paths.join(", ")),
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
        say!("  {}  {state}{health}", o.object);
    }
    if status.differs() {
        say!("The cluster differs from what was recorded.");
    } else if !status.objects.is_empty() {
        say!("The cluster matches what was recorded. Git was not read; use plan for that.");
    }
}

fn show_explanation(explanation: &Explanation) {
    for line in &explanation.summary {
        say!("{line}");
    }
    for finding in &explanation.findings {
        say!("{}", finding.object);
        for fact in &finding.facts {
            say!("  {fact}");
        }
    }
    if explanation.findings.is_empty() {
        say!("nothing more to explain");
    }
}

fn risks(preview: &Value) {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let risks = preview["risks"].as_array().into_iter().flatten();
    for (i, risk) in risks.enumerate() {
        if i == 0 {
            say!("risks:");
        }
        say!(
            "  {:<10}{}: {}",
            text(&risk["kind"]),
            text(&risk["object"]),
            text(&risk["reason"])
        );
    }
}

fn diagnosis(report: &doctor::Report) {
    if !report.known {
        say!("no history for this application in this state namespace");
    }
    for finding in &report.findings {
        say!(
            "{:<9}{}: {}",
            finding.severity.name(),
            finding.subject,
            finding.cause
        );
        for quote in &finding.quoted {
            say!("         {}: {:?}", quote.field, quote.text);
        }
        say!("         next: {}", finding.next);
    }
    for (object, why) in &report.unchecked {
        say!("unknown  {object}: could not be read: {why:?}");
    }
    say!(
        "{} objects examined, {} findings",
        report.examined,
        report.findings.len()
    );
}

/// `false` when a VM is missing or needs attention.
async fn vm_health(namespace: &str, names: &[String], json: bool) -> Result<bool, Failure> {
    let cluster = cluster().await?;
    let mut fine = true;
    for name in names {
        let Some(found) = zyvor_dhruva::vm_health::inspect(&cluster, namespace, name).await? else {
            warn_line!("{namespace}/{name}: no such VirtualMachine");
            fine = false;
            continue;
        };
        fine &= !found.verdict.needs_attention();
        if json {
            let mut out = found.to_json();
            out["namespace"] = namespace.into();
            out["name"] = name.as_str().into();
            emit_json(&out.to_string());
        } else {
            emit_block(&format!("{namespace}/{name}  {found}\n"));
        }
    }
    Ok(fine)
}

/// `false` unless every VM is found and can migrate.
async fn vm_migratable(namespace: &str, names: &[String], json: bool) -> Result<bool, Failure> {
    let cluster = cluster().await?;
    let mut all = true;
    for name in names {
        let Some(found) = vm_migration::inspect(&cluster, namespace, name).await? else {
            warn_line!("{namespace}/{name}: no such VirtualMachine or instance");
            all = false;
            continue;
        };
        all &= found.answer == vm_migration::Answer::Yes;
        if json {
            let mut out = found.to_json();
            out["namespace"] = namespace.into();
            out["name"] = name.as_str().into();
            emit_json(&out.to_string());
        } else {
            say!("{namespace}/{name}  {}", found.answer.as_str());
            for line in found.lines() {
                say!("  {line}");
            }
        }
    }
    Ok(all)
}

/// `false` when there is no such migration or it failed.
async fn explain_migration(namespace: &str, name: &str, json: bool) -> Result<bool, Failure> {
    let cluster = cluster().await?;
    let Some(found) = vm_migration::explain(&cluster, namespace, name).await? else {
        warn_line!("{namespace}/{name}: no such VirtualMachineInstanceMigration");
        return Ok(false);
    };
    if json {
        let mut out = found.to_json();
        out["namespace"] = namespace.into();
        out["name"] = name.into();
        emit_json(&out.to_string());
    } else {
        say!("{namespace}/{name}  {}", found.summary);
        for line in found.lines() {
            say!("  {line}");
        }
    }
    Ok(!found.failed())
}

/// The manifest goes to standard output, the notes to standard error.
async fn import_vm(namespace: &str, name: &str, allow_inline: bool) -> Result<bool, Failure> {
    let target = zyvor_dhruva::object::ObjectRef {
        api_version: "kubevirt.io/v1".into(),
        kind: "VirtualMachine".into(),
        namespace: namespace.into(),
        name: name.into(),
    };
    let cluster = cluster().await?;
    let Some(live) = zyvor_dhruva::cluster::Cluster::get(&cluster, &target).await? else {
        return Err(format!("{namespace}/{name}: no such VirtualMachine").into());
    };
    let found = zyvor_dhruva::import::virtual_machine(&live, allow_inline)?;
    // The import refuses hidden characters, so the text is safe as it is.
    print!("{}", serde_norway::to_string(&found.manifest)?);
    for note in &found.notes {
        warn_line!("note: {note}");
    }
    Ok(true)
}

fn summary(preview: &Value) {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    say!("commit {}", text(&preview["revision"]));
    if preview["removesEverything"] == true {
        say!("WARNING: this commit removes every object");
    }
    for item in preview["apply"].as_array().into_iter().flatten() {
        let owner = item.get("ownedBy").and_then(Value::as_str);
        if item["action"] == "unchanged" && owner.is_none() {
            continue;
        }
        let mut notes = String::new();
        for (field, note) in [
            ("drift", "changed outside Git"),
            ("restartNeeded", "needs a restart"),
            ("unmanaged", "exists, not yet managed"),
        ] {
            // An owned object is managed, only not by this application.
            if item[field] == true && !(field == "unmanaged" && owner.is_some()) {
                notes.push_str(&format!("  [{note}]"));
            }
        }
        if let Some(owner) = owner {
            notes.push_str(&format!(
                "  [belongs to application {owner}: apply will refuse]"
            ));
        }
        say!(
            "{:<10}{}{notes}",
            text(&item["action"]),
            text(&item["object"])
        );
        for change in item["changes"].as_array().into_iter().flatten() {
            say!(
                "          {} {} {}",
                text(&change["op"]),
                text(&change["path"]),
                change
                    .get("value")
                    .map(Value::to_string)
                    .unwrap_or_default()
            );
        }
    }
    for item in preview["delete"].as_array().into_iter().flatten() {
        say!("delete    {}", text(&item["object"]));
    }
    for object in preview["leftAlone"].as_array().into_iter().flatten() {
        say!(
            "release   {}  (not marked as this application's; it stays)",
            text(object)
        );
    }
    for item in preview["keep"].as_array().into_iter().flatten() {
        say!(
            "keep      {}  ({})",
            text(&item["object"]),
            text(&item["reason"])
        );
    }
    risks(preview);
    say!("{}", preview["summary"]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configuration_turns_auto_sync_on_only_when_it_says_so() {
        let app = serde_json::json!({"app": "shop", "repo": "https://host/repo"});
        assert!(!configured(&app).unwrap().auto_sync);
        for wrong in [serde_json::json!("true"), serde_json::json!(1)] {
            let mut app = app.clone();
            app["autoSync"] = wrong;
            assert!(configured(&app).is_err());
        }
    }

    #[test]
    fn the_sample_of_the_install_manifest_is_a_configuration() {
        let manifest = include_str!("../../docs/controller-install.yaml");
        let start = manifest.find("{\"apps\"").unwrap();
        let end = start + manifest[start..].find("}]}").unwrap() + 3;
        let sample: Value = serde_json::from_str(&manifest[start..end]).unwrap();
        let target = configured(&sample["apps"][0]).unwrap();
        assert!(!target.auto_sync);
    }

    /// The Job must plan what the controller planned, or it refuses.
    #[test]
    fn the_job_is_given_the_options_of_the_configuration() {
        let target = configured(&serde_json::json!({"app": "shop",
            "repo": "https://host/repo", "ref": "prod", "path": "-deploy",
            "namespace": "web", "allowNamespace": ["db"], "allowKind": ["/Secret"],
            "allowClusterKind": ["/Namespace"], "stateNamespace": "state",
            "timeout": 90}))
        .unwrap();
        let mut args = vec!["dhruva".to_string()];
        args.extend(apply_args(&target));
        args.extend(
            ["--commit", "c", "--approve", "d", "--approved-by", "alice"].map(String::from),
        );
        let Command::Apply {
            target: parsed,
            run,
            approved_by,
            ..
        } = Cli::try_parse_from(args).unwrap().command
        else {
            panic!("not an apply");
        };
        assert_eq!(parsed.repo, target.repo);
        assert_eq!(parsed.path, "-deploy");
        assert_eq!(parsed.namespace, "web");
        assert_eq!(parsed.allow_namespace, ["db"]);
        assert_eq!(parsed.allow_kind, ["/Secret"]);
        assert_eq!(parsed.allow_cluster_kind, ["/Namespace"]);
        assert_eq!(parsed.state_namespace, "state");
        assert_eq!(run.timeout, 90);
        assert!(!run.adopt && !run.force_conflicts && !run.resume);
        assert_eq!(approved_by.as_deref(), Some("alice"));
    }
}
