# zyvor-gitops

GitOps delivery for any Kubernetes cluster, built to be an alternative to
Argo CD. [Zorvia](https://github.com/zyvorai/zyvor-zorvia) and Zyrion will be two
of its users.

**Status: early.** It makes the decisions of a deployment on objects you give it.
It does not yet read Git, render Kustomize or talk to a cluster, so it cannot
deploy anything.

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
| `revision` | Accepts only a full commit ID, so what gets deployed cannot move |
| `diff` | Compares last applied, new and live objects, and flags hand edits |
| `prune` | Keeps VMs, volumes, namespaces and CRDs unless the object allows deletion; says when a VM needs a restart |
| `health` | Reports success only when the cluster has processed the change, and carries the resource's own error |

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

`diff` returns raw values. Do not show a Secret's changes to users: redaction is
not built yet.

## Build

```sh
cargo test
```

## Design

[DESIGN.md](DESIGN.md) describes the whole engine and what is left to build.

## Security, contributing, licence

See [SECURITY.md](SECURITY.md) and [CONTRIBUTING.md](CONTRIBUTING.md).

The source is visible but **not open source**. It is under the
[Zyvor Production Licence v2.0](LICENSE): a paid Order is required before the
first copy, build or use.
