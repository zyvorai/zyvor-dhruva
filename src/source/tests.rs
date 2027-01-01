// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::io::Write;
use std::os::unix::fs::symlink;

use super::*;

/// A local repository to fetch from, with room for checkouts.
struct Repo {
    temp: TempDir,
    work: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let work = temp.0.join("repo");
        fs::create_dir(&work).unwrap();
        let repo = Self { temp, work };
        repo.git(&["init", "--quiet", "--initial-branch=main", "--template="]);
        repo
    }

    fn git_with(&self, args: &[&str], input: &[u8]) -> String {
        let mut child = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(&self.work)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_with(args, b"")
    }

    fn write(&self, name: &str, content: &[u8]) {
        let path = self.work.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn commit(&self) -> Revision {
        self.git(&["add", "-A"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", "c"]);
        Revision::parse(&self.git(&["rev-parse", "HEAD"])).unwrap()
    }

    fn url(&self) -> String {
        format!("file://{}", self.work.display())
    }

    fn dest(&self) -> PathBuf {
        self.temp.0.join("out")
    }

    fn fetch(&self, revision: &Revision, options: &Options) -> Result<Checkout, SourceError> {
        fetch(&self.url(), revision, &self.dest(), options)
    }

    /// Fetches and expects a refusal that leaves nothing behind.
    fn refused(&self, revision: &Revision, options: &Options) -> SourceError {
        let error = self.fetch(revision, options).unwrap_err();
        assert!(!self.dest().exists(), "left behind after {error}");
        error
    }
}

fn file_options() -> Options {
    Options {
        allow_file: true,
        ..Options::default()
    }
}

/// Options that run a shell script in place of git.
fn fake_git(temp: &TempDir, script: &str) -> Options {
    let path = temp.0.join("fake-git");
    fs::write(&path, script).unwrap();
    Options {
        git: PathBuf::from("/bin/sh"),
        pre_args: vec![path.into()],
        ..Options::default()
    }
}

#[test]
fn hostile_urls_are_refused() {
    for url in [
        "-oProxyCommand=x",
        "--upload-pack=touch /tmp/x",
        "ext::sh -c id",
        "ext::id",
        "fd::3",
        "transport::https://example.com/r",
        "git://example.com/r",
        "http://example.com/r",
        "HTTPS://example.com/r",
        "git@example.com:r.git",
        "/srv/repo",
        "file:///srv/repo",
        "https://user:hunter2@example.com/r",
        "https://token@example.com/r",
        "ssh://git:hunter2@example.com/r",
        "ssh://-oProxyCommand=x/r",
        "ssh://-l@example.com/r",
        "ssh://git@-host/r",
        "ssh://example.com:-1/r",
        "ssh://%2DoProxyCommand=x/r",
        "https://example.com/r%0ahost=evil",
        "https://example.com/r%",
        "https://example.com/r?x=1",
        "https://example.com/r\n",
        "https://example.com",
        "https:///r",
        "https://[::1/r",
    ] {
        let error = check_url(url, false).expect_err(url);
        assert!(!error.to_string().contains("hunter2"), "{error}");
    }
    for url in [
        "https://example.com/org/repo.git",
        "https://example.com:8443/a%20b/_git/r",
        "ssh://git@example.com:22/org/repo.git",
        "https://[::1]:8443/r",
    ] {
        check_url(url, false).expect(url);
    }
    assert!(check_url("file://host/srv/repo", true).is_err());
}

#[test]
fn credentials_must_fit_the_url() {
    let https = Options {
        credentials: Some(Credentials::Https {
            username: "u".into(),
            token: "hunter2".into(),
        }),
        ..Options::default()
    };
    assert!(Remote::new("ssh://example.com/r", &https).is_err());
    assert!(Remote::new("ssh://example.com/r", &Options::default()).is_err());
    assert!(!format!("{https:?}").contains("hunter2"));
    for key in ["relative", "/tmp/a key", "/tmp/$(id)", "/tmp/%h"] {
        let ssh = Options {
            credentials: Some(Credentials::Ssh {
                key: key.into(),
                known_hosts: "/etc/known".into(),
            }),
            ..Options::default()
        };
        assert!(Remote::new("ssh://example.com/r", &ssh).is_err(), "{key}");
    }
}

#[test]
fn refspecs_and_options_are_not_names() {
    for name in [
        "",
        "-x",
        "--upload-pack=id",
        "+main",
        "main:refs/heads/x",
        "refs/heads/*",
        "a..b",
        "a b",
        "a\nb",
        "main^{}",
        "main~1",
        "@",
        "HEAD",
        "a@{1}",
        "/a",
        "a/",
        "a//b",
        ".a",
        "a.lock",
        "a.",
        "a\\b",
    ] {
        assert!(check_ref(name).is_err(), "{name:?}");
    }
    for name in ["main", "release/1.x", "v1.0.0", "refs/tags/v1"] {
        check_ref(name).expect(name);
    }
    let error = resolve(
        "https://example.invalid/r",
        "refs/pull/1/head",
        &Options::default(),
    );
    assert!(matches!(error, Err(SourceError::Ref(_))));
}

#[test]
fn branches_and_tags_resolve_to_commits() {
    let repo = Repo::new();
    repo.write("a", b"1");
    let first = repo.commit();
    repo.git(&["tag", "light"]);
    repo.git(&["tag", "-a", "-m", "m", "v1"]);
    repo.git(&["branch", "both"]);
    repo.write("a", b"2");
    let second = repo.commit();
    repo.git(&["tag", "both"]);
    repo.git(&["branch", "x/main"]);

    let get = |name: &str| resolve(&repo.url(), name, &file_options());
    assert_eq!(get("main").unwrap(), second);
    assert_eq!(get("light").unwrap(), first);
    assert_eq!(get("v1").unwrap(), first);
    assert_eq!(get("refs/tags/v1").unwrap(), first);
    assert_eq!(get("refs/heads/both").unwrap(), first);
    assert_eq!(get("refs/tags/both").unwrap(), second);
    assert!(matches!(get("both"), Err(SourceError::Ambiguous)));
    assert!(matches!(get("nope"), Err(SourceError::NotFound)));
    assert_eq!(get(first.as_str()).unwrap(), first);
    assert!(resolve(&repo.url(), "main", &Options::default()).is_err());
}

#[test]
fn fetches_exactly_the_commit() {
    let repo = Repo::new();
    repo.write("app/a.yaml", b"one\n");
    repo.write("app/crlf", b"a\r\nb\r\n");
    repo.write("id", b"$Id$\n");
    repo.write("app/lf", b"a\n");
    symlink("app/a.yaml", repo.work.join("link")).unwrap();
    repo.commit();
    // Added afterwards, so that the files above are stored unconverted.
    // Attributes must not rewrite them on the way out.
    repo.write(".gitattributes", b"* text eol=crlf ident filter=evil\n");
    // `add -A` would look at the other files again and convert them.
    repo.git(&["add", ".gitattributes"]);
    repo.git(&["commit", "--quiet", "-m", "c"]);
    let first = Revision::parse(&repo.git(&["rev-parse", "HEAD"])).unwrap();
    assert_eq!(repo.git(&["cat-file", "-s", "HEAD:app/crlf"]), "6");
    repo.write("app/a.yaml", b"two\n");
    repo.commit();

    let checkout = repo.fetch(&first, &file_options()).unwrap();
    let read = |p: &str| fs::read(checkout.path(p).unwrap()).unwrap();
    assert_eq!(read("app/a.yaml"), b"one\n");
    assert_eq!(read("link"), b"one\n");
    assert_eq!(read("app/crlf"), b"a\r\nb\r\n");
    assert_eq!(read("app/lf"), b"a\n");
    assert_eq!(read("id"), b"$Id$\n");
    assert_eq!(checkout.revision(), &first);
    assert!(!checkout.root().join(".git").exists());
    assert_eq!(checkout.path(".").unwrap(), checkout.root());

    // The directory is no longer fresh, and is left alone.
    assert!(matches!(
        repo.fetch(&first, &file_options()),
        Err(SourceError::Io(_))
    ));
    assert!(checkout.root().join("app/a.yaml").exists());
}

#[test]
fn paths_stay_inside() {
    let repo = Repo::new();
    repo.write("a", b"1");
    let commit = repo.commit();
    let checkout = repo.fetch(&commit, &file_options()).unwrap();
    for bad in ["", "..", "../x", "a/../../x", "/etc/passwd", "a\0"] {
        assert!(
            matches!(checkout.path(bad), Err(SourceError::Path(_))),
            "{bad:?}"
        );
    }
    assert!(checkout.path("missing").is_err());
    // Even a link that appears later is not followed out.
    symlink("/etc", checkout.root().join("later")).unwrap();
    assert!(matches!(checkout.path("later"), Err(SourceError::Path(_))));
}

#[test]
fn links_that_lead_outside_are_refused() {
    let cases: &[&[(&str, &str)]] = &[
        &[("l", "/etc/passwd")],
        &[("l", "../../etc")],
        &[("d/l", "../..")],
        // Each link looks harmless; together they climb out.
        &[("here", "."), ("out", "here/..")],
        &[("l", ".git/config")],
        &[("l", "missing")],
        &[("a", "b"), ("b", "a")],
    ];
    for links in cases {
        let repo = Repo::new();
        for (name, target) in *links {
            let path = repo.work.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(target, path).unwrap();
        }
        let commit = repo.commit();
        let error = repo.refused(&commit, &file_options());
        assert!(matches!(error, SourceError::Unsafe(_)), "{links:?} {error}");
    }
}

#[test]
fn submodules_are_not_fetched() {
    let repo = Repo::new();
    repo.write(
        ".gitmodules",
        b"[submodule \"s\"]\n path = s\n url = ext::id\n",
    );
    repo.git(&["add", ".gitmodules"]);
    let other = "1".repeat(40);
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{other},s"),
    ]);
    repo.git(&["commit", "--quiet", "-m", "c"]);
    let commit = Revision::parse(&repo.git(&["rev-parse", "HEAD"])).unwrap();
    let checkout = repo.fetch(&commit, &file_options()).unwrap();
    let s = checkout.path("s").unwrap();
    assert_eq!(fs::read_dir(s).unwrap().count(), 0);
}

/// Writes a tree that porcelain git would refuse to make, and commits it.
fn crafted(repo: &Repo, entries: &[(&str, &str, &str)]) -> Revision {
    let mut raw = Vec::new();
    for (mode, name, id) in entries {
        raw.extend_from_slice(format!("{mode} {name}\0").as_bytes());
        raw.extend(
            (0..id.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&id[i..i + 2], 16).unwrap()),
        );
    }
    let tree = repo.git_with(
        &["hash-object", "-t", "tree", "--literally", "-w", "--stdin"],
        &raw,
    );
    let commit = repo.git(&["commit-tree", &tree, "-m", "c"]);
    repo.git(&["update-ref", "refs/heads/main", &commit]);
    Revision::parse(&commit).unwrap()
}

#[test]
fn trees_that_write_outside_are_refused() {
    for name in [".git", "..", ".GIT", "a/b"] {
        let repo = Repo::new();
        let blob = repo.git_with(&["hash-object", "-w", "--stdin"], b"x");
        let commit = crafted(&repo, &[("100644", name, &blob)]);
        repo.refused(&commit, &file_options());
    }
}

#[test]
fn case_collisions_are_not_silently_dropped() {
    let repo = Repo::new();
    let blob = repo.git_with(&["hash-object", "-w", "--stdin"], b"x");
    let commit = crafted(&repo, &[("100644", "A", &blob), ("100644", "a", &blob)]);
    fs::write(repo.temp.0.join("probe"), "").unwrap();
    let insensitive = repo.temp.0.join("PROBE").exists();
    assert_eq!(
        repo.fetch(&commit, &file_options()).is_err(),
        insensitive,
        "both files must exist or the checkout must be refused"
    );
}

#[test]
fn only_commits_are_checked_out() {
    let repo = Repo::new();
    repo.write("a", b"1");
    repo.commit();
    repo.git(&["tag", "-a", "-m", "m", "v1"]);
    let tag = Revision::parse(&repo.git(&["rev-parse", "v1"])).unwrap();
    assert!(matches!(
        repo.refused(&tag, &file_options()),
        SourceError::NotACommit
    ));
    let missing = Revision::parse(&"1".repeat(40)).unwrap();
    assert!(matches!(
        repo.refused(&missing, &file_options()),
        SourceError::Git(_)
    ));
}

#[test]
fn size_limits_hold() {
    let repo = Repo::new();
    repo.write("big", &vec![0; 2 * 1024 * 1024]);
    repo.write("d/b", b"2");
    let commit = repo.commit();

    // Zeros compress well: the download is small and the file is not.
    let options = Options {
        max_bytes: 1024 * 1024,
        ..file_options()
    };
    assert!(matches!(
        repo.refused(&commit, &options),
        SourceError::TooLarge("total file size")
    ));
    let options = Options {
        max_bytes: 100,
        ..file_options()
    };
    assert!(matches!(
        repo.refused(&commit, &options),
        SourceError::TooLarge("download")
    ));
    let options = Options {
        max_files: 2,
        ..file_options()
    };
    assert!(matches!(
        repo.refused(&commit, &options),
        SourceError::TooLarge("number of files")
    ));
}

#[test]
fn a_tree_bomb_is_not_checked_out() {
    let repo = Repo::new();
    let blob = repo.git_with(&["hash-object", "-w", "--stdin"], b"x");
    let mut line = format!("100644 blob {blob}\tf\n");
    // Ten levels of ten names each: ten thousand million files.
    let mut tree = String::new();
    for _ in 0..10 {
        tree = repo.git_with(&["mktree"], line.as_bytes());
        line = (0..10)
            .map(|i| format!("040000 tree {tree}\t{i}\n"))
            .collect();
    }
    let id = repo.git(&["commit-tree", &tree, "-m", "c"]);
    repo.git(&["update-ref", "refs/heads/main", &id]);
    let commit = Revision::parse(&id).unwrap();
    let options = Options {
        max_files: 1000,
        ..file_options()
    };
    assert!(matches!(
        repo.refused(&commit, &options),
        SourceError::TooLarge(_)
    ));
}

#[test]
fn a_slow_git_is_killed_with_its_children() {
    let temp = TempDir::new().unwrap();
    let marker = temp.0.join("survived");
    let script = format!("(sleep 2; : > {}) &\nsleep 30\n", marker.display());
    let options = Options {
        timeout: Duration::from_millis(300),
        ..fake_git(&temp, &script)
    };
    let start = Instant::now();
    let error = resolve("https://example.invalid/r", "main", &options);
    assert!(matches!(error, Err(SourceError::Timeout)), "{error:?}");
    assert!(start.elapsed() < Duration::from_secs(2));
    thread::sleep(Duration::from_millis(2500));
    assert!(!marker.exists());
}

#[test]
fn endless_output_is_cut_off() {
    let temp = TempDir::new().unwrap();
    let options = fake_git(&temp, "while :; do echo aaaaaaaaaaaaaaaa; done\n");
    let error = resolve("https://example.invalid/r", "main", &options);
    assert!(
        matches!(error, Err(SourceError::TooLarge("git output"))),
        "{error:?}"
    );
}

#[test]
fn the_token_is_not_in_arguments_or_errors() {
    let temp = TempDir::new().unwrap();
    let log = temp.0.join("log");
    // Records how it was called, then plays a server that echoes the header.
    let script = format!(
        "echo \"$@\" > {log}.args\nenv > {log}.env\n\
         echo \"remote: $GIT_CONFIG_VALUE_0 hunter2\" >&2\nexit 1\n",
        log = log.display()
    );
    let options = Options {
        credentials: Some(Credentials::Https {
            username: "u".into(),
            token: "hunter2".into(),
        }),
        ..fake_git(&temp, &script)
    };
    let error = resolve("https://example.invalid/r", "main", &options).unwrap_err();
    let basic = base64(b"u:hunter2");
    let shown = format!("{error} {error:?}");
    assert!(shown.contains("[redacted]"), "{shown}");
    assert!(
        !shown.contains("hunter2") && !shown.contains(&basic),
        "{shown}"
    );

    let args = fs::read_to_string(temp.0.join("log.args")).unwrap();
    assert!(!args.contains("hunter2") && !args.contains(&basic));
    assert!(args.contains("protocol.allow=never"));
    let env = fs::read_to_string(temp.0.join("log.env")).unwrap();
    assert!(env.contains(&format!("Authorization: Basic {basic}")));
    assert!(env.contains("GIT_CONFIG_NOSYSTEM=1"));
    assert!(env.contains("GIT_TERMINAL_PROMPT=0"));
    // The caller's own environment does not come through.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    assert!(!env.contains("CARGO_"));
}

#[test]
fn base64_matches_known_values() {
    for (text, encoded) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(base64(text.as_bytes()), encoded);
    }
}

#[test]
fn ssh_credentials_come_from_both_variables_and_only_for_ssh() {
    let both = |name: &str| Some(OsString::from(format!("/k/{name}")));
    let key_only = |name: &str| (name == SSH_KEY_VAR).then(|| OsString::from("/k/id"));
    let ssh = "ssh://git@example.com/repo";

    let found = Options::default().ssh_from(ssh, both).credentials;
    assert!(matches!(found, Some(Credentials::Ssh { .. })));
    assert!(Options::default()
        .ssh_from(ssh, key_only)
        .credentials
        .is_none());
    let https = Options::default().ssh_from("https://example.com/repo", both);
    assert!(https.credentials.is_none());
}
