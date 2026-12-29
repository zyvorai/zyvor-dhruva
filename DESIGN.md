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

Git fetch at a commit, rendering, planning with redaction and a digest, the
apply engine, health rules, a Kubernetes adapter and the deploy Job manifest.

## Not built, in order

1. One flow joining the parts, where apply refuses a plan whose digest was not
   approved. The digest should also cover live object versions.
2. Delete with the UID the decision was made on, and errors that tell a conflict
   from a refusal.
3. A lock that holds across Jobs, and durable history that protects Secrets.
4. A command line tool and the Job image.
5. Product integration.

## Disks

Deleting a VirtualMachine also deletes disks made from its templates, so prune
keeps VMs, volumes, namespaces and CRDs unless the object says `allow`.

## What competing with Argo CD takes

None of these exist yet as a product.

| Stage | Needed |
|---|---|
| 1. Usable | A command line tool (diff, sync, status, history, rollback) and an install manifest |
| 2. Continuous | Watching Git, webhooks, opt-in auto-sync and self-heal that only start Jobs |
| 3. Teams | Projects with allowed repositories, clusters, namespaces and kinds; sign-in; audit |
| 4. Scale | Many clusters, generating applications from a template, metrics and notifications |
| 5. Parity | A web UI, Helm, sync hooks, health rules for custom resources, moving over from Argo CD |
