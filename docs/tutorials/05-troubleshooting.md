# 5. When a deployment goes wrong

Start from [tutorial 1](01-first-deployment.md), then break it:

```sh
kubectl -n tutorial set image deployment/web web=nginx:does-not-exist
```

Then ask, in order:

```sh
dhruva status        --app shop --state-namespace tutorial  # what differs
dhruva doctor        --app shop --state-namespace tutorial  # what is stuck
dhruva timeline      --app shop --state-namespace tutorial  # what happened when
dhruva explain apply --app shop --state-namespace tutorial  # recorded evidence
```

All four only read. `timeline` shows correlation by time, not cause, and
Kubernetes keeps events for about an hour by default. `explain` quotes cluster
messages, which may hold sensitive text.

To write it up, `incident` puts the same evidence into a Markdown draft. Impact
and root cause are left for you, and it publishes nothing:

```sh
dhruva incident --app shop --state-namespace tutorial --out incident.md
```

If a run was killed and the application stays locked, add `--resume` to the next
`apply`, only once you know the old run is dead.
