# zyvor-gitops

GitOps delivery for any Kubernetes cluster, built to be an alternative to
Argo CD. [Zorvia](https://github.com/zyvorai/zyvor-zorvia) and Zyrion will be two
of its users.

**Status: early, a library only.** The parts below work and are tested, but there
is no command line tool or server yet, and they are not yet connected into one
flow. In particular, **the apply engine does not yet check the digest you
approved in a preview**. Do not use it on a cluster you care about.

## Where it differs from a controller-based tool

- One Job per deployment, so one noisy application cannot slow the others.
- One exact commit from preview to apply.
- Success means the cluster processed this change and it is healthy.
- Virtual machines and their disks are first-class: nothing that holds data is
  pruned unless it says so.

These are the design goals. See [DESIGN.md](DESIGN.md) for what exists today.

## What works

| Module | Does |
|---|---|
| `source` | Resolves a branch or tag to a commit and fetches exactly that, treating the repository as hostile |
| `render` | Plain YAML or Kustomize, with remote bases, Helm and plugins refused; a policy for allowed kinds and namespaces |
| `plan` | Plans a whole set in waves, with a preview that leaves out Secret values and cloud-init data, and a digest |
| `diff`, `prune` | Three-way diff with drift; keeps anything that holds data unless it says otherwise |
| `engine` | Dry run, apply by wave, wait for health, prune only after success, history and rollback |
| `health` | Success only once the cluster has processed the change |
| `kube` | A real cluster through the `kube` feature, with server-side apply |
| `job` | The manifest of the Job a deployment runs in |

```rust
use serde_json::json;
use zyvor_gitops::{diff, Change};

let last = json!({"spec": {"replicas": 2}});
let new = json!({"spec": {"replicas": 3}});
let live = json!({"spec": {"replicas": 5}});

if let Change::Update(fields) = diff(Some(&last), &new, Some(&live)) {
    assert!(fields[0].drifted); // someone changed it by hand
}
```

`diff` returns raw values. Show users the preview from `plan`, which removes
Secret values.

## Build

```sh
cargo test
cargo test --features kube
```

The `kube` feature needs Rust 1.95 or later, and the final program chooses the
`k8s-openapi` version. `source` needs Unix and git 2.31 or later.

## Design

[DESIGN.md](DESIGN.md) describes the whole engine and what is left to build.
[docs/ai-roadmap.md](docs/ai-roadmap.md) lists planned AI and agent features.
[docs/rbac.yaml](docs/rbac.yaml) is an example of the permissions a Job needs.

## Security, contributing, licence

See [SECURITY.md](SECURITY.md) and [CONTRIBUTING.md](CONTRIBUTING.md).

The source is visible but **not open source**. It is under the
[Zyvor Production Licence v2.0](LICENSE): a paid Order is required before the
first copy, build or use.
