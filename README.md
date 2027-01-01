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
zyvor-dhruva timeline --app shop

zyvor-dhruva vm-health --namespace shop db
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
- For an `ssh://` repository, set `ZYVOR_DHRUVA_SSH_KEY` and
  `ZYVOR_DHRUVA_SSH_KNOWN_HOSTS` to the absolute paths of a private key without
  a passphrase and a known hosts file. No SSH agent or `~/.ssh/config` is used.
- An application name is up to 63 lowercase letters, digits and hyphens.
- A commit with no manifests is refused by `apply`. To delete an application,
  use `remove`.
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

`timeline` lists deployments beside the warning events of the application's
objects (`--all` for every event, `--json` for tools). It changes nothing and
needs `list` on `events` in those namespaces. An event shown with a deployment
began during it or within `--window` seconds after: **correlation by time, not
cause**. Kubernetes keeps events only briefly, one hour by default.

## Importing a running VM

```sh
zyvor-dhruva import-vm db -n shop > vms/db.yaml
```

`import-vm` reads a KubeVirt `VirtualMachine` and prints it without what the
server and deployment tools wrote on it. It changes nothing in the cluster.
Read the file before you commit it. It is refused, not written, when:

- a controller owns the VM;
- a label, annotation or cloud-init field looks like a credential, or the data
  is base64 and cannot be checked;
- cloud-init data is written inline (`--allow-inline-user-data` accepts it);
- a field holds characters that cannot be seen.

The check for credentials is by shape, so it cannot be complete.

## After an apply

```sh
zyvor-dhruva status  --app shop
zyvor-dhruva rollback --app shop --repo https://github.com/you/repo --path deploy
zyvor-dhruva remove  --app shop
zyvor-dhruva explain apply --app shop
zyvor-dhruva explain plan --app shop --repo https://github.com/you/repo --path deploy
```

`status` and `explain` only read. Give them the same `--state-namespace` as
`apply`.

**`status`** shows the commit last applied, the latest run and its error, who
holds the lock, and each tracked object: in sync, differs (field names only),
missing, or no longer marked as this application's. It compares the cluster with
what was recorded, not with Git; `plan` does that. After a failed apply the
record includes what that run tried to apply.

**`rollback`** goes back to a commit that the history shows as successfully
applied: the previous one, or `--commit`. It is a new plan against the cluster
as it is now, with the same risks and data-loss flags, and needs `--approve`
with its digest (and `--commit`). Pass the same `--path`, `--namespace` and
kustomize binary as before: a commit that renders differently from what was
applied is refused. The history keeps 20 runs.

It does **not** revert data in volumes, disks and databases, anything outside
the manifests (made by hand, by controllers or by Jobs), objects kept by their
prune rule, or fields Git does not set.

**`remove`** previews and, with `--approve`, deletes the objects the history
tracks for an application. Git is not read.

- Only objects still marked as this application's are deleted, only those
  listed, and by UID: one replaced after the preview is left alone.
- The prune rules apply: disks, volumes, VMs and claims stay unless their
  `dhruva.zyvor.dev/prune` annotation says `allow`, and then each is named with
  `--accept-data-loss`.
- Namespaces and definitions are never deleted, as that would delete objects
  that are not the application's. Delete them by hand after looking inside.
- Success means the cluster accepted each deletion. Finalizers may still run.
- What stays remains tracked, so it can be removed later.

**`explain`** quotes evidence, with no AI: what the tool recorded, and the
cluster's conditions, events, pod states and field managers. For a plan it says
whether a field changed in Git or outside it, and who else set it. Known Secret
values are replaced, but messages are written by programs in the cluster and may
hold other sensitive text. A refusal before anything ran, such as a wrong
digest, is not recorded.

## For agents: an MCP server

`zyvor-dhruva mcp` serves the [Model Context Protocol](https://modelcontextprotocol.io)
so that an assistant can read your deployments. It calls no model.

```json
{"apps": [{"app": "shop", "repo": "https://github.com/you/repo", "path": "deploy"}]}
```

```sh
zyvor-dhruva mcp --config /absolute/path/apps.json
```

Each application takes `app`, `repo`, `ref`, `path`, `namespace`,
`allowNamespace`, `allowKind`, `allowClusterKind`, `stateNamespace` and
`kustomize`. Tools: `list_apps`, `app_status`, `app_history`, `plan`,
`explain_plan` and `explain_apply`.

**Who the caller is.** The protocol runs over standard input and output; there
is no network listener. Whoever starts the process is the caller, and it reads
the cluster with that person's kubeconfig. Give it one that can only read what
these applications need; reading history means reading its Secret. Like the
other commands it passes Git no credentials, so the repository must be readable
without them.

**What it cannot do.** There is no tool to approve, apply, roll back or remove,
the code holds the cluster read-only, it never reads the digest key and it shows
no digest. A person runs `plan` to get one. An agent that can also run shell
commands as you is not limited by any of this.

**What leaves.** Each answer is labelled untrusted, limited in size and says if
something was left out. It has names, field paths, actions, risks and the
cluster's reason codes, never values of manifests or live objects. Each call is
logged to standard error. Whatever the assistant's model receives goes wherever
that model runs.

`--cluster-messages` adds the free text of errors, conditions and events. It is
off by default because such text can hold secrets the tool does not know. With
it, known Secret values are replaced and text that looks like a credential is
withheld, which cannot catch every secret.

Text that reads like an instruction to a model, or holds invisible characters,
is flagged. The flag is advice; it is not what keeps a model harmless.

## Compare two environments

```sh
zyvor-dhruva compare --repo https://github.com/you/repo --path overlays/staging \
  --to-path overlays/prod --kustomize /path/to/kustomize
```

Lists the differences between two rendered environments as likely accidental,
unclear or likely intended, each with its reason. Use `--to-ref` for a branch per
environment, `--env` and `--to-env` if an environment calls itself something
other than its directory or branch, and `--json` for a program.

It reads Git only, never a cluster. The verdicts come from fixed rules and can be
wrong. Secret values are never shown, and other values only for a few fields such
as replicas, sizes, ports and images.

## Audit a repository

```sh
zyvor-dhruva audit --repo https://github.com/you/repo --ref main --path deploy
zyvor-dhruva audit --repo https://github.com/you/repo --path deploy --policies > audit.yaml
```

`audit` reads one commit and needs no cluster. It reports risky pod settings,
credentials written in Git, wide RBAC and data that may be pruned, by name and
never by value. A report with no findings is not proof that a repository is safe,
and credentials are recognised only by the name of their key.

`--policies` drafts `ValidatingAdmissionPolicy` objects (Kubernetes 1.30 or
later) for the namespaces where the repository runs workloads. They only audit
and cannot refuse a request. Results are in the API server's audit log, if one is
configured, and in its admission metrics. Review a draft and commit it yourself;
`apply` accepts it only with `--allow-cluster-kind` for both kinds. Give each
repository its own `--policy-prefix`. The drafts have not yet been tried on a
real cluster.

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

## Fields that differ on every plan

```sh
zyvor-dhruva noise --app shop --repo https://github.com/you/repo --path deploy --out noise-rules
zyvor-dhruva noise-check noise-rules/*.json
```

`noise` looks for fields that the last successful deployment set, that Git has
not changed since, and that still differ: `1000m` stored as `1`, or an empty
`env` or a `false` that the server drops. For each it says what to write in Git,
and `--out` writes a rule with test cases to review in a pull request. Other
differences are listed by path, since they may be edits by hand. It reads no
Secrets and changes nothing in the cluster. `plan` does not read rule files, so
only the change in Git removes the difference today.

## VM health

`vm-health` reads a VM, its instance and, for `RestartRequired`, the revision it
was started from. It says whether the VM is healthy, stopped or paused on
purpose, in transition, not ready or broken, and quotes the conditions behind
that. For a restart it names the changed fields, not their values. It uses fixed
rules, changes nothing, and exits with failure if a VM needs attention. It needs
`get` on `virtualmachines`, `virtualmachineinstances` and, for the changed
fields, `controllerrevisions` (group `apps`). The rules follow the KubeVirt 1.10
source and have not been tried on a real KubeVirt cluster.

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
| `audit` | Audits one commit and drafts audit-only policies |
| `source` | Resolves a branch or tag to a commit and fetches exactly that, treating the repository as hostile |
| `render` | Plain YAML or Kustomize, with remote bases, Helm and plugins refused; a policy for allowed kinds and namespaces |
| `plan` | Plans a whole set in waves, with a preview that leaves out Secret values and cloud-init data, and a digest |
| `diff`, `prune` | Three-way diff with drift; keeps anything that holds data unless it says otherwise |
| `flow` | Joins the parts and applies only the approved plan; status, rollback, removal and explanations |
| `engine` | Dry run, apply by wave, wait for health, prune only after success, history and rollback |
| `advice`, `mcp` | Redacted, limited, untrusted context for agents, and a read-only MCP server |

| `noise` | Suggests reviewable rules for fields that differ on every plan |

| `compare` | Differences between two environments, sorted into likely mistakes and likely intended |

| `upgrade` | Removed and deprecated APIs and `CustomResourceDefinition` changes |
| `health` | Success only once the cluster has processed the change |
| `vm_health` | Whether a KubeVirt VM is stopped on purpose or broken, and why it needs a restart |
| `kube` | A real cluster through the `kube` feature, with server-side apply |
| `job` | The manifest of the Job a deployment runs in |
| `timeline` | Deployments and Kubernetes events in order of time |

| `depmap` | What depends on what, from owner and object references (`zyvor-dhruva map`) |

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
[docs/rbac.yaml](docs/rbac.yaml) is an example of the permissions a Job needs,
and of what `explain` reads besides.

## Security, contributing, licence

See [SECURITY.md](SECURITY.md) and [CONTRIBUTING.md](CONTRIBUTING.md).

The source is visible but **not open source**. It is under the
[Zyvor Production Licence v2.0](LICENSE): a paid Order is required before the
first copy, build or use.
