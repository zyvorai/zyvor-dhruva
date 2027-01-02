# Changelog

## Unreleased

- `dhruva controller`: watches each application's ref, plans new commits and
  waits for approval, then applies in one Job. Auto-sync is opt-in per
  application, off by default, applies commits nobody approved, and holds any
  plan with a risk, deletion, drift or ownership question, or one that changes
  what something can access: a service account, token mounting, Secret or
  credential reference, `csi` volume or `ServiceAccount` object, in new and
  existing objects of any kind. A new image or command is not held, nor is
  access given by a field whose name does not say so. **Not yet tried on a real
  cluster.**
- Web console: named approvers, each with their own token, can approve what the
  controller holds. Off unless `--approvers-file` is given. Only approvers are
  sent the plan digest.
- A `Dockerfile` (not yet built; no image is published), install manifests
  `docs/controller-install.yaml` and `docs/console-rbac-approve.yaml` (not yet
  applied to a cluster).
- `apply --approved-by` and the history record who approved; `auto-sync` is
  recorded as such. History written before is read as before.
- The deploy Job mounts the digest key and Git credentials from Secrets, escapes
  `$` in its arguments and is removed 7 days after it ends. `DeployJob` has a new
  field, `secrets`, `Summary` has `approved_by`, and `console::serve` takes
  `approvers` and calls its handler with a `Call`.
- `explain plan` and `explain apply`: with `--ai` and `--model-command`, a
  model also explains the evidence, citing it. It gets no values or cluster
  messages and decides nothing; `--ai-record` keeps what was sent and answered.
- `summarize --ai`: optionally, a model's summary and further warnings about
  downtime, data loss or privilege, through a program you choose. It is sent no
  values, and it changes nothing the rules say. Example programs for Ollama and
  the Anthropic API are in `examples/model/`.
- `dhruva ask`: a model turns a question into one of a few read-only queries,
  which runs with your credentials and prints what was read. The model is sent
  the question and application names only, and cannot change anything.
- `rollback-advice`: which commit to roll back to, and what a rollback will not
  revert or cannot be told. Reads only; `--ai` adds a model's note.
- `dhruva lint`: checks the KubeVirt machines and cloud-init data of one
  commit for passwords and keys, SSH password login, containerDisks, missing
  sizes and contradicting run settings, without showing what it found.
- `vm-migratable`: whether a KubeVirt VM can live migrate and why not, or that
  it is uncertain. `explain migration`: why a migration failed. Both only read.
- `data-loss`: the disks, claims and snapshots a plan would destroy or orphan,
  from the cluster's owner references and reclaim and deletion policies.
- Fixed: private `https://` repositories could not be read from the command
  line. Set `ZYVOR_DHRUVA_GIT_USERNAME`, `ZYVOR_DHRUVA_GIT_TOKEN` and
  `ZYVOR_DHRUVA_GIT_HOST`, the one host the token is sent to.
- `incident`: a Markdown draft of an incident report from the timeline, history,
  status and explanation. No model, and nothing is published.
- Console: a new sign-in page that says where the token comes from, icons,
  motion and a sign-out button. Fixed: `--help` showed the text for `mcp` under
  `console`.
- `dhruva console`: a read-only web console with applications, objects,
  history, plan, drift and explanations, in light and dark.
- The command is now `dhruva` (was `zyvor-dhruva`). The library, field manager,
  history and key file keep their names.
- Fixed: `ssh://` repositories always failed from the command line. Name the key
  and known hosts files in `ZYVOR_DHRUVA_SSH_KEY` and
  `ZYVOR_DHRUVA_SSH_KNOWN_HOSTS`.
- `import-vm`: a running VM as a manifest to commit to Git, refused when it
  would put a secret there.
- Output: control and invisible characters in text from a repository or a
  cluster are shown escaped, and suggested command arguments are quoted.
- `drift`: who changed what outside Git, and whether to adopt or revert it.
- `dhruva mcp`: a read-only Model Context Protocol server over standard
  input and output, with no tool that approves or changes anything.
- `advice`: context bundles that are labelled untrusted, size limited and
  scrubbed, and a tripwire for instruction-like text.
- `status`: the applied commit, the lock, a failed run and what differs.
- `rollback`: an earlier successful commit as a new plan, approved by digest.
- `remove`: delete an application's own objects, previewed, by UID. Namespaces
  and definitions are never deleted.
- `explain`: why a plan or the last apply looks as it does, from recorded and
  cluster evidence. No AI.
- The history also records what each applied commit rendered to. `Summary` has a
  `rendered` field, and there is a `removed` status and a `Container` keep
  reason.
- The `timeline` command: deployments beside Kubernetes events, correlated by
  time only. History now keeps when each deployment started and finished.
- `dhruva map`: a dependency and impact map from owner and object
  references in YAML or JSON files.
- `noise` suggests rules, with test cases, for fields that differ on every plan;
  `noise-check` runs them.
- `vm-health`: whether a VM is stopped on purpose or broken, and why it needs a
  restart. Read only.
- `compare`: differences between two environments' rendered manifests, sorted
  into likely accidental, unclear and likely intended. Reads Git only.
- `dhruva upgrade`: removed and deprecated Kubernetes APIs, and schema
  changes in `CustomResourceDefinition`s.
- `dhruva audit`: audits the manifests of one commit and drafts
  `ValidatingAdmissionPolicy` objects that only audit.
- `flow`: apply only the plan that was approved; the digest also covers the live
  object's UID and generation. History is kept in a Secret.
- The `dhruva` command: `plan`, `apply` and `history`.
- `dhruva summarize`: the plan in plain words, worked out by fixed rules,
  always followed by the exact changes and every deletion.
- Application names that could share one history are refused.
- A Lease locks an application while it is applied, across machines.
- The RBAC example grants the Secret access that history needs.

- Pinned revisions, three-way diff, safe pruning and health checks.
- Secure Git fetching, plain YAML and Kustomize rendering, set planning with a
  redacted preview and digest, the apply engine, the `kube` adapter and the
  deploy Job manifest.
- Health rules for StatefulSets, DaemonSets, Jobs and stopped VMs.
- Design document.
