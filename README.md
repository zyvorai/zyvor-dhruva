<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/social-dark.svg">
  <img src="docs/social-light.svg" width="100%" alt="Zyvor Dhruva: apply only what you approved. Plan, approve, apply.">
</picture>

[![CI](https://github.com/zyvorai/zyvor-dhruva/actions/workflows/ci.yml/badge.svg)](https://github.com/zyvorai/zyvor-dhruva/actions/workflows/ci.yml)
![Status: early](https://img.shields.io/badge/status-early-f59e0b)
![Rust](https://img.shields.io/badge/built_with-Rust-b7410e?logo=rust&logoColor=white)
![Kubernetes](https://img.shields.io/badge/Kubernetes-326ce5?logo=kubernetes&logoColor=white)
![KubeVirt](https://img.shields.io/badge/KubeVirt-VMs-00a4b4)
[![License: Zyvor Production Licence v2.0](https://img.shields.io/badge/license-Zyvor_Production_Licence_v2.0-0071e3)](LICENSE)

[Quickstart](#quickstart) &nbsp;·&nbsp; [Tutorials](docs/README.md) &nbsp;·&nbsp; [Guide](docs/guide.md) &nbsp;·&nbsp; [Architecture](docs/architecture.md)

</div>

<p align="center"><b>What you previewed is what gets applied. Nothing else.</b></p>

*Dhruva* (ध्रुव) is the pole star: the sky turns around it and it stays put, as a
deployment stays on the one commit you approved. It is GitOps delivery for any
Kubernetes cluster, built to be an alternative to Argo CD.
[Zorvia](https://github.com/zyvorai/zyvor-zorvia) and Zyrion will be two of its
users.

**Status: early.** There is a library and a command line tool, tried end to end
on a throwaway k3s cluster. There is no server, controller or UI yet, and it has
never run a production workload.

## Quickstart

Needs Rust 1.95+, git 2.31+ on macOS or Linux, and a kubeconfig.

```sh
git clone https://github.com/zyvorai/zyvor-dhruva.git && cd zyvor-dhruva
cargo install --path . --features cli
```

See what a commit would do, then apply exactly that:

```sh
dhruva plan  --app shop --repo https://github.com/you/repo --ref main --path deploy
dhruva apply --app shop --repo https://github.com/you/repo --path deploy \
  --commit <commit from the plan> --approve <digest from the plan>
```

`plan` changes nothing. `apply` plans again and refuses unless the result has the
digest you approved. Options, private repositories and locking:
[guide](docs/guide.md#plan-and-apply).

## How it works

```mermaid
flowchart LR
  G[(Git commit)] --> P[plan<br/>preview and digest]
  C[(Cluster)] --> P
  P --> H{{You approve<br/>the digest}}
  H --> A[apply<br/>plans again, must match]
  A --> W[apply by wave<br/>wait for health]
  W --> R[prune<br/>only after success]
```

## What you get

<table>
<tr>
<td width="33%" valign="top">

**Approve, then apply**

One exact commit from preview to apply, with risks and data loss listed. [Risks](docs/guide.md#what-the-preview-warns-about)

</td>
<td width="33%" valign="top">

**Virtual machines**

KubeVirt health, restart needs, and a running VM written out for Git. [Import](docs/guide.md#importing-a-running-vm) · [Health](docs/guide.md#vm-health)

</td>
<td width="33%" valign="top">

**Safe pruning**

Nothing that holds data is deleted unless it says so and you name it to `apply`.

</td>
</tr>
<tr>
<td width="33%" valign="top">

**Drift triage**

Which fields differ, who wrote them, and whether to adopt or revert. [Drift](docs/guide.md#drift-triage)

</td>
<td width="33%" valign="top">

**After an apply**

`status`, `rollback`, `remove` and `explain`, which quotes evidence with no AI. [Commands](docs/guide.md#after-an-apply)

</td>
<td width="33%" valign="top">

**Read-only MCP**

Assistants can read deployments; no tool approves or changes anything. [MCP](docs/guide.md#for-agents-an-mcp-server)

</td>
</tr>
<tr>
<td width="33%" valign="top">

**Review before merge**

`audit` a repository and `compare` two environments, with no cluster. [Audit](docs/guide.md#audit-a-repository) · [Compare](docs/guide.md#compare-two-environments)

</td>
<td width="33%" valign="top">

**Upgrade check**

Removed APIs and CRD changes before a Kubernetes upgrade. [Upgrade](docs/guide.md#before-a-kubernetes-upgrade)

</td>
<td width="33%" valign="top">

**Any cluster**

Your current kubeconfig context; history is kept in a Secret. No controller to install.

</td>
</tr>
</table>

## Where it differs from a controller-based tool

- One Job per deployment, so one noisy application cannot slow the others.
- One exact commit from preview to apply.
- Success means the cluster processed this change and it is healthy.
- Virtual machines and their disks are first-class: nothing that holds data is
  pruned unless it says so.

These are the design goals. See [Architecture](docs/architecture.md) for what exists today.

## Use it as a library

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

`diff` returns raw values. Show users the preview from `plan`, which removes
Secret values. The modules are listed in the [guide](docs/guide.md#modules).

```sh
cargo test
cargo test --features kube
```

The `kube` feature needs Rust 1.95 or later, and the final program chooses the
`k8s-openapi` version. `source` needs Unix and git 2.31 or later.

## Maturity

Not built: a server, controller or UI. Never run in production. The restart and
live-update rules are tested against the KubeVirt documentation, not a real
cluster, and neither are the `vm-health` rules, the drafted audit policies or
[docs/rbac.yaml](docs/rbac.yaml). Private HTTPS repositories cannot be read
from the command line yet.

## Documentation

| Topic | Pages |
|---|---|
| Learn | [Install](docs/install.md) · [Tutorials](docs/README.md) |
| Use | [Guide](docs/guide.md) · [Permissions](docs/rbac.yaml) |
| Understand | [Architecture](docs/architecture.md) |
| Project | [Changelog](CHANGELOG.md) · [Security](SECURITY.md) · [Contributing](CONTRIBUTING.md) |

## Licence

The source is visible but **not open source**. It is under the
[Zyvor Production Licence v2.0](LICENSE): a paid Order is required before the
first copy, build or use. [Pricing](https://zyvor.dev/pricing) · sales@zyvor.dev

Copyright © 2026 Zyvor AI Labs Private Limited · [zyvor.dev](https://zyvor.dev)
