# Releasing `falcore` (Rust / crates.io)

This crate follows [Semantic Versioning](https://semver.org/). The single source of truth for the version is `Cargo.toml`.

## One-time setup: crates.io Publishing

You can use either **crates.io Trusted Publishing (OIDC)** (recommended) or a scoped API token:

### Option A: Trusted Publishing (recommended)
1. Publish the crate once manually (or create it on crates.io), then open `https://crates.io/crates/falcore/settings` -> **Trusted Publishing**.
2. Add GitHub Actions publisher:
   - **Repository owner**: `Falcore-Labs-Developers`
   - **Repository name**: `falcore-rust`
   - **Workflow filename**: `publish.yml`
   - **Environment name**: `crates-io`
3. On GitHub (`Settings -> Environments`), create an environment named `crates-io`.

### Option B: API token
1. Create a scoped token on crates.io (`publish-new` / `publish-update` for `falcore`).
2. Add it as repository/environment secret `CARGO_REGISTRY_TOKEN` in the `crates-io` GitHub Environment.

## Release steps

1. Ensure `main` is green and up to date:
   ```bash
   git checkout main && git pull
   ```
2. Bump the version in `Cargo.toml` (and refresh `Cargo.lock` when `cargo` is installed):
   ```bash
   ./scripts/bump-version.sh 0.3.0
   ```
3. Move entries in `CHANGELOG.md` from `## Unreleased` under `## 0.3.0`.
4. Commit, tag, and push:
   ```bash
   git add Cargo.toml Cargo.lock CHANGELOG.md
   git commit -m "chore(release): v0.3.0"
   git tag -a v0.3.0 -m "v0.3.0"
   git push origin main v0.3.0
   ```
5. GitHub Actions (`publish.yml`) will:
   - verify the git tag matches `Cargo.toml`,
   - run `cargo test --all-features` and `cargo package`,
   - publish to crates.io,
   - build cross-platform `falcore` CLI binaries (Linux, macOS arm64/x86_64, Windows) with SHA256 checksums,
   - create a GitHub Release with attached binaries and generated release notes.

Once published, users install with:

```bash
cargo add falcore       # library
cargo install falcore   # CLI binary
```

## Dry run

Run **Actions -> Publish to crates.io -> Run workflow** with `dry_run` checked.
