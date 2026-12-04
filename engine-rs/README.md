# NVFKU Rust backend

This crate builds the backend used by the Flutter app, the checkout CLI launcher, and Linux packages. It does not invoke Python. The old engine is kept as a behavioral reference for compatibility tests; do not run both engines against the same live state when testing mutations.

From this directory:

```sh
cargo build --release --locked
NVFKU_TEST_REFERENCE_PYTHON=python3 cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

The reference executable is optional for running native tests, but required to exercise the cross-language fixtures. Python also remains a build-time tool for the packaging scripts.

Use disposable state for development:

```sh
state=$(mktemp -d)
./target/release/nvfku --json --state-dir "$state" settings --theme dark
./target/release/nvfku --json --state-dir "$state" backups
./target/release/nvfku model --mirror-status --json
```

## Compatibility and safety

- Existing settings, manual-game registry, component receipts, route profiles and version-1 journals retain their formats. The legacy `python_path` setting is preserved but does not control the engine. Legacy state migration does not overwrite the active state or delete the original tree.
- A1, A2 and the ReShade prerequisite use staged inputs and journal game changes for rollback. The installer rejects unfinished journals, out-of-root destinations and symlinked parents. Steam edits verify the expected account and value and require the Steam client to be stopped. Failed writes attempt compensation under the same transaction lock; incomplete compensation reports a recovery journal.
- Rollback keeps later user edits rather than overwriting them. Isolated tests exercise game-local journal compatibility in both directions, exact Steam configuration restoration and refusal cases. They do not establish compatibility with every live game or third-party installer copy.
- The model mirror is separate from the download cache. Status is read-only, sync checks pinned bytes before publishing, and prune only removes the mirror. Public packages remain model-free.
- `scan` uses a disposable Rust-only Steam detection cache with a six-hour TTL. It checks the game directory and immediate child directories, so external in-place edits and deeper changes may not be reflected until expiry. Game resolution and install preflight always read live state. The old Python scan cache is not read or overwritten.
- HTTPS requests retain bounded retries for transient connection failures and HTTP 5xx. HTTP 4xx responses are returned immediately. Only exhausted transient failures can switch between direct and proxy connections. Metadata and artwork use bounded reads; each large artifact attempt streams to a private temporary file (at most 256 MiB). A transient body error restarts from byte zero; only the completed attempt reaches the caller’s integrity checks.
- CLI discovery and JSON behavior are exercised against fixtures. Exact terminal prose is not guaranteed. Tests use synthetic games and cached or mocked downloads; they do not establish image quality, FUSE startup or cross-distribution compatibility.
