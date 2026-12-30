# Dhruva

![Dhruva: GitOps that applies only what you approved](docs/social.png)

*Dhruva* (ध्रुव) is the pole star: the sky turns around it and it stays put, as
a deployment stays on the one commit you approved.

GitOps delivery for any Kubernetes cluster, built to be an alternative to
Argo CD. [Zorvia](https://github.com/zyvorai/zyvor-zorvia) and Zyrion will be two
of its users.

**Status: early.** There is a library and a command line tool, tried end to end
on a throwaway k3s cluster. There is no server, controller or UI yet, and it has
never run a production workload.

## Try it

```sh
cargo install --path . --features cli

zyvor-dhruva plan  --app shop --repo https://github.com/you/repo --ref main --path deploy
zyvor-dhruva apply --app shop --repo https://github.com/you/repo --path deploy \
  --commit <commit from the plan> --approve <digest from the plan>
zyvor-dhruva history --app shop
```

`plan` changes nothing. `apply` plans again and refuses unless the result has the
digest you approved. It uses your current kubeconfig context, keeps its history
in a Secret (`--state-namespace`), and keeps the digest key in
`~/.config/zyvor-dhruva/key` (`--key-file`), so plan and apply need the same key.

- By default only common workload kinds in `--namespace` are allowed; add others
  with `--allow-kind group/Kind` and `--allow-cluster-kind`.
- A field changed with `kubectl` shows in the plan as drift. Overwriting it needs
  `--force-conflicts`.
- `--kustomize /path/to/kustomize` renders with Kustomize.
- An application name is up to 63 lowercase letters, digits and hyphens.
- A commit with no manifests is refused, so the command cannot yet remove a
  whole application.
- While an apply runs it holds a Lease, so a second apply of the same
  application is refused. If a run was killed, add `--resume`, only once you
  know it is dead. The lock covers runs that share a `--state-namespace`.

## Drift triage

```sh
zyvor-dhruva drift --app shop --repo https://github.com/you/repo --path deploy
```

For each object deployed before, `drift` lists the fields that differ from Git,
who `managedFields` says wrote them, whether Git changed them too, and suggests
`adopt`, `revert` or `review`. It also lists fields others added, which apply
leaves in place. It changes nothing, ignores no field for you and shows no live
value. A manager name is chosen by the client and is not an identity; the audit
log is not read.

## What the preview warns about

`plan` lists risks: data loss, downtime, added privileges and deletions. They are
worked out from the objects alone, so a plan with none is not proof that a change
is safe.

- **Data at risk** must be named to `apply` with `--accept-data-loss`, once for
  each object; `plan` prints the flags. This covers deleting disks, volumes,
  VMs, namespaces and definitions, and changes that make Kubernetes delete
  volumes later.
- **Virtual machines:** the plan says whether a change needs a restart, or can be
  applied by live migration or disk hotplug on a cluster set to `LiveUpdate`.
  These rules are tested against the KubeVirt documentation, not yet on a real
  KubeVirt cluster.
- **Ownership:** an object held by another application is marked in the plan.
- **Deletions** are limited to what the plan showed, and to the same object: one
  created again under the same name is left alone.

## Before a Kubernetes upgrade

```sh
zyvor-dhruva upgrade --app shop --repo https://github.com/you/repo --kube-version 1.34 \
  --against <earlier commit>   # or --live
```

It lists APIs in the manifests that are removed or deprecated in that release
(from the [official guide](https://kubernetes.io/docs/reference/using-api/deprecation-guide/)),
and custom resource versions their definition does not serve. With `--against`
or `--live` it also lists what a newer `CustomResourceDefinition` takes away:
versions, fields, or values it no longer accepts. It changes nothing, and exits
with a failure on a breaking finding. `--live` needs `get` on
`customresourcedefinitions`.

It reads only the manifests: objects already in the cluster, API calls made by
programs, Helm charts and CEL rules are not checked, so no findings is not proof
that an upgrade is safe.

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
| `flow` | Joins the parts and applies only the approved plan |
| `engine` | Dry run, apply by wave, wait for health, prune only after success, history and rollback |
| `upgrade` | Removed and deprecated APIs and `CustomResourceDefinition` changes |
| `health` | Success only once the cluster has processed the change |
| `kube` | A real cluster through the `kube` feature, with server-side apply |
| `job` | The manifest of the Job a deployment runs in |

```rust
use serde_json::json;
use zyvor_dhruva::{diff, Change};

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
