# Architecture

## Goal

A standalone GitOps tool that competes with Argo CD, for any Kubernetes cluster.
The core is a library, so products such as Zorvia and Zyrion can embed it.

## Flow

1. Resolve the branch or tag to a commit, once.
2. Render plain YAML or Kustomize from that commit.
3. Read the live objects and the last applied set.
4. Show a preview. The approval covers that exact commit and plan.
5. A Kubernetes Job applies it with server-side apply, one Job per deployment.
6. Wait until every object is observed and healthy, or report its error.
7. Record the applied set.

## Where things live

| Library | Product |
|---|---|
| Pinning, render, diff, prune, apply, health, result types | Sign-in, tenancy, audit, storage, UI, Job image |

The product passes its parts in through traits.

## Built

Git fetch at a commit, rendering, planning with redaction and a digest, one flow
that applies only the approved plan, risk flags with a named confirmation for
data loss, deletion limited to the previewed objects by UID, a lock per
application, the apply engine, health rules, status, rollback, removal,
explanations from recorded and cluster evidence, a read-only MCP server, a
Kubernetes
adapter, a command line tool and the deploy Job manifest.

## Not built, in order

1. Errors that tell a conflict from a refusal.
2. The Job image and running the apply inside the cluster.
3. Product integration.

## Rollback and removal

Neither is a shortcut: each is a preview and an approval by digest. A rollback
renders an earlier applied commit again, since no manifests of earlier runs are
kept, and refuses one that renders differently. A removal works from the
history alone, deletes by the UID it previewed and never deletes a namespace or
definition.

## Disks

Deleting a VirtualMachine also deletes disks made from its templates, so prune
keeps VMs, volumes, namespaces and CRDs unless the object says `allow`.

## What competing with Argo CD takes

The command line tool of stage 1 exists; its install manifest does not. Nothing
from stages 2 to 5 exists.

| Stage | Needed |
|---|---|
| 1. Usable | A command line tool (diff, sync, status, history, rollback) and an install manifest |
| 2. Continuous | Watching Git, webhooks, opt-in auto-sync and self-heal that only start Jobs |
| 3. Teams | Projects with allowed repositories, clusters, namespaces and kinds; sign-in; audit |
| 4. Scale | Many clusters, generating applications from a template, metrics and notifications |
| 5. Parity | A web UI, Helm, sync hooks, health rules for custom resources, moving over from Argo CD |

## Rules for AI features

Nothing calls a model. Anything that gives one context or takes advice from one
follows these rules: the model gets redacted, size-limited data labelled
untrusted; it has no cluster or Git write credential and cannot approve; output
is text, a typed request from a fixed set or a patch for review, never a
command; redaction fails closed; and the core works with no model at all.

## Modules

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
| `depmap` | What depends on what, from owner and object references (`dhruva map`) |
