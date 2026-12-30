# Design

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

None of these exist yet as a product. The command line tool of stage 1 exists;
its install manifest does not.

| Stage | Needed |
|---|---|
| 1. Usable | A command line tool (diff, sync, status, history, rollback) and an install manifest |
| 2. Continuous | Watching Git, webhooks, opt-in auto-sync and self-heal that only start Jobs |
| 3. Teams | Projects with allowed repositories, clusters, namespaces and kinds; sign-in; audit |
| 4. Scale | Many clusters, generating applications from a template, metrics and notifications |
| 5. Parity | A web UI, Helm, sync hooks, health rules for custom resources, moving over from Argo CD |
