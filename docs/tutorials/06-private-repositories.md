# 6. Private repositories

SSH works. Give the absolute paths of a key without a passphrase and of a known
hosts file:

```sh
export ZYVOR_DHRUVA_SSH_KEY=/home/you/.ssh/dhruva_deploy
export ZYVOR_DHRUVA_SSH_KNOWN_HOSTS=/home/you/.ssh/dhruva_known_hosts
dhruva plan --app shop --repo ssh://git@github.com/you/repo --path deploy
```

Use a read-only deploy key. No SSH agent or `~/.ssh/config` is used, and an
unknown host key is refused. Write the URL as `ssh://`, not `git@host:path`.
Check the host's published fingerprint before you add its key to the file.

Private HTTPS repositories cannot be read from the command line yet.
