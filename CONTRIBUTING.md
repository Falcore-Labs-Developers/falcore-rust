# Contributing to falcore-rust

## Local checks

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo doc --no-deps --all-features
cargo package --allow-dirty
```

## Run the CLI locally

```bash
cargo run --bin falcore -- --version
```

## Pull requests

- Keep API behavior aligned with `docs/standards.md` and `docs/api/openapi.v1.json`.
- Update `CHANGELOG.md` under `## Unreleased` for user-facing changes.
