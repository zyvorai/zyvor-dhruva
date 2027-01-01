# 2. Find and undo drift

Start from [tutorial 1](01-first-deployment.md), with `shop` applied.

Change something by hand:

```sh
kubectl -n tutorial scale deployment web --replicas=3
```

## See what differs and who did it

```sh
dhruva drift --app shop --repo https://github.com/you/repo --path deploy \
  --namespace tutorial --state-namespace tutorial
```

For each field it names the writer recorded in `managedFields` and suggests
`adopt`, `revert` or `review`. A manager name is chosen by the client, so it is
not proof of who did it.

## Decide

- **Keep the change:** write it into Git, commit, then plan and apply.
- **Undo it:** plan, then apply with `--force-conflicts` added to `apply`.

`dhruva explain plan` with the same flags says whether each field changed in Git
or outside it.

## Fields that always differ

```sh
dhruva noise --app shop --repo https://github.com/you/repo --path deploy \
  --namespace tutorial --state-namespace tutorial
```

It finds values the server rewrites, such as `1000m` stored as `1`, and says
what to write in Git.

Next: [virtual machines](03-virtual-machines.md).
