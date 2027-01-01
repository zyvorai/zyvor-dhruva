# 4. Review changes before they merge

These commands read Git or files, not a cluster.

## Audit a repository

```sh
dhruva audit --repo https://github.com/you/repo --path deploy
dhruva audit --repo https://github.com/you/repo --path deploy --policies > audit.yaml
```

## Compare two environments

```sh
dhruva compare --repo https://github.com/you/repo --path staging --to-path prod
```

Differences are sorted into likely accidental, unclear and likely intended.

## Before a Kubernetes upgrade

```sh
dhruva upgrade --app shop --repo https://github.com/you/repo --path deploy \
  --kube-version 1.34
```

It fails on a breaking finding. `--against <commit>` also compares custom
resource definitions.

## Map dependencies

```sh
dhruva map deploy/web.yaml
dhruva map deploy/web.yaml --of Service/default/web
```

## Exit codes

`upgrade` fails on a breaking finding. Check each command's exit behaviour before
you gate a pipeline on it; a report with no findings is not proof of safety.

Next: [troubleshooting](05-troubleshooting.md).
