# Contributing

Before a pull request:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Keep decision code free of I/O so it can be tested on plain objects.

The project is under the [Zyvor Production Licence v2.0](LICENSE). Talk to us at
info@zyvor.dev before sending a large change.
