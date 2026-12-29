# Design

## Goal

One library that deploys a Git commit to a cluster, used by Zorvia and Zyrion.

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

Revision parsing, three-way diff, prune decisions and health rules. No I/O.

## Not built, in order

1. Object identity, apply order, and a plan over a whole set of objects.
2. Redaction: a preview must never show Secret data or cloud-init user data.
3. Git fetch at a commit: URL scheme allowlist, no option injection, timeout,
   no symlinks leading out of the checkout.
4. Kustomize rendering with remote bases, plugins and Helm refused.
5. Apply with dry run, ownership check and stored last applied set.
6. The Job, a lock per application, and history.
7. Product integration.

## Disks

Deleting a VirtualMachine also deletes disks made from its templates, so prune
keeps VMs, volumes, namespaces and CRDs unless the object says `allow`.
