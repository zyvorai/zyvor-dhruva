# Dhruva guide

Every command, what it reads and what it refuses. Start with the
[README](../README.md).

## Plan and apply

```sh
cargo install --path . --features cli

dhruva plan  --app shop --repo https://github.com/you/repo --ref main --path deploy
dhruva apply --app shop --repo https://github.com/you/repo --path deploy \
  --commit <commit from the plan> --approve <digest from the plan>
dhruva history --app shop
dhruva timeline --app shop
dhruva incident --app shop

dhruva vm-health --namespace shop db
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
- For a private `https://` repository, set `ZYVOR_DHRUVA_GIT_USERNAME`,
  `ZYVOR_DHRUVA_GIT_TOKEN` and `ZYVOR_DHRUVA_GIT_HOST` (such as `github.com`,
  or `host:port`). The token is sent only to that exact host, because one run,
  such as `compare --to-repo` or `mcp`, can read several repositories. It does
  reach every repository you name on that host, so use a read-only token with
  the narrowest scope. There is no token option: other users of the machine can
  list arguments. Redirects are not followed, so use the repository's final URL.
- An application name is up to 63 lowercase letters, digits and hyphens.
- A commit with no manifests is refused by `apply`. To delete an application,
  use `remove`.
- While an apply runs it holds a Lease, so a second apply of the same
  application is refused. If a run was killed, add `--resume`, only once you
  know it is dead. The lock covers runs that share a `--state-namespace`.

## The controller

`dhruva controller` watches each application's branch or tag, plans every new
commit and **waits for approval**. It applies nothing itself: for an approval it
creates one Job, which runs `dhruva apply --commit ... --approve ...`, plans
again, refuses a different plan and takes the application's lock.

> Not tried on a real cluster. The [Dockerfile](../Dockerfile) has not been
> built and no image is published.

```sh
docker build -t <registry>/zyvor-dhruva:dev .     # then push it
# make the keys, edit the manifest: the steps are at its top
kubectl apply -f docs/controller-install.yaml
```

```sh
dhruva controller --config apps.json --image <registry>/zyvor-dhruva:dev \
  --key-file digest.key --approval-key-file approval.key
```

`apps.json` is the file `mcp` and `console` take. Each application may also set:

| Key | Default | Means |
|---|---|---|
| `autoSync` | `false` | Apply safe new commits **that nobody approved** |
| `serviceAccount` | `dhruva-deploy-<app>` | The deploy Job's account |
| `timeout` | 300 | Seconds for each wave to become healthy |

Approve in the [console](console.md#approve-from-the-console). There is no
command that approves a held commit; `plan` and `apply` from your own machine
still work, with the same digest key and state namespace.

### Auto-sync

**With `"autoSync": true`, whoever can move the ref deploys to your cluster.
Nobody reviews the plan.** Protect the branch, and leave it off if that is not
what you want.

It is decided once, when a commit is first seen. The commit is held for a person
instead when the plan has:

- any risk: data loss, downtime, added privileges or a deletion;
- any object that left Git and would be deleted or no longer tracked;
- a change made outside Git, an object never deployed by this application, one
  that needs a restart, or one another application owns;
- a change to [what something can access](#what-counts-as-a-change-of-access),
  in an existing object or a new one;
- no objects at all.

It is also held when the history already has a run of that commit, so a rollback
is not undone, and while an earlier run is unfinished. A held commit stays held.
A failed auto-sync is not retried. Auto-sync does not correct drift: only a new
commit starts anything. The history keeps 20 runs: a ref moved back to a commit
older than that counts as new.

#### What counts as a change of access

Every object except a ConfigMap or Secret is searched, whatever its kind: pod
templates of Deployments, StatefulSets, DaemonSets, Jobs and CronJobs, Pods,
virtual machines and custom resources. It is held when, compared with the live
object and the last applied one, it changes:

- any field whose name contains `secret`, `serviceaccount` or `credential`, such
  as `serviceAccountName`, `serviceAccount`, `automountServiceAccountToken`,
  Secret volumes and projected sources (service account tokens included),
  `env` and `envFrom` references, `imagePullSecrets`, cloud-init and sysprep
  Secret references, `accessCredentials`, and annotations with such a name;
- a `csi` or `flexVolume` volume;
- which container or disk is given a volume that holds any of these, or where;
- a `ServiceAccount` object, in any way.

Removing one counts too, as leaving out `items` or
`automountServiceAccountToken: false` gives more. For a new object, naming any
of these counts.

**Not held, so auto-sync applies it:**

- a new image, command, arguments or environment value: new code runs with all
  the access the workload already has;
- the contents of a Secret or ConfigMap kept in Git, under an unchanged name;
- a new workload or container that names none of the above, which by default
  still gets the token of the namespace's `default` service account;
- access granted by a field or annotation whose name says none of it, such as a
  cloud IAM role annotation on a pod template, a claim or ConfigMap that holds
  credentials, or a password written inline;
- who may reach the workload: Services, Ingresses and network policies.

The risk and access rules work from the objects alone, so nothing held is not
proof that a change is safe. The `data-loss` review is not run.

### Restarts and failures

The controller keeps its state in ConfigMaps and writes that it will start a Job
before it does. After a restart it follows that Job and never creates it again.
If the Job is gone (they are removed after 7 days) and the history does not show
success, the state is **unknown** and the commit waits for a person. A failed
apply waits for a new approval. An unfinished run blocks the application until
someone resumes it from the command line.

Controller messages go to its log and may quote the cluster or repository; the
console is sent none of them.

### Permissions and keys

[controller-install.yaml](controller-install.yaml): in an application's
namespace the controller only has `get`; in its own it keeps two ConfigMaps for
each application, reads the history Secret and creates Jobs. The right to create
Jobs there is in effect the right to deploy, and to use any Secret of that
namespace, so keep the namespace for dhruva alone. The Job's arguments hold the
commit, digest and approver's name, which anyone who can read Jobs sees;
credentials and keys are mounted from Secrets.

The controller and the Jobs must use the same image and digest key, and each
application's `stateNamespace` needs the history and lock roles. Private
repositories: `--git-https-secret` or `--git-ssh-secret` for the Jobs, and the
[same variables](#plan-and-apply) in the controller's own environment. The image
has no kustomize; add one at the path the configuration names.

## A model's note on drift, doctor and incident

`drift`, `doctor` and `incident` need no model. Add `--ai` and a model command
to have one add a note below what they always say:

```sh
dhruva drift    --app shop --repo <url> --ai --model-command /usr/local/bin/ask-model
dhruva doctor   --app shop --ai --model-command /usr/local/bin/ask-model
dhruva incident --app shop --ai --model-command /usr/local/bin/ask-model --out incident.md
```

- **`drift`** sends changed object names, field paths, who wrote them, the
  suggestions and their reasons. No values, and nothing inside a Secret.
- **`doctor`** sends the findings and the messages the cluster reported.
- **`incident`** sends deployments and events with their messages. The answer is
  added as a last section of questions, fenced so that it is not read as
  Markdown. Remove it before you publish.

Text that looks like a credential is withheld, which cannot recognise every
secret, and names can be sensitive. The note **may be wrong**. It changes no
suggestion, severity or exit code, and a model that fails leaves the report as
it is. `--ai` cannot be combined with `--json`.

## A model's explanation

`explain plan` and `explain apply` need no model. If you want one to explain the
same evidence as well, name a program that asks it and add `--ai`:

```sh
dhruva explain apply --app shop --ai --model-command /usr/local/bin/ask-model \
  --ai-record explain.json
```

The usual output comes first. Then `dhruva` says on standard error that it is
sending data and to which program, and prints the numbered evidence followed by
the answer, each of its lines marked with `|`. The model is told to cite those
numbers and to say "unknown" when the evidence does not settle something.
Check what it says against them: **it may be wrong**. Its answer changes
nothing, approves nothing and does not affect the exit code, and a model that
fails only leaves a note. A citation of a number that exists does not prove
that the item supports the statement.

The program gets one JSON request, `{"instructions", "context"}`, on standard
input and writes its answer on standard output, so any model will do, a local one
included. It must be an absolute path, given with `--model-command` or
`ZYVOR_DHRUVA_MODEL_COMMAND`. Without `--ai` it is not run. It is ended after two
minutes and only the first 16 KiB of its answer are read. Its environment holds
only `PATH`, `HOME` and variables starting `ZYVOR_DHRUVA_MODEL_`, but it runs as
you and can read your files.

The context holds object names, field paths, who else set a field, what `dhruva`
recorded and, for `apply`, the cluster's condition, container and event reason
codes. It holds no manifest value, nothing from inside a Secret and no message
text from the cluster, so the model knows less than the output above it. It is
limited to 24 KiB, and text that looks like a credential is withheld, which
cannot recognise every secret. Names can themselves be sensitive.

`--ai-record FILE` writes the program, the exact request and the answer (as
read, without surrounding blank space), or why there was none, to a new file
that only you can read. An existing file is never overwritten, and then nothing
is sent.

## A model's second look

```sh
export ZYVOR_DHRUVA_MODEL_COMMAND=/absolute/path/to/your/program
dhruva summarize --ai --app shop --repo https://github.com/you/repo --path deploy
```

`summarize` first prints what it always does. With `--ai` it then asks a model,
through the program given by `--model-command` or
`ZYVOR_DHRUVA_MODEL_COMMAND`, for a plain summary and further warnings about
downtime, data loss or privilege. Without `--ai`, nothing is sent. Example
programs for Ollama and the Anthropic API are in
[`examples/model/`](../examples/model/README.md).

- **Sent:** object names, field paths, actions, and the risks the rules found,
  with their reasons (which name containers, disks and capabilities). Redacted
  and limited to 24 KiB. No values, no manifests, nothing inside a Secret, no
  cloud-init data and not the plan digest. Names can still say something about
  your systems. A new object is sent by name only.
- **The rules are the floor.** The tool's own changes and risks are shown in
  full. The model's text is shown below them, marked as from a model and
  possibly wrong, and can remove or lower none of them. Sentences that call
  something safe are left out; that filter knows only common wording.
- **Nothing depends on the answer:** not the digest, the exit code or `apply`.
  If the program fails, the plan is still shown and the command still succeeds.
  A missing or relative `--model-command` with `--ai` is an error.

The program runs as you and can read your files, so choose it as you would any
program. It gets `PATH`, `HOME` and variables starting `ZYVOR_DHRUVA_MODEL_`.

## Drift triage

```sh
dhruva drift --app shop --repo https://github.com/you/repo --path deploy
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

## Incident report draft

```sh
dhruva incident --app shop --out incident.md   # or to standard output
```

`incident` puts the timeline, deployment history, current status and the
evidence of `explain apply` into one Markdown draft, by fixed rules and without
a model. It leaves impact, root cause and follow-up actions for you to write, and
labels events beside a deployment as **correlation, not cause**. It changes
nothing in the cluster and publishes nothing; `--out` creates a new file that
only you can read, and never overwrites one. `--window` and `--all` work as for
`timeline`. It needs what `status`, `explain` and `timeline` need, and says in
the draft what it could not read.

Text from Git and the cluster is quoted as code, so it cannot add Markdown or
HTML, and text that looks like a credential is withheld. That cannot recognise
every secret, and the draft holds object names and cluster messages: read it
before you share it.

## Importing a running VM

```sh
dhruva import-vm db -n shop > vms/db.yaml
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
dhruva status  --app shop
dhruva rollback --app shop --repo https://github.com/you/repo --path deploy
dhruva remove  --app shop
dhruva explain apply --app shop
dhruva explain plan --app shop --repo https://github.com/you/repo --path deploy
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

### Rollback advice

```sh
dhruva rollback-advice --app shop --repo https://github.com/you/repo --path deploy
```

Takes the options of `rollback` (without `--approve`) and changes nothing. It
advises the last successful run of another commit before the current one, or
looks at `--commit`, and lists what that rollback:

- would put data at risk;
- is expected to have refused, such as a change to a well-known immutable field;
- will **not** revert: data in volumes and disks, claims that were deleted and
  would be made anew, what Jobs did, objects that are kept rather than pruned;
- cannot be told about: **uncertain**, such as `CustomResourceDefinition` schema
  changes, drift, and whether a database was migrated.

It uses the history, the rollback plan and the objects in the cluster, with
fixed rules and no model. It needs no key file, and gives no digest: run the
`rollback` command it names to see the plan. A short list is not proof that a
rollback is safe.

With `--ai`, the findings are then sent to a program you choose with
`--model-command /absolute/path` or `ZYVOR_DHRUVA_MODEL_COMMAND`, and its
plain-language note is printed after them, marked as from a model and possibly
wrong. The program is sent object names, field paths and commit IDs, no values
or digests, as one JSON request on standard input; it writes its answer on
standard output. It gets only `PATH`, `HOME` and variables starting
`ZYVOR_DHRUVA_MODEL_`, but it runs as you. Without `--ai` nothing is sent.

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

`dhruva mcp` serves the [Model Context Protocol](https://modelcontextprotocol.io)
so that an assistant can read your deployments. It calls no model.

```json
{"apps": [{"app": "shop", "repo": "https://github.com/you/repo", "path": "deploy"}]}
```

```sh
dhruva mcp --config /absolute/path/apps.json
```

Each application takes `app`, `repo`, `ref`, `path`, `namespace`,
`allowNamespace`, `allowKind`, `allowClusterKind`, `stateNamespace` and
`kustomize`. Tools: `list_apps`, `app_status`, `app_history`, `plan`,
`explain_plan` and `explain_apply`.

**Who the caller is.** The protocol runs over standard input and output; there
is no network listener. Whoever starts the process is the caller, and it reads
the cluster with that person's kubeconfig. Give it one that can only read what
these applications need; reading history means reading its Secret. Like the
other commands it takes SSH and HTTPS credentials from the environment
variables above.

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

## Ask in words

```sh
dhruva ask "which apps have drifted?" --config apps.json \
  --model-command /absolute/path/ask-model
```

`--config` is the file `mcp` and `console` take. The model program can also be
named in `ZYVOR_DHRUVA_MODEL_COMMAND`. It reads one JSON object,
`{"instructions": ..., "context": ...}`, on standard input and writes its reply
on standard output; any model will do, a local one included.

The model only chooses one of these queries:

| Query | Prints |
|---|---|
| `list_apps` with `all`, `drifted`, `unwell` or `failed` | Applications in that state |
| `app_status` | What is applied and which objects differ |
| `app_history` | Deployments, the latest first |
| `app_drift` | As `dhruva drift` on the configured branch |
| `explain_app` | As `dhruva explain apply` |

The chosen query is printed first, so check that it is what you meant, then
what was read from the cluster and Git. Nothing the model wrote is shown other
than that query. `--show-query` stops after it and reads no cluster. In
`list_apps`, drifted means the cluster no longer matches what was last applied;
Git is not read for it, so a newer commit does not count.

**What leaves.** The question, the application names and the list of queries,
never anything from the cluster or Git. A line on standard error says so each
time. A question over 400 characters, or one that looks as if it holds a
credential, is not sent, which cannot catch every secret.

**What it cannot do.** The reply must be exactly one of the queries above, about
a configured application, or it is refused and nothing is run. None of them
approves, applies or changes anything, and the cluster is held read-only. The
model program itself gets no credential variables, but it runs as you and can
read your files, so choose it as you would any program.

## Compare two environments

```sh
dhruva compare --repo https://github.com/you/repo --path overlays/staging \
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
dhruva audit --repo https://github.com/you/repo --ref main --path deploy
dhruva audit --repo https://github.com/you/repo --path deploy --policies > audit.yaml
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

## Lint virtual machines

```sh
dhruva lint --repo https://github.com/you/repo --ref main --path deploy
```

`lint` reads one commit the way `audit` does, with no cluster and no model, and
checks KubeVirt machines and their cloud-init data. It changes nothing, and
exits with failure if it finds anything. `--json` is for a program.

| Rule | Finds |
|---|---|
| `cloud-init-password` | A password or password hash |
| `cloud-init-credential` | A token or other credential |
| `private-key` | A private key |
| `ssh-password-auth` | SSH login with a password turned on |
| `cloud-init-ignored` | User data with no header that cloud-init reads |
| `cloud-init-unreadable` | Data that cannot be checked: compressed, bad base64 or bad YAML |
| `run-conflict` | Both `running` and `runStrategy` |
| `run-strategy` | A `runStrategy` that does not exist |
| `no-memory`, `no-cpu` | No size and no instance type |
| `ephemeral-disk` | A VM disk that is a `containerDisk`, so its writes are lost |

Cloud-init data is read where it is written inline and from Secrets in the same
commit, not from Secrets made elsewhere. Findings name objects, volumes and
fields, never what was found. Credentials are recognised by key names and
shapes, so some are missed and some findings are false. `audit` separately
reports inline cloud-init data and Secrets in Git.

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

## Data-loss review

```sh
dhruva data-loss --app shop --repo https://github.com/you/repo --path deploy
```

Takes the same options as `plan` and follows the plan's deletions and changes
through the cluster. Each disk, claim or snapshot concerned is listed as:

- **lost**: it is destroyed;
- **orphaned**: it stays, but what used or described it does not;
- **unknown**: it could not be told.

It uses `ownerReferences`, `dataVolumeTemplates`, StatefulSet claim templates
and retention policy, each volume's reclaim policy and each snapshot's deletion
policy. Fixed rules, no model. It changes nothing, never suggests deleting data,
and exits with failure when something is lost or unknown or could not be read.

It needs `list` on `virtualmachines`, `datavolumes`,
`persistentvolumeclaims`, `volumesnapshots`, `virtualmachinesnapshots` and
`statefulsets` in the namespaces concerned, and `get` on `persistentvolumes` and
`volumesnapshotcontents`; see [rbac.yaml](rbac.yaml).

A report of nothing lost is not proof. It assumes pruning is on, reviews an
apply and not `remove`, and does not follow ownership through other kinds of
object, look inside a deleted definition, or know what a storage driver or
controller does on its own. On a real KubeVirt cluster only a detached disk has
been tried. `apply` does not use this review: it still asks only about what
`plan` flags.

## Fields that differ on every plan

```sh
dhruva noise --app shop --repo https://github.com/you/repo --path deploy --out noise-rules
dhruva noise-check noise-rules/*.json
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

## Live migration

```sh
dhruva vm-migratable db -n shop
dhruva explain migration db-migration-x7k2 -n shop
```

`vm-migratable` answers **can live migrate**, **cannot** or **uncertain**, with
the reasons. It reads KubeVirt's `LiveMigratable` condition, the access modes of
the volume claims, host devices and GPUs, and which other nodes are ready,
schedulable and match the node selector and taints. It exits with success only
when every VM can. A "can" is not a promise: free capacity, CPU compatibility,
networks and quotas are not checked. Affinity rules are not evaluated, so they
make the answer uncertain.

`explain migration` takes the name of a `VirtualMachineInstanceMigration` and
quotes its conditions, the recorded failure reason, its warning events and its
target pod. Events, target pods and old migrations do not stay long; when what
is left does not settle the cause, it says so.

Neither starts, cancels or changes a migration, and neither reads Secrets. They
need `get` on `virtualmachines`, `virtualmachineinstances`,
`virtualmachineinstancemigrations` and `persistentvolumeclaims`, and `list` on
`events`, `pods` and `nodes` (see [rbac.yaml](rbac.yaml)). Messages
quoted from the cluster are written by programs and may hold sensitive text.
The rules follow the KubeVirt 1.10 source. `vm-migratable` has been tried on a
one-node cluster only, and `explain migration` on no real migration.

## Before a Kubernetes upgrade

```sh
dhruva upgrade --app shop --repo https://github.com/you/repo --kube-version 1.34 \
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

## Modules

| Module | Does |
|---|---|
| `vm_migration` | Whether a KubeVirt VM can live migrate, and why a migration failed |
| `data_loss` | Disks, claims and snapshots a plan would destroy or orphan |
| `rollback_advice` | Which commit to roll back to, and what a rollback will not revert |
| `audit` | Audits one commit and drafts audit-only policies |
| `lint` | Checks KubeVirt machines and cloud-init data in one commit |
| `source` | Resolves a branch or tag to a commit and fetches exactly that, treating the repository as hostile |
| `render` | Plain YAML or Kustomize, with remote bases, Helm and plugins refused; a policy for allowed kinds and namespaces |
| `plan` | Plans a whole set in waves, with a preview that leaves out Secret values and cloud-init data, and a digest |
| `diff`, `prune` | Three-way diff with drift; keeps anything that holds data unless it says otherwise |
| `flow` | Joins the parts and applies only the approved plan; status, rollback, removal and explanations |
| `engine` | Dry run, apply by wave, wait for health, prune only after success, history and rollback |
| `advice`, `mcp` | Redacted, limited, untrusted context for agents, and a read-only MCP server |
| `model`, `ai_explain` | A model's explanation beside that of `explain`, only when asked for |

| `ask` | A question turned by a model into one of a few read-only queries |
| `noise` | Suggests reviewable rules for fields that differ on every plan |
| `compare` | Differences between two environments, sorted into likely mistakes and likely intended |
| `upgrade` | Removed and deprecated APIs and `CustomResourceDefinition` changes |
| `health` | Success only once the cluster has processed the change |
| `vm_health` | Whether a KubeVirt VM is stopped on purpose or broken, and why it needs a restart |
| `kube` | A real cluster through the `kube` feature, with server-side apply |
| `job` | The manifest of the Job a deployment runs in |
| `controller` | Plans new commits, holds them, and starts a Job for an approval |
| `approval` | Named approvers and sealed approval records |
| `timeline` | Deployments and Kubernetes events in order of time |
| `incident` | A Markdown draft of an incident report, for a person to finish and publish |
| `depmap` | What depends on what, from owner and object references (`dhruva map`) |
