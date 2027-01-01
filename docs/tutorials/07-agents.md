# 7. Let an assistant read your deployments

Save this as `apps.json`:

```json
{"apps": [{"app": "shop", "repo": "https://github.com/you/repo", "path": "deploy",
           "namespace": "tutorial", "stateNamespace": "tutorial"}]}
```

Point your MCP client at:

```sh
dhruva mcp --config /absolute/path/apps.json
```

It offers `list_apps`, `app_status`, `app_history`, `plan`, `explain_plan` and
`explain_apply`. No tool approves or changes anything, and it returns no digest.

The server uses the kubeconfig of whoever starts it, so give it a read-only one.
An assistant that can also run shell commands as you is not limited by this. What
the assistant's model receives goes wherever that model runs. More:
[the guide](../guide.md#for-agents-an-mcp-server).
