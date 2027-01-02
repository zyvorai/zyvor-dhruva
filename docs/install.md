# Install

Needs Rust 1.95 or later and git 2.31 or later, on Linux or macOS. There are no
published releases or packages yet.

```sh
git clone https://github.com/zyvorai/zyvor-dhruva.git && cd zyvor-dhruva
cargo install --path . --features cli
dhruva --version
```

The source is visible but not open source: a paid Order is required before the
first copy, build or use. See [LICENSE](../LICENSE).

## What it uses

- Your current kubeconfig context.
- A Secret per application for history (`--state-namespace`, default `default`).
- A digest key in `~/.config/zyvor-dhruva/key`, created on first use. `plan` and
  `apply` must use the same key (`--key-file` or `ZYVOR_DHRUVA_KEY_FILE`).

Permissions to start from: [rbac.yaml](rbac.yaml), an example not yet tried on a
real cluster.

To run it in a cluster there is a [Dockerfile](../Dockerfile), which has not
been built or tried, and [the controller](guide.md#the-controller).

Next: [your first deployment](tutorials/01-first-deployment.md).
