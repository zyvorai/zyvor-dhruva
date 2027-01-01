// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Gets one commit from a Git repository into a fresh directory.
//!
//! The URL, the ref, the path and everything in the repository are treated as
//! hostile. `git` is run directly, with a cleared environment and no system or
//! user configuration. These calls block; async callers must run them on a
//! blocking thread.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, DirBuilder};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::revision::Revision;

/// How to reach a repository and how much it may cost.
#[derive(Debug, Clone)]
pub struct Options {
    /// The git program. Version 2.31 or newer is needed.
    pub git: PathBuf,
    /// Allows `file://`, which reads this machine's disk. Meant for tests.
    pub allow_file: bool,
    /// For one whole `resolve` or `fetch`. Git is killed when it passes.
    pub timeout: Duration,
    /// Limit on the download on disk, and on the total size of the files.
    pub max_bytes: u64,
    /// Limit on the files, links and directories in the commit.
    pub max_files: usize,
    pub credentials: Option<Credentials>,
    /// Lets tests put a script between `git` and its arguments.
    #[cfg(test)]
    pre_args: Vec<OsString>,
}

/// Names the private key file for `ssh://` URLs. See [`Options::ssh_from_env`].
pub const SSH_KEY_VAR: &str = "ZYVOR_DHRUVA_SSH_KEY";
/// Names the known hosts file for `ssh://` URLs.
pub const SSH_KNOWN_HOSTS_VAR: &str = "ZYVOR_DHRUVA_SSH_KNOWN_HOSTS";
/// The user name for `https://` URLs. See [`Options::https_from_env`].
pub const GIT_USERNAME_VAR: &str = "ZYVOR_DHRUVA_GIT_USERNAME";
/// The token or password for `https://` URLs.
pub const GIT_TOKEN_VAR: &str = "ZYVOR_DHRUVA_GIT_TOKEN";
/// The one host, as `host` or `host:port`, that the token may be sent to.
pub const GIT_HOST_VAR: &str = "ZYVOR_DHRUVA_GIT_HOST";

impl Options {
    /// For an `ssh://` URL, takes the key and known hosts files from
    /// [`SSH_KEY_VAR`] and [`SSH_KNOWN_HOSTS_VAR`]. Both are needed.
    pub fn ssh_from_env(self, url: &str) -> Self {
        self.ssh_from(url, |name| std::env::var_os(name))
    }

    fn ssh_from(mut self, url: &str, var: impl Fn(&str) -> Option<OsString>) -> Self {
        if url.starts_with("ssh://") {
            if let (Some(key), Some(hosts)) = (var(SSH_KEY_VAR), var(SSH_KNOWN_HOSTS_VAR)) {
                self.credentials = Some(Credentials::Ssh {
                    key: key.into(),
                    known_hosts: hosts.into(),
                });
            }
        }
        self
    }

    /// For an `https://` URL on the host named by [`GIT_HOST_VAR`], takes the
    /// credentials from [`GIT_USERNAME_VAR`] and [`GIT_TOKEN_VAR`]. A URL on
    /// any other host gets none: the variables are for a whole process, which
    /// may read several repositories. An empty variable counts as unset. A
    /// token without the other two variables is an error.
    pub fn https_from_env(self, url: &str) -> Result<Self, SourceError> {
        self.https_from(url, |name| std::env::var_os(name))
    }

    fn https_from(
        mut self,
        url: &str,
        var: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, SourceError> {
        let Some(rest) = url.strip_prefix("https://") else {
            return Ok(self);
        };
        let var = |name| var(name).filter(|value| !value.is_empty());
        let Some(token) = var(GIT_TOKEN_VAR) else {
            return Ok(self);
        };
        let refuse = |why| SourceError::Credentials(why);
        let host = var(GIT_HOST_VAR).ok_or(refuse(
            "ZYVOR_DHRUVA_GIT_TOKEN needs ZYVOR_DHRUVA_GIT_HOST, the only host it is sent to, such as github.com",
        ))?;
        let host = host
            .to_str()
            .filter(|h| !h.contains(['/', '@', ' ']))
            .ok_or(refuse(
                "ZYVOR_DHRUVA_GIT_HOST is a host or host:port, without https://",
            ))?;
        // The same split as `check_url`, which refuses a user name in the URL.
        let authority = rest.split('/').next().unwrap_or(rest);
        // The whole authority, never a suffix: `github.com.example` and
        // `api.github.com` are other hosts.
        let plain = |a: &str| {
            let a = a.to_ascii_lowercase();
            a.strip_suffix(":443").map(str::to_owned).unwrap_or(a)
        };
        if plain(authority) != plain(host) {
            return Ok(self);
        }
        let username = var(GIT_USERNAME_VAR).ok_or(refuse(
            "ZYVOR_DHRUVA_GIT_TOKEN needs ZYVOR_DHRUVA_GIT_USERNAME",
        ))?;
        let text = |value: OsString| value.into_string().map_err(|_| refuse("not UTF-8"));
        self.credentials = Some(Credentials::Https {
            username: text(username)?,
            token: text(token)?,
        });
        Ok(self)
    }
}

impl Default for Options {
    fn default() -> Self {
        Self {
            git: PathBuf::from("git"),
            allow_file: false,
            timeout: Duration::from_secs(120),
            max_bytes: 256 * 1024 * 1024,
            max_files: 20_000,
            credentials: None,
            #[cfg(test)]
            pre_args: Vec::new(),
        }
    }
}

/// What signs in to the repository. `Debug` does not show secrets.
#[derive(Clone)]
pub enum Credentials {
    /// Sent as a Basic authorization header to the repository's URL. Redirects
    /// are not followed, so no other server receives it.
    Https { username: String, token: String },
    /// Both paths must be absolute and use only letters, digits and `/._-`.
    Ssh { key: PathBuf, known_hosts: PathBuf },
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Https { .. } => "Credentials::Https(..)",
            Self::Ssh { .. } => "Credentials::Ssh(..)",
        })
    }
}

/// Why a source could not be used. No variant carries the URL or a secret.
#[derive(Debug)]
pub enum SourceError {
    /// The URL was refused.
    Url(&'static str),
    /// The branch or tag name was refused.
    Ref(&'static str),
    Credentials(&'static str),
    /// Neither a branch nor a tag has this name.
    NotFound,
    /// A branch and a tag have this name and point to different commits.
    Ambiguous,
    /// The object asked for is not a commit.
    NotACommit,
    /// The commit holds something that is not safe or possible to check out.
    Unsafe(&'static str),
    /// The path was refused.
    Path(&'static str),
    Timeout,
    TooLarge(&'static str),
    /// Git failed. The text has secrets removed; the server wrote part of it.
    Git(String),
    Io(io::Error),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(why) => write!(f, "repository URL refused: {why}"),
            Self::Ref(why) => write!(f, "branch or tag name refused: {why}"),
            Self::Credentials(why) => write!(f, "credentials refused: {why}"),
            Self::NotFound => f.write_str("no branch or tag has this name"),
            Self::Ambiguous => {
                f.write_str("a branch and a tag have this name; use refs/heads/ or refs/tags/")
            }
            Self::NotACommit => f.write_str("the object is not a commit"),
            Self::Unsafe(why) => write!(f, "commit refused: {why}"),
            Self::Path(why) => write!(f, "path refused: {why}"),
            Self::Timeout => f.write_str("git took too long and was stopped"),
            Self::TooLarge(what) => write!(f, "over the size limit: {what}"),
            Self::Git(message) => write!(f, "git failed: {message}"),
            Self::Io(e) => write!(f, "source: {e}"),
        }
    }
}

impl std::error::Error for SourceError {}

impl From<io::Error> for SourceError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// The files of one commit, without a `.git` directory. The caller removes the
/// directory when done.
#[derive(Debug)]
pub struct Checkout {
    root: PathBuf,
    revision: Revision,
}

impl Checkout {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn revision(&self) -> &Revision {
        &self.revision
    }

    /// The real path of an existing file or directory in the checkout.
    /// `.` is the checkout itself.
    pub fn path(&self, relative: &str) -> Result<PathBuf, SourceError> {
        if relative.is_empty() || relative.contains('\0') {
            return Err(SourceError::Path("empty or has a NUL byte"));
        }
        let relative = Path::new(relative);
        let plain = relative
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        if !plain {
            return Err(SourceError::Path("must be relative, without '..'"));
        }
        let real = fs::canonicalize(self.root.join(relative))?;
        if !real.starts_with(&self.root) {
            return Err(SourceError::Path("leads outside the checkout"));
        }
        Ok(real)
    }
}

/// Turns a branch, a tag or a full commit ID into a commit ID. A commit ID is
/// returned as it is, without contacting the repository.
pub fn resolve(url: &str, name: &str, options: &Options) -> Result<Revision, SourceError> {
    let remote = Remote::new(url, options)?;
    if let Some(revision) = Revision::parse(name) {
        return Ok(revision);
    }
    check_ref(name)?;
    let (branch, tag) = if name.starts_with("refs/heads/") {
        (Some(name.to_owned()), None)
    } else if name.starts_with("refs/tags/") {
        (None, Some(name.to_owned()))
    } else if name.starts_with("refs/") {
        return Err(SourceError::Ref("only branches and tags"));
    } else {
        (
            Some(format!("refs/heads/{name}")),
            Some(format!("refs/tags/{name}")),
        )
    };
    let peeled = tag.as_ref().map(|t| format!("{t}^{{}}"));

    let work = TempDir::new()?;
    let git = Git::new(&remote, options, &work.0)?;
    let mut args: Vec<&OsStr> = vec!["ls-remote".as_ref(), "--".as_ref(), url.as_ref()];
    args.extend(
        [&branch, &tag, &peeled]
            .into_iter()
            .flatten()
            .map(OsStr::new),
    );
    let out = git.run(&args, 1024 * 1024, None)?;

    let (mut head, mut tagged, mut commit) = (None, None, None);
    for line in String::from_utf8_lossy(&out).lines() {
        let Some((id, found)) = line.split_once('\t') else {
            continue;
        };
        let found = Some(found);
        let slot = if found == branch.as_deref() {
            &mut head
        } else if found == tag.as_deref() {
            &mut tagged
        } else if found == peeled.as_deref() {
            &mut commit
        } else {
            continue;
        };
        *slot = Some(Revision::parse(id).ok_or(SourceError::Unsafe("bad commit ID"))?);
    }
    // An annotated tag is its own object; the peeled line names its commit.
    match (head, commit.or(tagged)) {
        (Some(a), Some(b)) if a != b => Err(SourceError::Ambiguous),
        (Some(a), _) => Ok(a),
        (None, Some(b)) => Ok(b),
        (None, None) => Err(SourceError::NotFound),
    }
}

/// Fetches exactly `revision` into `destination`, which must not exist yet and
/// whose parent must. The directory is removed again if anything fails.
pub fn fetch(
    url: &str,
    revision: &Revision,
    destination: &Path,
    options: &Options,
) -> Result<Checkout, SourceError> {
    let remote = Remote::new(url, options)?;
    DirBuilder::new().mode(0o700).create(destination)?;
    let result = fill(&remote, revision, destination, options);
    if result.is_err() {
        // The first error matters more than a failed cleanup.
        let _ = fs::remove_dir_all(destination);
    }
    result
}

fn fill(
    remote: &Remote<'_>,
    revision: &Revision,
    destination: &Path,
    options: &Options,
) -> Result<Checkout, SourceError> {
    let root = fs::canonicalize(destination)?;
    let git = Git::new(remote, options, &root)?;
    let id = revision.as_str();
    let format = if id.len() == 64 { "sha256" } else { "sha1" };
    let format = format!("--object-format={format}");
    git.run(
        &[
            "init".as_ref(),
            "--quiet".as_ref(),
            "--template=".as_ref(),
            format.as_ref(),
        ],
        4096,
        None,
    )?;
    // Beats any .gitattributes in the repository: files stay byte for byte.
    fs::create_dir_all(root.join(".git/info"))?;
    fs::write(
        root.join(".git/info/attributes"),
        "* -text -filter -ident -working-tree-encoding\n",
    )?;

    git.run(
        &[
            "fetch".as_ref(),
            "--quiet".as_ref(),
            "--depth=1".as_ref(),
            "--no-tags".as_ref(),
            "--no-recurse-submodules".as_ref(),
            "--".as_ref(),
            remote.url.as_ref(),
            id.as_ref(),
        ],
        4096,
        Some(&root),
    )?;
    let kind = git.run(
        &["cat-file".as_ref(), "-t".as_ref(), id.as_ref()],
        4096,
        None,
    )?;
    if kind.trim_ascii() != b"commit" {
        return Err(SourceError::NotACommit);
    }

    // Count what a checkout would write before writing any of it. A commit can
    // be tiny to download and huge on disk.
    let limit = options.max_files.saturating_mul(256).max(64 * 1024);
    let tree = git.run(
        &[
            "ls-tree".as_ref(),
            "-r".as_ref(),
            "-t".as_ref(),
            "-l".as_ref(),
            "-z".as_ref(),
            id.as_ref(),
        ],
        limit,
        None,
    )?;
    let files = measure(&tree, options)?;

    git.run(
        &[
            "checkout".as_ref(),
            "--quiet".as_ref(),
            "--detach".as_ref(),
            id.as_ref(),
            "--".as_ref(),
        ],
        4096,
        None,
    )?;
    fs::remove_dir_all(root.join(".git"))?;
    // Two names that this filesystem treats as one would leave a file missing.
    if check_tree(&root, &root)? != files {
        return Err(SourceError::Unsafe("file names collide on this filesystem"));
    }
    Ok(Checkout {
        root,
        revision: revision.clone(),
    })
}

/// Checks the limits and returns how many files and links the commit has.
fn measure(tree: &[u8], options: &Options) -> Result<usize, SourceError> {
    let (mut entries, mut files, mut bytes) = (0usize, 0usize, 0u64);
    let mut seen = HashSet::new();
    for record in tree.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let bad = || SourceError::Unsafe("unreadable tree");
        let tab = record.iter().position(|b| *b == b'\t').ok_or_else(bad)?;
        let head = std::str::from_utf8(&record[..tab]).map_err(|_| bad())?;
        let mut fields = head.split_ascii_whitespace();
        let kind = fields.nth(1).ok_or_else(bad)?;
        let size = fields.nth(1).ok_or_else(bad)?;
        if !seen.insert(&record[tab + 1..]) {
            return Err(SourceError::Unsafe("the same name twice"));
        }
        entries += 1;
        // Submodules (`commit`) become empty directories and are not fetched.
        if kind == "blob" {
            files += 1;
            bytes = bytes.saturating_add(size.parse().map_err(|_| bad())?);
        }
    }
    if entries > options.max_files {
        return Err(SourceError::TooLarge("number of files"));
    }
    if bytes > options.max_bytes {
        return Err(SourceError::TooLarge("total file size"));
    }
    Ok(files)
}

/// Refuses every link that does not end inside the checkout, so that tools
/// which follow links, such as a renderer, cannot be led out of it. Returns
/// how many files and links there are.
fn check_tree(root: &Path, directory: &Path) -> Result<usize, SourceError> {
    let mut count = 0;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            count += check_tree(root, &entry.path())?;
            continue;
        }
        if kind.is_symlink() {
            // Dangling links and loops fail here and are refused too.
            let inside = fs::canonicalize(entry.path()).is_ok_and(|t| t.starts_with(root));
            if !inside {
                return Err(SourceError::Unsafe(
                    "a symbolic link leads outside the checkout or nowhere",
                ));
            }
        }
        count += 1;
    }
    Ok(count)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scheme {
    Https,
    Ssh,
    File,
}

impl Scheme {
    fn name(self) -> &'static str {
        match self {
            Self::Https => "https",
            Self::Ssh => "ssh",
            Self::File => "file",
        }
    }
}

/// A URL and credentials that passed the checks.
struct Remote<'a> {
    url: &'a str,
    scheme: Scheme,
}

impl<'a> Remote<'a> {
    fn new(url: &'a str, options: &Options) -> Result<Self, SourceError> {
        let scheme = check_url(url, options.allow_file)?;
        match (&options.credentials, scheme) {
            (None, Scheme::Https | Scheme::File) => {}
            (None, Scheme::Ssh) => {
                return Err(SourceError::Credentials("ssh needs a key and known hosts: set ZYVOR_DHRUVA_SSH_KEY and ZYVOR_DHRUVA_SSH_KNOWN_HOSTS"))
            }
            (Some(Credentials::Https { username, token }), Scheme::Https) => {
                let bad = |s: &str| s.chars().any(char::is_control);
                if token.is_empty() || bad(token) || bad(username) || username.contains(':') {
                    return Err(SourceError::Credentials("empty or malformed"));
                }
            }
            (Some(Credentials::Ssh { key, known_hosts }), Scheme::Ssh) => {
                // Git hands the ssh command to a shell, and ssh expands `%`.
                for path in [key, known_hosts] {
                    let plain = path.is_absolute()
                        && path
                            .as_os_str()
                            .as_bytes()
                            .iter()
                            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(b));
                    if !plain {
                        return Err(SourceError::Credentials("ssh file path"));
                    }
                }
            }
            (Some(_), _) => return Err(SourceError::Credentials("wrong kind for this URL")),
        }
        Ok(Self { url, scheme })
    }
}

fn check_url(url: &str, allow_file: bool) -> Result<Scheme, SourceError> {
    let refuse = |why| Err(SourceError::Url(why));
    if url.len() > 2048 {
        return refuse("too long");
    }
    if url.chars().any(|c| c.is_control() || c == ' ' || c == '\\') {
        return refuse("has a space, a backslash or a control character");
    }
    let (scheme, rest) = match url.split_once("://") {
        Some(("https", rest)) => (Scheme::Https, rest),
        Some(("ssh", rest)) => (Scheme::Ssh, rest),
        Some(("file", rest)) if allow_file => (Scheme::File, rest),
        _ => return refuse("only https:// and ssh:// are allowed"),
    };
    if url.contains(['?', '#']) || escapes_control(url) {
        return refuse("has a query, a fragment or an encoded control character");
    }
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    if path.len() < 2 {
        return refuse("no repository path");
    }
    if scheme == Scheme::File {
        return if authority.is_empty() {
            Ok(scheme)
        } else {
            refuse("file URLs must be file:///path")
        };
    }
    let host_port = match authority.rsplit_once('@') {
        None => authority,
        Some((user, host)) if scheme == Scheme::Ssh && is_name(user, "._-") => host,
        Some(_) => return refuse("credentials do not belong in the URL"),
    };
    let (host, port) = if let Some(v6) = host_port.strip_prefix('[') {
        let Some((host, after)) = v6.split_once(']') else {
            return refuse("bad host");
        };
        let ok = !host.is_empty() && host.bytes().all(|b| b.is_ascii_hexdigit() || b == b':');
        if !ok || !(after.is_empty() || after.starts_with(':')) {
            return refuse("bad host");
        }
        (None, after.strip_prefix(':'))
    } else {
        match host_port.split_once(':') {
            Some((host, port)) => (Some(host), Some(port)),
            None => (Some(host_port), None),
        }
    };
    if host.is_some_and(|h| !is_name(h, ".-")) {
        return refuse("bad host");
    }
    if port.is_some_and(|p| p.parse::<u16>().is_err()) {
        return refuse("bad port");
    }
    Ok(scheme)
}

/// Letters, digits and `extra`, not starting with `-`.
fn is_name(s: &str, extra: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// Git decodes `%XX`, so an encoded newline would reach the server or ssh.
fn escapes_control(url: &str) -> bool {
    url.split('%').skip(1).any(|after| {
        let code = after
            .get(..2)
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        !matches!(code, Some(0x20..=0x7e | 0x80..=0xff))
    })
}

/// The rules of `git check-ref-format`, so a name can never be a refspec, a
/// pattern or an option.
fn check_ref(name: &str) -> Result<(), SourceError> {
    let bad_char = |c: char| c.is_control() || " ~^:?*[\\".contains(c);
    let bad = name.is_empty()
        || name.len() > 255
        || name == "@"
        || name == "HEAD"
        || name.starts_with(['-', '+'])
        || name.ends_with('.')
        || name.contains("..")
        || name.contains("@{")
        || name.contains(bad_char)
        || name
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"));
    if bad {
        Err(SourceError::Ref("not a plain branch or tag name"))
    } else {
        Ok(())
    }
}

/// One operation's git commands: same environment, same deadline.
struct Git<'a> {
    options: &'a Options,
    directory: &'a Path,
    env: Vec<(OsString, OsString)>,
    config: Vec<String>,
    secrets: Vec<String>,
    deadline: Instant,
}

impl<'a> Git<'a> {
    fn new(
        remote: &Remote<'_>,
        options: &'a Options,
        directory: &'a Path,
    ) -> Result<Self, SourceError> {
        let scheme = remote.scheme.name();
        let mut env: Vec<(OsString, OsString)> = Vec::new();
        let mut set = |k: &str, v: &OsStr| env.push((k.into(), v.to_owned()));
        if let Some(path) = std::env::var_os("PATH") {
            set("PATH", &path);
        }
        for (k, v) in [
            ("LC_ALL", "C"),
            ("HOME", "/dev/null"),
            ("XDG_CONFIG_HOME", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_ATTR_NOSYSTEM", "1"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_ALLOW_PROTOCOL", scheme),
        ] {
            set(k, v.as_ref());
        }
        // Stops git from using a repository above the working directory.
        let parent = directory.parent().unwrap_or(directory);
        set("GIT_CEILING_DIRECTORIES", parent.as_os_str());

        let mut secrets = Vec::new();
        match &options.credentials {
            Some(Credentials::Https { username, token }) => {
                // In the environment, never in the arguments, which any user
                // of the machine can list.
                let basic = base64(format!("{username}:{token}").as_bytes());
                set("GIT_CONFIG_COUNT", "1".as_ref());
                let key = format!("http.{}.extraHeader", remote.url);
                set("GIT_CONFIG_KEY_0", key.as_ref());
                let header = format!("Authorization: Basic {basic}");
                set("GIT_CONFIG_VALUE_0", header.as_ref());
                secrets = vec![token.clone(), basic];
            }
            Some(Credentials::Ssh { key, known_hosts }) => {
                let command = format!(
                    "ssh -F /dev/null -o BatchMode=yes -o IdentitiesOnly=yes \
                     -o IdentityAgent=none -o StrictHostKeyChecking=yes \
                     -o GlobalKnownHostsFile=/dev/null -o UserKnownHostsFile={} -i {}",
                    known_hosts.display(),
                    key.display()
                );
                set("GIT_SSH_COMMAND", command.as_ref());
                set("GIT_SSH_VARIANT", "ssh".as_ref());
            }
            None => {}
        }

        let allow = format!("protocol.{scheme}.allow=always");
        let config = [
            "protocol.allow=never",
            &allow,
            "protocol.version=2",
            "core.hooksPath=/dev/null",
            "core.attributesFile=/dev/null",
            "core.autocrlf=false",
            "core.symlinks=true",
            "core.protectHFS=true",
            "core.protectNTFS=true",
            "core.fsmonitor=false",
            "core.askPass=",
            "credential.helper=",
            "http.followRedirects=false",
            "transfer.fsckObjects=true",
            "fetch.unpackLimit=1",
            "fetch.recurseSubmodules=no",
            "submodule.recurse=false",
            "gc.auto=0",
            "maintenance.auto=false",
        ]
        .map(str::to_owned)
        .to_vec();

        Ok(Self {
            options,
            directory,
            env,
            config,
            secrets,
            deadline: Instant::now() + options.timeout,
        })
    }

    /// Runs git and returns its output. It is killed, with everything it
    /// started, at the deadline, when it prints more than `max_output` bytes or
    /// when `watched` grows past the size limit.
    fn run(
        &self,
        args: &[&OsStr],
        max_output: usize,
        watched: Option<&Path>,
    ) -> Result<Vec<u8>, SourceError> {
        if Instant::now() >= self.deadline {
            return Err(SourceError::Timeout);
        }
        let mut command = Command::new(&self.options.git);
        #[cfg(test)]
        command.args(&self.options.pre_args);
        for setting in &self.config {
            command.arg("-c").arg(setting);
        }
        command
            .args(args)
            .current_dir(self.directory)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = command.spawn()?;
        let group = child.id() as libc::pid_t;
        let stdout = drain(child.stdout.take(), max_output);
        let stderr = drain(child.stderr.take(), 16 * 1024);

        let too_big = |dir: &Path| disk_usage(dir) > self.options.max_bytes;
        let mut output = None;
        let status = loop {
            if output.is_none() {
                output = stdout.try_recv().ok();
            }
            if output.as_ref().is_some_and(|(_, over)| *over) {
                break Err(SourceError::TooLarge("git output"));
            }
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(e) => break Err(e.into()),
            }
            if Instant::now() >= self.deadline {
                break Err(SourceError::Timeout);
            }
            if watched.is_some_and(too_big) {
                break Err(SourceError::TooLarge("download"));
            }
            thread::sleep(Duration::from_millis(10));
        };
        // SAFETY: kill has no memory effects. The group is the child's own, and
        // helpers such as ssh must not outlive it.
        unsafe { libc::kill(-group, libc::SIGKILL) };
        let _ = child.wait();
        let status = status?;

        // Bounded, in case a helper left the group and still holds a pipe.
        let grace = Duration::from_secs(5);
        let (out, over) = match output {
            Some(output) => output,
            None => stdout
                .recv_timeout(grace)
                .map_err(|_| SourceError::Timeout)?,
        };
        if over {
            return Err(SourceError::TooLarge("git output"));
        }
        if watched.is_some_and(too_big) {
            return Err(SourceError::TooLarge("download"));
        }
        if !status.success() {
            let (mut err, cut) = stderr.recv_timeout(grace).unwrap_or_default();
            if cut {
                // Half a secret at the cut would not be recognised.
                let longest = self.secrets.iter().map(String::len).max();
                err.truncate(err.len().saturating_sub(longest.unwrap_or(0)));
            }
            return Err(SourceError::Git(self.clean(&err)));
        }
        Ok(out)
    }

    /// Makes git's error text safe to show and log.
    fn clean(&self, stderr: &[u8]) -> String {
        let mut text = String::from_utf8_lossy(stderr).into_owned();
        for secret in &self.secrets {
            text = text.replace(secret.as_str(), "[redacted]");
        }
        text.trim()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(500)
            .collect()
    }
}

/// Reads a pipe to its end on a thread, keeping at most `max` bytes. The flag
/// says that there was more.
fn drain<R: Read + Send + 'static>(pipe: Option<R>, max: usize) -> mpsc::Receiver<(Vec<u8>, bool)> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let (mut kept, mut over) = (Vec::new(), false);
        if let Some(mut pipe) = pipe {
            let mut chunk = [0; 8192];
            while let Ok(n @ 1..) = pipe.read(&mut chunk) {
                let room = n.min(max - kept.len());
                kept.extend_from_slice(&chunk[..room]);
                if room < n {
                    over = true;
                    break;
                }
            }
        }
        // Nobody listens any more if the command was already given up on.
        let _ = send.send((kept, over));
    });
    receive
}

/// Bytes in the files under `directory`, not following links. Files that go
/// away while it looks are skipped.
fn disk_usage(directory: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(directory) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(m) if m.is_dir() => disk_usage(&entry.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let mut bytes = [0; 3];
        bytes[..chunk.len()].copy_from_slice(chunk);
        let n = u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A private, empty directory that is removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!(
            "zyvor-dhruva-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(fs::canonicalize(path)?))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests;
