# Changelog

## Unreleased

- `flow`: apply only the plan that was approved; the digest also covers the live
  object's UID and generation. History is kept in a Secret.
- The `zyvor-gitops` command: `plan`, `apply` and `history`.

- Pinned revisions, three-way diff, safe pruning and health checks.
- Secure Git fetching, plain YAML and Kustomize rendering, set planning with a
  redacted preview and digest, the apply engine, the `kube` adapter and the
  deploy Job manifest.
- Health rules for StatefulSets, DaemonSets, Jobs and stopped VMs.
- Design document and AI roadmap.
