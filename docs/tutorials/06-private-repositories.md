# 6. Private repositories

## Over SSH

Give the absolute paths of a key without a passphrase and of a known
hosts file:

```sh
export ZYVOR_DHRUVA_SSH_KEY=/home/you/.ssh/dhruva_deploy
export ZYVOR_DHRUVA_SSH_KNOWN_HOSTS=/home/you/.ssh/dhruva_known_hosts
dhruva plan --app shop --repo ssh://git@github.com/you/repo --path deploy
```

Use a read-only deploy key. No SSH agent or `~/.ssh/config` is used, and an
unknown host key is refused. Write the URL as `ssh://`, not `git@host:path`.
Check the host's published fingerprint before you add its key to the file.

## Over HTTPS

Give a read-only token, and name the one host it may be sent to:

```sh
export ZYVOR_DHRUVA_GIT_USERNAME=x-access-token
export ZYVOR_DHRUVA_GIT_HOST=github.com
read -rs ZYVOR_DHRUVA_GIT_TOKEN && export ZYVOR_DHRUVA_GIT_TOKEN
dhruva plan --app shop --repo https://github.com/you/repo --path deploy
```

The token goes to every repository you name on that host, so give it the
narrowest scope. Redirects are not followed: use the repository's final URL.
