# Web console

A page that shows each application's commit, objects and history, the plan for
the branch, drift and explanations. It **only reads**: nothing can be approved,
applied or removed from it.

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

Everyone with the token sees the same things: there are no users or roles. A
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

There are no user names or passwords: the access token is the content of the
`--token-file` file. Whoever runs the console reads it with `cat token` and
passes it to those who may look. The sign-in page says the same.

- **Replace it** by writing a new token to the file and restarting the console.
  Everyone signed in has to sign in again.
- **Running under systemd or in a container**, the file is wherever the unit or
  manifest points `--token-file`; `ZYVOR_DHRUVA_CONSOLE_TOKEN_FILE` also names it.
- **"That token was not accepted"** means it differs from the file the console
  read when it started. Check for a partial copy, or restart after editing.

## What it does not send

Values of manifests and live objects, Secrets, the plan digest, and the free
text of cluster messages and errors. Names, field paths, actions, risks, field
manager names and reason codes are sent.
