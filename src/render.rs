// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Turns a checkout into the YAML of one set of objects, and decides which
//! objects a repository is allowed to create.
//!
//! Everything in the checkout is hostile. Nothing outside it is ever read, and
//! kustomize never sees the checkout itself: the files a build refers to are
//! validated, then copied into a private directory with no symlinks. Each
//! kustomization is rewritten there from the values that were validated, so
//! kustomize cannot read a kustomization differently from the check.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use serde_norway::Value as Yaml;

const KUSTOMIZATIONS: [&str; 3] = ["kustomization.yaml", "kustomization.yml", "Kustomization"];
const MAX_DEPTH: usize = 32;
/// Small, because YAML aliases let a kustomization grow when it is parsed.
const MAX_KUSTOMIZATION: usize = 64 << 10;
const MAX_STDERR: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    Io(String),
    /// The repository asks for something that is not allowed.
    Refused(String),
    TooLarge(String),
    Timeout,
    /// Kustomize failed. Carries its own message, which may quote file content.
    Kustomize(String),
    /// Nothing to deploy. Reported so that a wrong path cannot prune everything.
    Empty,
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(why) => write!(f, "cannot read: {why}"),
            Self::Refused(why) => write!(f, "refused: {why}"),
            Self::TooLarge(why) => write!(f, "too large: {why}"),
            Self::Timeout => f.write_str("kustomize did not finish in time"),
            Self::Kustomize(why) => write!(f, "kustomize failed: {why}"),
            Self::Empty => f.write_str("no manifests found"),
        }
    }
}

impl std::error::Error for RenderError {}

fn refused<T>(why: impl Into<String>) -> Result<T, RenderError> {
    Err(RenderError::Refused(why.into()))
}

fn io_error(path: &Path, e: io::Error) -> RenderError {
    RenderError::Io(format!("{}: {e}", path.display()))
}

#[derive(Debug, Clone)]
pub struct Limits {
    /// Size of any one file read from the checkout.
    pub max_file: u64,
    /// Size of all files read from the checkout together.
    pub max_input: u64,
    pub max_files: usize,
    /// Size of the rendered text.
    pub max_output: usize,
    /// How long kustomize may run.
    pub timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_file: 1 << 20,
            max_input: 16 << 20,
            max_files: 2000,
            max_output: 8 << 20,
            timeout: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Mode {
    /// Every `*.yaml`, `*.yml` and `*.json` file below the path, sorted by
    /// path. Hidden files and directories are skipped.
    Plain,
    /// `kustomize build`. The binary must be given as an absolute path.
    Kustomize { binary: PathBuf },
}

/// Renders `sub_path` of the checkout. The checkout must not change meanwhile.
/// This blocks, so call it from a blocking thread in async code.
pub fn render(
    checkout: &Path,
    sub_path: &str,
    mode: &Mode,
    limits: &Limits,
) -> Result<String, RenderError> {
    let root = fs::canonicalize(checkout).map_err(|e| io_error(checkout, e))?;
    let start = join(Path::new(""), sub_path)?;
    let mut source = Source {
        root,
        limits,
        files: 0,
        bytes: 0,
    };
    let text = match mode {
        Mode::Plain => source.plain(&start)?,
        Mode::Kustomize { binary } => source.kustomize(&start, binary)?,
    };
    if text.trim().is_empty() {
        return Err(RenderError::Empty);
    }
    Ok(text)
}

/// Joins a path written in the repository onto `base`, both relative to the
/// checkout root. Fails when the result would be outside the root or in `.git`.
fn join(base: &Path, written: &str) -> Result<PathBuf, RenderError> {
    if written.starts_with('/') || written.contains('\0') {
        return refused(format!("{written:?} is not a relative path"));
    }
    let mut out = base.to_path_buf();
    for part in Path::new(written).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return refused(format!("{written:?} leads outside the checkout"));
                }
            }
            Component::Normal(name) if name.eq_ignore_ascii_case(".git") => {
                return refused(format!("{written:?} points into .git"));
            }
            Component::Normal(name) => out.push(name),
            _ => return refused(format!("{written:?} is not a relative path")),
        }
    }
    Ok(out)
}

/// A reference from a kustomization must name a local file in every reading:
/// anything kustomize could take for a URL or a Git repository is refused,
/// even if a local directory happens to have that name.
fn local(written: &str) -> Result<&str, RenderError> {
    let bad = written.is_empty()
        || written.trim() != written
        || written.starts_with(['/', '~', '-'])
        || written.contains([':', '?', '#', '@', '\\'])
        || written.contains("//")
        || written.chars().any(char::is_control);
    let parts: Vec<&str> = written.split('/').collect();
    // `github.com/org/repo`; `./my.dir/base` stays usable.
    let host = parts.len() > 1 && parts[0].contains('.') && !matches!(parts[0], "." | "..");
    let repo = parts.iter().any(|p| {
        let p = p.to_ascii_lowercase();
        p == "_git" || (p.len() > 4 && p.ends_with(".git"))
    });
    if bad || host || repo {
        return refused(format!(
            "{written:?} is not a local path (remote bases are not allowed)"
        ));
    }
    Ok(written)
}

struct Source<'a> {
    root: PathBuf,
    limits: &'a Limits,
    files: usize,
    bytes: u64,
}

impl Source<'_> {
    /// Where `relative` really is, after following symlinks.
    fn real(&self, relative: &Path) -> Result<PathBuf, RenderError> {
        let real = fs::canonicalize(self.root.join(relative)).map_err(|e| io_error(relative, e))?;
        let Ok(inside) = real.strip_prefix(&self.root) else {
            return refused(format!(
                "{} is a link leading outside the checkout",
                relative.display()
            ));
        };
        if inside
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
        {
            return refused(format!("{} leads into .git", relative.display()));
        }
        Ok(real)
    }

    fn read(&mut self, relative: &Path) -> Result<String, RenderError> {
        let real = self.real(relative)?;
        let meta = fs::metadata(&real).map_err(|e| io_error(relative, e))?;
        // A FIFO or device would block or never end.
        if !meta.is_file() {
            return refused(format!("{} is not a regular file", relative.display()));
        }
        let mut data = Vec::new();
        fs::File::open(&real)
            .and_then(|f| {
                f.take(self.limits.max_file.saturating_add(1))
                    .read_to_end(&mut data)
            })
            .map_err(|e| io_error(relative, e))?;
        self.files += 1;
        self.bytes += data.len() as u64;
        if data.len() as u64 > self.limits.max_file {
            return Err(RenderError::TooLarge(relative.display().to_string()));
        }
        if self.files > self.limits.max_files || self.bytes > self.limits.max_input {
            return Err(RenderError::TooLarge("too much input".into()));
        }
        String::from_utf8(data)
            .map_err(|_| RenderError::Refused(format!("{} is not UTF-8", relative.display())))
    }

    fn plain(&mut self, start: &Path) -> Result<String, RenderError> {
        if !self.real(start)?.is_dir() {
            return refused(format!("{} is not a directory", start.display()));
        }
        let mut found = Vec::new();
        self.walk(start, 0, &mut 0, &mut found)?;
        // By path components, so the order does not depend on the file system.
        found.sort();
        let mut out = String::new();
        for path in found {
            let text = self.read(&path)?;
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            if !out.is_empty() {
                out.push_str("---\n");
            }
            out.push_str(text);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            if out.len() > self.limits.max_output {
                return Err(RenderError::TooLarge("rendered output".into()));
            }
        }
        Ok(out)
    }

    fn walk(
        &self,
        dir: &Path,
        depth: usize,
        seen: &mut usize,
        found: &mut Vec<PathBuf>,
    ) -> Result<(), RenderError> {
        if depth > MAX_DEPTH {
            return Err(RenderError::TooLarge("directories nested too deep".into()));
        }
        let entries = fs::read_dir(self.root.join(dir)).map_err(|e| io_error(dir, e))?;
        for entry in entries {
            let entry = entry.map_err(|e| io_error(dir, e))?;
            *seen += 1;
            if *seen > self.limits.max_files.saturating_mul(10) {
                return Err(RenderError::TooLarge("too many directory entries".into()));
            }
            let name = entry.file_name();
            if name.as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let path = dir.join(&name);
            let kind = entry.file_type().map_err(|e| io_error(&path, e))?;
            let manifest = matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("yaml" | "yml" | "json")
            );
            if kind.is_dir() {
                self.walk(&path, depth + 1, seen, found)?;
            } else if kind.is_symlink() {
                // Skipping a link silently would let pruning delete its objects.
                if self.real(&path)?.is_dir() {
                    return refused(format!("{} links to a directory", path.display()));
                }
                if manifest {
                    found.push(path);
                }
            } else if manifest {
                found.push(path);
            }
        }
        Ok(())
    }

    fn kustomize(&mut self, start: &Path, binary: &Path) -> Result<String, RenderError> {
        // A relative name would be looked up next to the repository's files.
        if !binary.is_absolute() {
            return refused("the kustomize path must be absolute");
        }
        let work = tempfile::Builder::new()
            .prefix("gitops-render-")
            .tempdir()
            .map_err(|e| RenderError::Io(e.to_string()))?;
        let work_path = fs::canonicalize(work.path()).map_err(|e| io_error(work.path(), e))?;
        let tree = work_path.join("tree");
        let home = work_path.join("home");
        for dir in [&tree, &home] {
            fs::create_dir(dir).map_err(|e| io_error(dir, e))?;
        }
        let mut staged = HashSet::new();
        self.stage_dir(&tree, start, 0, &mut staged)?;
        run(binary, &tree.join(start), &home, self.limits)
    }

    /// Validates the kustomization in `dir` and copies all it refers to.
    fn stage_dir(
        &mut self,
        tree: &Path,
        dir: &Path,
        depth: usize,
        staged: &mut HashSet<PathBuf>,
    ) -> Result<(), RenderError> {
        if !staged.insert(dir.to_path_buf()) {
            return Ok(());
        }
        if depth > MAX_DEPTH {
            return Err(RenderError::TooLarge("bases nested too deep".into()));
        }
        self.real(dir)?;
        let present: Vec<PathBuf> = KUSTOMIZATIONS
            .iter()
            .map(|n| dir.join(n))
            .filter(|p| self.root.join(p).symlink_metadata().is_ok())
            .collect();
        let [file] = present.as_slice() else {
            return refused(format!(
                "{:?} needs exactly one kustomization file",
                dir.display()
            ));
        };
        let text = self.read(file)?;
        if text.len() > MAX_KUSTOMIZATION {
            return Err(RenderError::TooLarge(file.display().to_string()));
        }
        let yaml: Yaml = serde_norway::from_str(&text)
            .map_err(|e| RenderError::Refused(format!("{}: {e}", file.display())))?;
        let references = inspect(&yaml)?;

        let out = tree.join(dir);
        fs::create_dir_all(&out).map_err(|e| io_error(dir, e))?;
        // JSON is YAML, and has one reading.
        let json = serde_json::to_string(&yaml)
            .map_err(|e| RenderError::Refused(format!("{}: {e}", file.display())))?;
        fs::write(tree.join(file), json).map_err(|e| io_error(file, e))?;

        for reference in references {
            match reference {
                Reference::Resource(written) => {
                    let path = join(dir, local(&written)?)?;
                    if self.real(&path)?.is_dir() {
                        self.stage_dir(tree, &path, depth + 1, staged)?;
                    } else {
                        self.stage_file(tree, &path, staged)?;
                    }
                }
                Reference::File(written) => {
                    let path = join(dir, local(&written)?)?;
                    self.stage_file(tree, &path, staged)?;
                }
            }
        }
        Ok(())
    }

    fn stage_file(
        &mut self,
        tree: &Path,
        path: &Path,
        staged: &mut HashSet<PathBuf>,
    ) -> Result<(), RenderError> {
        // A kustomization here would replace the validated, rewritten one.
        let kustomization = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| KUSTOMIZATIONS.iter().any(|k| k.eq_ignore_ascii_case(n)));
        if kustomization {
            return refused(format!(
                "{} is a kustomization used as a file",
                path.display()
            ));
        }
        if !staged.insert(path.to_path_buf()) {
            return Ok(());
        }
        let text = self.read(path)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(tree.join(parent)).map_err(|e| io_error(path, e))?;
        }
        fs::write(tree.join(path), text).map_err(|e| io_error(path, e))
    }
}

enum Reference {
    /// A file, or a directory with its own kustomization.
    Resource(String),
    File(String),
}

fn mapping<'a>(value: &'a Yaml, what: &str) -> Result<Vec<(&'a str, &'a Yaml)>, RenderError> {
    let Yaml::Mapping(map) = value else {
        return refused(format!("{what} must be a mapping"));
    };
    map.iter()
        .map(|(k, v)| match k.as_str() {
            Some(k) => Ok((k, v)),
            None => refused(format!("{what} has a key that is not text")),
        })
        .collect()
}

/// A mapping with only these keys. Exact case: kustomize ignores case, so a
/// differently spelled key must not slip past.
fn only<'a>(
    value: &'a Yaml,
    what: &str,
    allowed: &[&str],
) -> Result<Vec<(&'a str, &'a Yaml)>, RenderError> {
    let entries = mapping(value, what)?;
    match entries.iter().find(|(k, _)| !allowed.contains(k)) {
        Some((k, _)) => refused(format!("{k:?} is not allowed in {what}")),
        None => Ok(entries),
    }
}

fn list<'a>(value: &'a Yaml, what: &str) -> Result<&'a [Yaml], RenderError> {
    match value {
        Yaml::Sequence(items) => Ok(items),
        Yaml::Null => Ok(&[]),
        _ => refused(format!("{what} must be a list")),
    }
}

fn text<'a>(value: &'a Yaml, what: &str) -> Result<&'a str, RenderError> {
    match value.as_str() {
        Some(s) => Ok(s),
        None => refused(format!("{what} must be text")),
    }
}

/// Checks a kustomization against what is supported and returns what it reads.
/// Anything not listed here is refused, including plugins and Helm.
fn inspect(yaml: &Yaml) -> Result<Vec<Reference>, RenderError> {
    let mut out = Vec::new();
    for (key, value) in mapping(yaml, "a kustomization")? {
        match key {
            "apiVersion" | "kind" | "metadata" | "namespace" | "namePrefix" | "nameSuffix"
            | "commonLabels" | "commonAnnotations" | "labels" | "images" | "replicas" | "vars"
            | "generatorOptions" | "sortOptions" | "buildMetadata" => {}
            "resources" | "bases" | "components" => {
                for item in list(value, key)? {
                    out.push(Reference::Resource(text(item, key)?.to_string()));
                }
            }
            "crds" | "configurations" => {
                for item in list(value, key)? {
                    out.push(Reference::File(text(item, key)?.to_string()));
                }
            }
            "openapi" => {
                for (k, v) in only(value, key, &["path", "version"])? {
                    if k == "path" {
                        out.push(Reference::File(text(v, k)?.to_string()));
                    }
                }
            }
            "patches" | "patchesJson6902" | "replacements" => {
                let allowed: &[&str] = match key {
                    "replacements" => &["path", "source", "targets"],
                    _ => &["path", "patch", "target", "options"],
                };
                for item in list(value, key)? {
                    for (k, v) in only(item, key, allowed)? {
                        if k == "path" {
                            out.push(Reference::File(text(v, k)?.to_string()));
                        }
                    }
                }
            }
            "patchesStrategicMerge" => {
                for item in list(value, key)? {
                    let item = text(item, key)?;
                    // Several lines is a patch written in place, not a name.
                    if !item.contains('\n') {
                        out.push(Reference::File(item.to_string()));
                    }
                }
            }
            "configMapGenerator" | "secretGenerator" => {
                for item in list(value, key)? {
                    generator(item, key, &mut out)?;
                }
            }
            "helmCharts" | "helmGlobals" | "helmChartInflationGenerator" => {
                return refused("Helm charts are not allowed");
            }
            "generators" | "transformers" | "validators" => {
                return refused(format!("{key}: plugins and functions are not allowed"));
            }
            other => return refused(format!("{other:?} is not supported in a kustomization")),
        }
    }
    Ok(out)
}

fn generator(item: &Yaml, what: &str, out: &mut Vec<Reference>) -> Result<(), RenderError> {
    const KEYS: &[&str] = &[
        "name",
        "namespace",
        "behavior",
        "files",
        "literals",
        "envs",
        "env",
        "type",
        "options",
    ];
    for (k, v) in only(item, what, KEYS)? {
        match k {
            "files" => {
                for entry in list(v, k)? {
                    let entry = text(entry, k)?;
                    let path = entry.split_once('=').map_or(entry, |(_, path)| path);
                    if path.contains('=') {
                        return refused(format!("{entry:?} has more than one ="));
                    }
                    out.push(Reference::File(path.to_string()));
                }
            }
            "envs" => {
                for entry in list(v, k)? {
                    out.push(Reference::File(text(entry, k)?.to_string()));
                }
            }
            "env" => out.push(Reference::File(text(v, k)?.to_string())),
            _ => {}
        }
    }
    Ok(())
}

/// Reads at most `cap` bytes, then reports whether there were more.
fn drain(mut pipe: impl Read + Send + 'static, cap: usize) -> mpsc::Receiver<(Vec<u8>, bool)> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut data = Vec::new();
        let _ = (&mut pipe).take(cap as u64 + 1).read_to_end(&mut data);
        let over = data.len() > cap;
        data.truncate(cap);
        if over {
            let _ = send.send((data, true));
            let _ = io::copy(&mut pipe, &mut io::sink());
        } else {
            let _ = send.send((data, false));
        }
    });
    receive
}

/// Kills the child and everything it started.
fn kill(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(group) = i32::try_from(child.id()) {
        // SAFETY: `kill` takes no pointers; the child leads its own group.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn run(binary: &Path, dir: &Path, home: &Path, limits: &Limits) -> Result<String, RenderError> {
    let mut command = Command::new(binary);
    command
        .args(["build", "--load-restrictor", "LoadRestrictionsRootOnly"])
        .arg(dir)
        .current_dir(home)
        .env_clear()
        // No PATH to find git or helm with.
        .env("PATH", "")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(|e| io_error(binary, e))?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        kill(&mut child);
        return Err(RenderError::Io("no pipes".into()));
    };
    let stdout = drain(stdout, limits.max_output);
    let stderr = drain(stderr, MAX_STDERR);

    let deadline = Instant::now() + limits.timeout;
    let mut output = None;
    let status = loop {
        if output.is_none() {
            output = stdout.try_recv().ok();
        }
        if output.as_ref().is_some_and(|(_, over)| *over) {
            kill(&mut child);
            return Err(RenderError::TooLarge("rendered output".into()));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                kill(&mut child);
                return Err(RenderError::Timeout);
            }
            Err(e) => {
                kill(&mut child);
                return Err(io_error(binary, e));
            }
        }
    };
    // Something it started may still hold the pipes open.
    let left = || deadline.saturating_duration_since(Instant::now());
    let output = match output {
        Some(output) => Ok(output),
        None => stdout.recv_timeout(left()),
    };
    let errors = stderr.recv_timeout(left());
    let (Ok((output, over)), Ok((errors, _))) = (output, errors) else {
        kill(&mut child);
        return Err(RenderError::Timeout);
    };
    if over {
        return Err(RenderError::TooLarge("rendered output".into()));
    }
    if !status.success() {
        let why = String::from_utf8_lossy(&errors).trim().to_string();
        return Err(RenderError::Kustomize(format!("{status}: {why}")));
    }
    String::from_utf8(output).map_err(|_| RenderError::Kustomize("output is not UTF-8".into()))
}

/// Kinds allowed in a namespace without being asked for, as `(group, kind)`.
const DEFAULT_KINDS: &[(&str, &str)] = &[
    ("", "ConfigMap"),
    ("", "PersistentVolumeClaim"),
    ("", "Secret"),
    ("", "Service"),
    ("apps", "DaemonSet"),
    ("apps", "Deployment"),
    ("apps", "StatefulSet"),
    ("autoscaling", "HorizontalPodAutoscaler"),
    ("batch", "CronJob"),
    ("batch", "Job"),
    ("cdi.kubevirt.io", "DataVolume"),
    ("kubevirt.io", "VirtualMachine"),
    ("networking.k8s.io", "Ingress"),
    ("networking.k8s.io", "NetworkPolicy"),
    ("policy", "PodDisruptionBudget"),
];

/// The API server ignores the namespace of these, so a namespace limit cannot
/// contain them: they need [`Policy::allow_cluster_kind`].
const CLUSTER_SCOPED: &[(&str, &str)] = &[
    ("", "Namespace"),
    ("", "Node"),
    ("", "PersistentVolume"),
    ("admissionregistration.k8s.io", "MutatingAdmissionPolicy"),
    (
        "admissionregistration.k8s.io",
        "MutatingAdmissionPolicyBinding",
    ),
    (
        "admissionregistration.k8s.io",
        "MutatingWebhookConfiguration",
    ),
    ("admissionregistration.k8s.io", "ValidatingAdmissionPolicy"),
    (
        "admissionregistration.k8s.io",
        "ValidatingAdmissionPolicyBinding",
    ),
    (
        "admissionregistration.k8s.io",
        "ValidatingWebhookConfiguration",
    ),
    ("apiextensions.k8s.io", "CustomResourceDefinition"),
    ("apiregistration.k8s.io", "APIService"),
    ("cert-manager.io", "ClusterIssuer"),
    ("networking.k8s.io", "IngressClass"),
    ("node.k8s.io", "RuntimeClass"),
    ("rbac.authorization.k8s.io", "ClusterRole"),
    ("rbac.authorization.k8s.io", "ClusterRoleBinding"),
    ("scheduling.k8s.io", "PriorityClass"),
    ("storage.k8s.io", "CSIDriver"),
    ("storage.k8s.io", "StorageClass"),
];

/// Which rendered objects a repository may create. Everything not allowed is
/// denied, which covers cluster-scoped and RBAC kinds by default.
///
/// This limits kinds and namespaces only. It does not look inside a pod spec:
/// use Pod Security admission against privileged workloads.
#[derive(Debug, Clone)]
pub struct Policy {
    namespaces: BTreeSet<String>,
    kinds: BTreeSet<(String, String)>,
    cluster_kinds: BTreeSet<(String, String)>,
}

impl Policy {
    /// Common workload kinds, in these namespaces only.
    pub fn new<I: IntoIterator<Item = S>, S: Into<String>>(namespaces: I) -> Self {
        Self {
            namespaces: namespaces.into_iter().map(Into::into).collect(),
            kinds: DEFAULT_KINDS
                .iter()
                .map(|(g, k)| (g.to_string(), k.to_string()))
                .collect(),
            cluster_kinds: BTreeSet::new(),
        }
    }

    /// Allows a namespaced kind. The core group is `""`.
    pub fn allow_kind(mut self, group: &str, kind: &str) -> Self {
        self.kinds.insert((group.into(), kind.into()));
        self
    }

    pub fn deny_kind(mut self, group: &str, kind: &str) -> Self {
        let key = (group.to_string(), kind.to_string());
        self.kinds.remove(&key);
        self.cluster_kinds.remove(&key);
        self
    }

    /// Allows a cluster-scoped kind, whatever the namespace limit says. A
    /// custom resource that is cluster-scoped must be allowed this way.
    pub fn allow_cluster_kind(mut self, group: &str, kind: &str) -> Self {
        self.cluster_kinds.insert((group.into(), kind.into()));
        self
    }

    /// Sets `namespace` on a namespaced object that names none, then checks it.
    pub fn admit(&self, object: &mut Value, namespace: &str) -> Result<(), RenderError> {
        let key = group_kind(object)?;
        if !self.is_cluster(&key) {
            if let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) {
                let current = metadata.get("namespace");
                if current.is_none_or(|n| n.is_null() || n.as_str() == Some("")) {
                    metadata.insert("namespace".into(), namespace.into());
                }
            }
        }
        self.check(object)
    }

    /// A namespaced object must state an allowed namespace.
    pub fn check(&self, object: &Value) -> Result<(), RenderError> {
        let key = group_kind(object)?;
        let (group, kind) = (&key.0, &key.1);
        let text = |p: &str| object.pointer(p).and_then(Value::as_str);
        let Some(name) = text("/metadata/name").filter(|n| !n.is_empty()) else {
            return refused(format!("a {kind} has no metadata.name"));
        };
        let what = format!("{kind} {name:?} (group {group:?})");
        let namespace = match object.pointer("/metadata/namespace") {
            None | Some(Value::Null) => "",
            Some(Value::String(n)) => n,
            Some(_) => return refused(format!("{what}: the namespace is not text")),
        };
        // It would mint a lasting token for any service account named.
        if key.0.is_empty()
            && key.1 == "Secret"
            && text("/type") == Some("kubernetes.io/service-account-token")
        {
            return refused(format!("{what}: service account tokens are not allowed"));
        }
        if self.is_cluster(&key) {
            if !self.cluster_kinds.contains(&key) {
                return refused(format!("{what}: cluster-scoped kind is not allowed"));
            }
            if !namespace.is_empty() {
                return refused(format!("{what}: is cluster-scoped but names a namespace"));
            }
        } else if !self.kinds.contains(&key) {
            return refused(format!("{what}: kind is not allowed"));
        } else if !self.namespaces.contains(namespace) {
            return refused(format!("{what}: namespace {namespace:?} is not allowed"));
        }
        Ok(())
    }

    fn is_cluster(&self, key: &(String, String)) -> bool {
        CLUSTER_SCOPED.contains(&(key.0.as_str(), key.1.as_str()))
            || self.cluster_kinds.contains(key)
    }
}

fn group_kind(object: &Value) -> Result<(String, String), RenderError> {
    let field = |f: &str| object.get(f).and_then(Value::as_str);
    let (Some(api_version), Some(kind)) = (field("apiVersion"), field("kind")) else {
        return refused("an object has no apiVersion or kind");
    };
    let group = match api_version.split('/').collect::<Vec<_>>().as_slice() {
        [version] if !version.is_empty() => "",
        [group, version] if !group.is_empty() && !version.is_empty() => group,
        _ => return refused(format!("bad apiVersion {api_version:?}")),
    };
    Ok((group.to_string(), kind.to_string()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use tempfile::TempDir;

    fn repo(files: &[(&str, &str)]) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        dir
    }

    fn script(body: &str) -> (TempDir, Mode) {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("kustomize");
        fs::write(&binary, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        (dir, Mode::Kustomize { binary })
    }

    /// Prints what kustomize would be given. `$4` is the directory.
    const SHOW: &str = r#"cd "$4" && /usr/bin/find .. -type f -o -type l | /usr/bin/sort; /bin/cat kustomization.y*ml; echo; /usr/bin/env"#;

    fn plain(dir: &TempDir, sub: &str) -> Result<String, RenderError> {
        render(dir.path(), sub, &Mode::Plain, &Limits::default())
    }

    fn build(dir: &TempDir, sub: &str) -> Result<String, RenderError> {
        let (_keep, mode) = script(SHOW);
        run_retrying(dir, sub, &mode, &Limits::default())
    }

    /// Another test's fork can briefly hold a new script open for writing.
    fn run_retrying(
        dir: &TempDir,
        sub: &str,
        mode: &Mode,
        limits: &Limits,
    ) -> Result<String, RenderError> {
        loop {
            match render(dir.path(), sub, mode, limits) {
                Err(RenderError::Io(why)) if why.contains("Text file busy") => {
                    thread::sleep(Duration::from_millis(10));
                }
                other => return other,
            }
        }
    }

    fn is_refused(result: Result<String, RenderError>) -> bool {
        matches!(result, Err(RenderError::Refused(_)))
    }

    #[test]
    fn plain_mode_is_ordered_and_skips_other_files() {
        let dir = repo(&[
            ("app/b.yml", "b: 1"),
            ("app/a/z.json", "{\"z\": 1}\n"),
            ("app/a.yaml", "\u{feff}a: 1\n"),
            ("app/README.md", "no"),
            ("app/.hidden.yaml", "no"),
        ]);
        assert_eq!(
            plain(&dir, "app").unwrap(),
            "{\"z\": 1}\n---\na: 1\n---\nb: 1\n"
        );
        assert_eq!(plain(&dir, "./app/"), plain(&dir, "app"));
    }

    #[test]
    fn nothing_outside_the_checkout_is_read() {
        let outside = repo(&[("secret.yaml", "password: 1")]);
        let secret = outside.path().join("secret.yaml");
        let dir = repo(&[("app/a.yaml", "a: 1"), (".git/config", "token")]);
        for sub in ["..", "../x", "/etc", "app/../..", ".git"] {
            assert!(is_refused(plain(&dir, sub)), "{sub}");
        }
        for target in [
            secret.as_path(),
            outside.path(),
            Path::new("../.git/config"),
        ] {
            let link = dir.path().join("app/link.yaml");
            symlink(target, &link).unwrap();
            assert!(is_refused(plain(&dir, "app")), "{target:?}");
            fs::remove_file(link).unwrap();
        }
        symlink(outside.path(), dir.path().join("out")).unwrap();
        assert!(is_refused(plain(&dir, "out")));
        symlink("a.yaml", dir.path().join("app/copy.yaml")).unwrap();
        assert_eq!(plain(&dir, "app").unwrap(), "a: 1\n---\na: 1\n");
    }

    #[test]
    fn plain_mode_has_limits_and_is_never_silently_empty() {
        let dir = repo(&[("app/a.yaml", "a: 123456789"), ("none/README.md", "x")]);
        assert_eq!(plain(&dir, "none"), Err(RenderError::Empty));
        for limits in [
            Limits {
                max_file: 5,
                ..Limits::default()
            },
            Limits {
                max_output: 5,
                ..Limits::default()
            },
            Limits {
                max_files: 0,
                ..Limits::default()
            },
        ] {
            let result = render(dir.path(), "app", &Mode::Plain, &limits);
            assert!(
                matches!(result, Err(RenderError::TooLarge(_))),
                "{result:?}"
            );
        }
    }

    #[test]
    fn only_validated_files_reach_kustomize_with_a_clean_environment() {
        let dir = repo(&[
            (
                "overlay/kustomization.yaml",
                "# comment\nresources: [../base, svc.yaml]\n\
                 configMapGenerator: [{name: c, files: [k=data.txt], envs: [e.env]}]\n",
            ),
            ("overlay/svc.yaml", "x: 1"),
            ("overlay/data.txt", "d"),
            ("overlay/real.env", "A=1"),
            ("overlay/unused.yaml", "x: 1"),
            ("base/kustomization.yml", "resources: [cm.yaml]"),
            ("base/cm.yaml", "x: 1"),
        ]);
        symlink("real.env", dir.path().join("overlay/e.env")).unwrap();
        let out = build(&dir, "overlay").unwrap();
        for file in [
            "../base/cm.yaml",
            "../overlay/data.txt",
            "../overlay/e.env",
            "../overlay/svc.yaml",
        ] {
            assert!(out.contains(file), "{file}: {out}");
        }
        assert!(
            !out.contains("unused") && !out.contains("real.env"),
            "{out}"
        );
        assert!(!out.contains("# comment"), "{out}");
        assert!(
            out.contains(r#""resources":["../base","svc.yaml"]"#),
            "{out}"
        );
        assert!(out.contains("\nPATH=\n") && !out.contains("CARGO"), "{out}");
    }

    /// `KUSTOMIZE=/path/to/kustomize cargo test -- --ignored`
    #[test]
    #[ignore = "needs a real kustomize"]
    fn a_real_kustomize_builds_the_rewritten_files() {
        let binary = std::env::var_os("KUSTOMIZE").expect("set KUSTOMIZE").into();
        let dir = repo(&[
            (
                "overlay/kustomization.yaml",
                r#"
namespace: app
resources: [../base]
components: [../extra]
images: [{name: nginx, newTag: "1.27"}]
replicas: [{name: web, count: 3}]
configMapGenerator: [{name: settings, files: [key=data.txt], envs: [e.env]}]
patches:
  - path: patch.yaml
  - target: {kind: Deployment}
    patch: |-
      - {op: add, path: /metadata/annotations, value: {inline: "yes"}}
"#,
            ),
            ("overlay/data.txt", "from-file"),
            ("overlay/e.env", "FROM=env"),
            (
                "overlay/patch.yaml",
                "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: web, labels: {patched: \"y\"}}\n",
            ),
            ("base/kustomization.yaml", "resources: [web.yaml]"),
            (
                "base/web.yaml",
                "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: web}\n\
                 spec:\n  selector: {matchLabels: {a: b}}\n  template:\n    \
                 metadata: {labels: {a: b}}\n    spec: {containers: [{name: web, image: nginx}]}\n",
            ),
            (
                "extra/kustomization.yaml",
                "apiVersion: kustomize.config.k8s.io/v1alpha1\nkind: Component\n\
                 commonAnnotations: {component: included}\n",
            ),
        ]);
        let mode = Mode::Kustomize { binary };
        let out = render(dir.path(), "overlay", &mode, &Limits::default()).unwrap();
        for want in [
            "nginx:1.27",
            "replicas: 3",
            "from-file",
            "FROM: env",
            "patched:",
            "inline:",
            "component: included",
            "namespace: app",
        ] {
            assert!(out.contains(want), "{want}: {out}");
        }
    }

    #[test]
    fn hostile_kustomizations_are_refused() {
        let remote = [
            "https://example.com/x",
            "http://example.com/x.yaml",
            "git@github.com:org/repo",
            "github.com/org/repo",
            "GitHub.com/org/repo//base?ref=main",
            "gh:org/repo",
            "git::https://example.com/x",
            "ssh://git@example.com/x",
            "file:///etc",
            "example.com/org/repo",
            "x/y.git",
            "x/_git/y",
            "/etc/passwd",
            "../../x",
            "~/x",
        ];
        let mut bad: Vec<String> = remote
            .iter()
            .flat_map(|r| {
                [
                    format!("resources: ['{r}']"),
                    format!("bases: ['{r}']"),
                    format!("components: ['{r}']"),
                    format!("patches: [{{path: '{r}'}}]"),
                    format!("patchesStrategicMerge: ['{r}']"),
                    format!("patchesJson6902: [{{path: '{r}'}}]"),
                    format!("replacements: [{{path: '{r}'}}]"),
                    format!("crds: ['{r}']"),
                    format!("configurations: ['{r}']"),
                    format!("openapi: {{path: '{r}'}}"),
                    format!("configMapGenerator: [{{name: c, files: ['k={r}']}}]"),
                    format!("secretGenerator: [{{name: c, envs: ['{r}']}}]"),
                    format!("secretGenerator: [{{name: c, env: '{r}'}}]"),
                ]
            })
            .collect();
        bad.extend(
            [
                "helmCharts: [{name: x}]",
                "helmGlobals: {chartHome: /}",
                "generators: [g.yaml]",
                "transformers: [t.yaml]",
                "validators: [v.yaml]",
                "Resources: ['https://example.com/x']",
                "patches: [{Path: ../../x}]",
                "<<: {resources: [x]}",
                "resources: [a.yaml]\nresources: [b.yaml]",
                "resources: [a.yaml]\n---\nresources: [b.yaml]",
                "resources: [kustomization.yaml]",
            ]
            .map(String::from),
        );
        for kustomization in bad {
            // The local directory must not make a remote spelling acceptable.
            let dir = repo(&[
                ("app/kustomization.yaml", kustomization.as_str()),
                ("app/github.com/org/repo/kustomization.yaml", "{}"),
            ]);
            assert!(is_refused(build(&dir, "app")), "{kustomization}");
        }
    }

    #[test]
    fn links_in_a_build_cannot_lead_outside() {
        let outside = repo(&[("kustomization.yaml", "{}"), ("s", "secret")]);
        for (link, target, kustomization) in [
            ("app/f", outside.path().join("s"), "resources: [f]"),
            ("app/d", outside.path().to_path_buf(), "resources: [d]"),
            ("app/d", outside.path().to_path_buf(), "crds: [d/s]"),
            (
                "app/kustomization.yaml",
                outside.path().join("kustomization.yaml"),
                "",
            ),
        ] {
            let dir = repo(&[("app/keep", "")]);
            if !kustomization.is_empty() {
                fs::write(dir.path().join("app/kustomization.yaml"), kustomization).unwrap();
            }
            symlink(target, dir.path().join(link)).unwrap();
            assert!(is_refused(build(&dir, "app")), "{link} {kustomization}");
        }
    }

    #[test]
    fn kustomize_is_bounded() {
        let dir = repo(&[("app/kustomization.yaml", "{}")]);
        let limits = Limits {
            max_output: 1000,
            timeout: Duration::from_millis(500),
            ..Limits::default()
        };
        let go = |body: &str| {
            let (_keep, mode) = script(body);
            let started = Instant::now();
            let result = run_retrying(&dir, "app", &mode, &limits);
            assert!(started.elapsed() < Duration::from_secs(10), "{body}");
            result
        };
        assert_eq!(go("/bin/sleep 30"), Err(RenderError::Timeout));
        // A child that outlives the script must not keep the build waiting.
        assert_eq!(go("/bin/sleep 30 & echo a"), Err(RenderError::Timeout));
        assert!(matches!(
            go("while :; do echo aaaaaaaaaaaaaaaa; done"),
            Err(RenderError::TooLarge(_))
        ));
        assert!(matches!(
            go("echo boom >&2; exit 1"),
            Err(RenderError::Kustomize(why)) if why.contains("boom")
        ));
        let big = format!("namePrefix: {}", "a".repeat(MAX_KUSTOMIZATION));
        fs::write(dir.path().join("app/kustomization.yaml"), big).unwrap();
        assert!(matches!(go("echo a"), Err(RenderError::TooLarge(_))));
        let relative = Mode::Kustomize {
            binary: "kustomize".into(),
        };
        assert!(is_refused(render(dir.path(), "app", &relative, &limits)));
    }

    #[test]
    fn policy_denies_what_it_was_not_given() {
        let policy = Policy::new(["app"]);
        let object = |api: &str, kind: &str, ns: &str| {
            json!({"apiVersion": api, "kind": kind,
                "metadata": {"name": "x", "namespace": ns}})
        };
        assert!(policy
            .check(&object("apps/v1", "Deployment", "app"))
            .is_ok());
        for denied in [
            object("apps/v1", "Deployment", "kube-system"),
            object("apps/v1", "Deployment", ""),
            object("evil.io/v1", "Deployment", "app"),
            object("rbac.authorization.k8s.io/v1", "Role", "app"),
            object("rbac.authorization.k8s.io/v1", "RoleBinding", "app"),
            object("rbac.authorization.k8s.io/v1", "ClusterRoleBinding", ""),
            object("v1", "Namespace", ""),
            object("v1", "List", "app"),
            object("a/b/c", "ConfigMap", "app"),
            json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"generateName": "x"}}),
            json!({"apiVersion": "v1", "kind": "Secret",
                "type": "kubernetes.io/service-account-token",
                "metadata": {"name": "x", "namespace": "app"}}),
        ] {
            assert!(policy.check(&denied).is_err(), "{denied}");
        }
        // Allowing it as namespaced must not open the whole cluster.
        let wrong = policy
            .clone()
            .allow_kind("rbac.authorization.k8s.io", "ClusterRole");
        let role = object("rbac.authorization.k8s.io/v1", "ClusterRole", "app");
        assert!(wrong.check(&role).is_err());
        let right = policy.allow_cluster_kind("rbac.authorization.k8s.io", "ClusterRole");
        assert!(right
            .check(&object("rbac.authorization.k8s.io/v1", "ClusterRole", ""))
            .is_ok());
    }

    #[test]
    fn admit_fills_in_the_namespace() {
        let policy = Policy::new(["app"]);
        let mut object =
            json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "x"}});
        policy.admit(&mut object, "app").unwrap();
        assert_eq!(object["metadata"]["namespace"], "app");
        object["metadata"]["namespace"] = json!(5);
        assert!(policy.admit(&mut object, "app").is_err());
    }
}
