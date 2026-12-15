# Development

## Set up a clone

- A C compiler and linker: `ring`, the crypto behind TLS, compiles C, and
  Rust links through `cc`. The user installs `build-essential` once with
  sudo.
- The Rust toolchain from rustup.
- The hook, once per clone (every worktree of the clone shares it):

  ```bash
  git config core.hooksPath tools/hooks
  ```

## Checks

```bash
cargo build --locked
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
python3 tools/check_structure.py   # rule lines, size notes
python3 tools/check_records.py     # records policy
```

The tests use only loopback, temporary folders and the test upstream in
`tests/support/`. The pre-commit hook in `tools/hooks/pre-commit` runs the
structure and records checks with `--staged`, on what the commit holds.

## Build and install

See [README.md](../README.md#build-and-install). Agents build and run the
readelf checks; only the user runs `sudo deploy/install.sh`.
