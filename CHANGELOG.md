# Changelog

## Unreleased

- `drift`: who changed what outside Git, and whether to adopt or revert it.
- The `timeline` command: deployments beside Kubernetes events, correlated by
  time only. History now keeps when each deployment started and finished.
- `flow`: apply only the plan that was approved; the digest also covers the live
  object's UID and generation. History is kept in a Secret.
- The `zyvor-dhruva` command: `plan`, `apply` and `history`.
- Application names that could share one history are refused.
- A Lease locks an application while it is applied, across machines.
- The RBAC example grants the Secret access that history needs.

- Pinned revisions, three-way diff, safe pruning and health checks.
- Secure Git fetching, plain YAML and Kustomize rendering, set planning with a
  redacted preview and digest, the apply engine, the `kube` adapter and the
  deploy Job manifest.
- Health rules for StatefulSets, DaemonSets, Jobs and stopped VMs.
- Design document and AI roadmap.
