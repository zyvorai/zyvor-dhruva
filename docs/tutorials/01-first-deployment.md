# 1. Your first deployment

Plan a commit, approve it, apply it, then change, roll back and remove it. You
need [dhruva installed](../install.md), a test cluster and a Git repository you
can push to over HTTPS or SSH.

## Prepare

```sh
kubectl create namespace tutorial
```

In your repository, commit this as `deploy/web.yaml` and push:

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
spec:
  replicas: 1
  selector:
    matchLabels: {app: web}
  template:
    metadata:
      labels: {app: web}
    spec:
      containers:
        - name: web
          image: nginx:1.27-alpine
          resources:
            requests: {cpu: 10m, memory: 32Mi}
---
apiVersion: v1
kind: Service
metadata:
  name: web
spec:
  selector: {app: web}
  ports: [{port: 80}]
```

## Plan

```sh
dhruva plan --app shop --repo https://github.com/you/repo --path deploy \
  --namespace tutorial --state-namespace tutorial
```

Nothing changes. You get the commit, what would be created and a digest.

## Apply exactly that

Use the commit and digest the plan printed:

```sh
dhruva apply --app shop --repo https://github.com/you/repo --path deploy \
  --namespace tutorial --state-namespace tutorial \
  --commit <commit> --approve <digest>
```

`apply` plans again. If the commit or the cluster now gives a different plan, the
digest no longer matches and nothing is applied.

```sh
dhruva status  --app shop --state-namespace tutorial
dhruva history --app shop --state-namespace tutorial
```

## Change it

Set `replicas: 2`, commit and push. Read the change in plain words, then plan and
apply as before:

```sh
dhruva summarize --app shop --repo https://github.com/you/repo --path deploy \
  --namespace tutorial --state-namespace tutorial
```

## Roll back

Without `--approve` this only shows the plan:

```sh
dhruva rollback --app shop --repo https://github.com/you/repo --path deploy \
  --namespace tutorial --state-namespace tutorial
```

Apply it by adding the `--commit` and `--approve` values it prints. A rollback
does not restore data in volumes or databases.

## Remove

```sh
dhruva remove --app shop --state-namespace tutorial
```

This previews. Add `--approve <digest>` to delete. Namespaces are never deleted.

Next: [drift](02-drift.md).
