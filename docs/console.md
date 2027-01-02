# Web console

A page that shows each application's commit, objects and history, the plan for
the branch, drift and explanations. By default it **only reads**. With
[approvers](#approve-from-the-console) named, they can also approve what the
[controller](guide.md#the-controller) holds. It never applies, and nothing can be
removed or rolled back from it.

```sh
dhruva console --config apps.json
# console: http://127.0.0.1:8090/
```

`apps.json` is the same file [`dhruva mcp`](guide.md#for-agents-an-mcp-server)
takes. A sample is in [examples/demo](../examples/demo/apps.json).

## Open it to others

An address other than loopback needs an access token of at least 32 characters
and TLS:

```sh
openssl rand -hex 32 > token && chmod 600 token
openssl req -x509 -newkey rsa:2048 -nodes -days 90 -subj /CN=dhruva \
  -addext "subjectAltName=IP:203.0.113.10" -keyout tls.key -out tls.crt
dhruva console --config apps.json --listen 0.0.0.0:8443 \
  --token-file token --tls-cert tls.crt --tls-key tls.key
```

Everyone with this token sees the same things and can approve nothing. A
self-signed certificate makes the browser warn.

Run it with a kubeconfig that can only read. Create a service account, then let
it read each application namespace:

```sh
kubectl apply -f docs/console-rbac.yaml
kubectl apply -n shop -f docs/console-rbac-namespace.yaml
```

The files: [console-rbac.yaml](console-rbac.yaml),
[console-rbac-namespace.yaml](console-rbac-namespace.yaml).

## Signing in

There are no passwords: the access token is the content of the
`--token-file` file. Whoever runs the console reads it with `cat token` and
passes it to those who may look. The sign-in page says the same.

- **Replace it** by writing a new token to the file and restarting the console.
  Everyone signed in has to sign in again.
- **Running under systemd or in a container**, the file is wherever the unit or
  manifest points `--token-file`; `ZYVOR_DHRUVA_CONSOLE_TOKEN_FILE` also names it.
- **"That token was not accepted"** means it differs from the file the console
  read when it started. Check for a partial copy, or restart after editing.

## Approve from the console

Off unless you ask. Tried against unit tests and a fake API server only, **not on
a real cluster**.

Each approver makes their own token and gives you only its hash:

```sh
openssl rand -hex 32 > alice.token && chmod 600 alice.token
printf %s "$(cat alice.token)" | shasum -a 256    # sha256sum on Linux
```

```json
{"approvers": [{"name": "alice", "tokenSha256": "<the 64 hex characters>"}]}
```

```sh
dhruva console --config apps.json \
  --approvers-file approvers.json \
  --approval-key-file approval.key \
  --controller-namespace zyvor-dhruva
```

`approval.key` is the key the controller has
([controller-install.yaml](controller-install.yaml) shows how it is made). The
**Approve** tab shows the plan the controller holds. An approver pastes their
token there, reads the plan and approves it. For each object whose data is at
risk they type its name.

- **Only an approver token approves.** The view token never does, and neither
  does being on the same machine: loopback without a view token is open for
  reading, not for approving. An approver token also lets its holder read.
- Off loopback, TLS and a view token are required as before. The token travels
  in a header, never in a cookie or URL; the one `POST` takes JSON of at most
  16 KiB. Tokens are compared in constant time.
- **An approval is bound to what was shown**: the commit and plan digest go
  back with it. The console refuses another plan than the one waiting, and the
  controller plans again and refuses one that has changed, or an approval older
  than 15 minutes. It then appears as a note on the tab.
- **History** records the approver's name, or `auto-sync`.
- A plan that needs `--adopt`, or has no objects, cannot be approved here. A
  change that conflicts with another field manager fails in the Job; the console
  never forces it.
- To remove an approver, edit the file and restart the console. An approval
  they gave in the last 15 minutes may still be waiting for the controller.

### The digest in the browser

The read-only console never sent the digest and still does not send it to anyone
holding only the view token. An approver is sent it, with the plan it belongs to,
because the approval must name exactly what was on the screen, and so that it can
be compared with what the controller logs or `plan` prints. The digest is not a
credential: it is an HMAC under a key the browser does not have, and using it on
the command line needs the cluster rights and that key anyway. The console does
not hold the digest key; it shows the digest the controller computed.

### What it may do in the cluster

Apply [console-rbac-approve.yaml](console-rbac-approve.yaml) as well. It adds
`get` on the controller's two ConfigMaps of each application and `update` on one
of them, the inbox, by name. No `create`, no Jobs, no workloads. The controller
creates the inbox. Both ConfigMaps are sealed with the approval key, so editing
them by other means approves nothing; it can still hide a plan or block
approving. **Whoever holds the approval key can approve anything the controller
is waiting on**, and so can someone who takes over the console process.

Do not apply `console-rbac-namespace.yaml` in the controller's namespace: it
reads every Secret there.

## What it does not send

Values of manifests and live objects, Secrets, the digest key, the approval key,
and the free text of cluster messages and errors. Names, field paths, actions,
risks, field manager names, reason codes and approver names are sent. The plan
digest is sent only to an approver.
