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

[Quickstart](#quickstart) &nbsp;·&nbsp; [Use cases](#use-cases) &nbsp;·&nbsp; [Web console](#web-console) &nbsp;·&nbsp; [Tutorials](docs/README.md) &nbsp;·&nbsp; [Guide](docs/guide.md) &nbsp;·&nbsp; [Architecture](docs/architecture.md)

</div>

<p align="center"><b>What you previewed is what gets applied. Nothing else.</b></p>

*Dhruva* (ध्रुव) is the pole star: the sky turns around it and it stays put, as a
deployment stays on the one commit you approved. It is GitOps delivery for any
Kubernetes cluster, built to be an alternative to Argo CD.
[Zorvia](https://github.com/zyvorai/zyvor-zorvia) and Zyrion will be two of its
users.

**Status: early.** There is a library and a command line tool, tried end to end
on a throwaway k3s cluster. There is now also a
[controller](docs/guide.md#the-controller) and
[approving from the web console](docs/console.md#approve-from-the-console), which
have **not** been tried on a real cluster. It has never run a production
workload.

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

## Use cases

| You want to | Run | More |
|---|---|---|
| **Deploy** | | |
| See what a commit would change | `dhruva plan`, or `summarize` for plain words | [First deployment](docs/tutorials/01-first-deployment.md) |
| Apply exactly what you approved | `dhruva apply --approve <digest>` | [Plan and apply](docs/guide.md#plan-and-apply) |
| Plan each new commit and wait for approval | `dhruva controller` (not tried on a real cluster) | [Controller](docs/guide.md#the-controller) |
| Approve in the browser, by name | `dhruva console --approvers-file` | [Approvals](docs/console.md#approve-from-the-console) |
| Go back to an earlier commit | `dhruva rollback` | [After an apply](docs/guide.md#after-an-apply) |
| Delete an application | `dhruva remove` | [After an apply](docs/guide.md#after-an-apply) |
| Deploy from a private repository | SSH key or HTTPS token variables | [Private repositories](docs/tutorials/06-private-repositories.md) |
| **Watch** | | |
| Check what is applied and in sync | `dhruva status`, `history` | [After an apply](docs/guide.md#after-an-apply) |
| Find who changed something by hand | `dhruva drift` | [Drift](docs/tutorials/02-drift.md) |
| Stop noisy fields showing on every plan | `dhruva noise`, `noise-check` | [Noise](docs/guide.md#fields-that-differ-on-every-plan) |
| See it all in a browser | `dhruva console` | [Web console](docs/console.md) |
| **Fix** | | |
| Learn why something failed or is stuck | `dhruva explain`, `doctor` | [Troubleshooting](docs/tutorials/05-troubleshooting.md) |
| Line up deployments with events | `dhruva timeline` | [Troubleshooting](docs/tutorials/05-troubleshooting.md) |
| Draft an incident report | `dhruva incident` | [Incident report](docs/guide.md#incident-report-draft) |
| See what depends on what | `dhruva map` | [Guide](docs/guide.md) |
| **Virtual machines** | | |
| Put a running VM into Git | `dhruva import-vm` | [Import](docs/guide.md#importing-a-running-vm) |
| Tell a stopped VM from a broken one | `dhruva vm-health` | [VM health](docs/guide.md#vm-health) |
| Check a VM can live migrate | `dhruva vm-migratable`, `explain migration` | [Live migration](docs/guide.md#live-migration) |
| See which disks a change would destroy | `dhruva data-loss` | [Data-loss review](docs/guide.md#data-loss-review) |
| Find passwords in cloud-init | `dhruva lint` | [Lint](docs/guide.md#lint-virtual-machines) |
| **Review before merge, no cluster** | | |
| Audit a repository | `dhruva audit` | [Audit](docs/guide.md#audit-a-repository) |
| Compare staging with production | `dhruva compare` | [Compare](docs/guide.md#compare-two-environments) |
| Check before a Kubernetes upgrade | `dhruva upgrade` | [Upgrade](docs/guide.md#before-a-kubernetes-upgrade) |
| **With a model, optional** | | |
| Get a second look at a plan | `dhruva summarize --ai` | [Guide](docs/guide.md#a-models-second-look) |
| Have a failure explained | `dhruva explain apply --ai` | [Guide](docs/guide.md#a-models-explanation) |
| Ask in plain words | `dhruva ask "which apps have drifted?"` | [Guide](docs/guide.md) |
| Get a note on drift, a stuck deploy or an incident | `dhruva drift --ai`, `doctor --ai`, `incident --ai` | [Guide](docs/guide.md#a-models-note-on-drift-doctor-and-incident) |
| Know what a rollback will not undo | `dhruva rollback-advice` (a model is optional) | [Guide](docs/guide.md) |
| **Agents** | | |
| Let an assistant read deployments | `dhruva mcp` | [Agents](docs/tutorials/07-agents.md) |

## Web console

A page for applications, plans, drift and explanations, in light and dark. It is
read-only unless you name [approvers](docs/console.md#approve-from-the-console).

```sh
dhruva console --config examples/demo/apps.json
# open http://127.0.0.1:8090/
```

On `127.0.0.1` there is no sign-in. To let others in, give it a token and TLS.

### How do I get the password?

**There is no user name or password.** You sign in with an **access token**, and
whoever runs the console creates it. It is the content of the file passed as
`--token-file`.

```sh
openssl rand -hex 32 > token && chmod 600 token    # create it
cat token                                          # read it, to sign in
```

| You are | To get in |
|---|---|
| Running the console | `cat` the file you passed as `--token-file` |
| Using someone else's console | Ask them for the token |
| Locked out, or the token leaked | Write a new one to the same file and restart the console |

The browser keeps it for that tab only; **Sign out** forgets it. Everyone with
this token sees the same things and can approve nothing. Approvers are separate:
each has a name and a token of their own. TLS, approvers and the service
account are in the [console guide](docs/console.md).

## How it works

```mermaid
flowchart LR
  G[(Git commit)] --> P[plan<br/>preview and digest]
  C[(Cluster)] --> P
  P --> H{{You approve<br/>the digest}}
  H --> A[apply, by hand or in a Job<br/>plans again, must match]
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

Your current kubeconfig context; history is kept in a Secret. The command line needs no controller.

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
Secret values. The modules are listed in the [guide](docs/guide.md#modules).

```sh
cargo test
cargo test --features kube
```

The `kube` feature needs Rust 1.95 or later, and the final program chooses the
`k8s-openapi` version. `source` needs Unix and git 2.31 or later.

## Maturity

Early. Never run in production.

The controller, approving from the web console and applying inside the cluster
are new and **have not been tried on any cluster**. Their rules are covered by
unit tests over a fake cluster. The [Dockerfile](Dockerfile) has never been
built, no image is published, and
[controller-install.yaml](docs/controller-install.yaml) and
[console-rbac-approve.yaml](docs/console-rbac-approve.yaml) have never been
applied. Try them on a cluster you can throw away first.

Also not tried on a real cluster: the restart and live-update rules, which are
tested against the KubeVirt documentation, the `vm-health` rules, the drafted
audit policies and [docs/rbac.yaml](docs/rbac.yaml).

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

Copyright © 2027 Zyvor AI Labs Private Limited · [zyvor.dev](https://zyvor.dev)
