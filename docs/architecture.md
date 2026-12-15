# Architecture

Where code lives and where new code goes. Change this page in the same commit
that adds, moves or removes an area.

key-gate is one Cargo package, `key-gate`, with a library crate `key_gate` and
two binaries: `key-gate-serve`, the gateway service that runs as key-gate's
own Linux user, and `key-gate`, the command the user runs with sudo.
`deploy/` installs root-owned copies of the two binaries and the system pieces
around them.

## Areas

| Area | Paths | Owns | Uses |
|---|---|---|---|
| Gateway | `src/gateway.rs`, `src/bin/key-gate-serve.rs` | Listening on `ADDRESS`; finding the app's pass; the checks before sending; swapping in the real key; relaying answers unchanged; refusals and their texts; key-gate's own status answer; the request log; the service's process wiring | Store, Services, NordVPN check |
| NordVPN check | `src/nordvpn.rs` | Whether NordVPN is connected. Anything unclear counts as not connected. | std |
| Store | `src/store.rs` | The keys-and-passes file: its path, format, atomic writes, pass hashing, and which names and keys are valid | Services |
| Services | `src/services.rs` | Each service's API origin and where its key goes in a request | nothing |
| Command | `src/cli.rs`, `src/bin/key-gate.rs`, `src/lib.rs` | The sudo command, the root check, and the one listening address `ADDRESS` | Store, Services |
| Build | `Cargo.toml`, `Cargo.lock` | Targets, the locked crate set, the `unsafe_code` lint | — |
| Deploy | `deploy/` | The install script, the systemd unit and the firewall rule | copies the built binaries |
| Tests | `tests/*.rs`, the test upstream in `tests/support/mod.rs`; unit tests of private parsing in a `#[cfg(test)] mod tests` at the end of their module | Test suites | the library's public API and the built binaries |
| Tools | `tools/` | The records and structure checks and the pre-commit hook | nothing |

## Where new code goes

- A new service: one entry in `services()` in `src/services.rs`.
- A new place for a key in a request (a query parameter, say): a new
  `Credential` variant in `src/services.rs`. The compiler then lists every
  `match` to extend.
- A new command: in `src/cli.rs`, with its store change as a function in
  `src/store.rs`.
- Behavior that runs on every request: `src/gateway.rs`.
- System setup (users, folders, units, firewall): `deploy/`, applied by
  `deploy/install.sh`.
- Tests: `tests/<module>.rs`; shared helpers in `tests/support/`.

## Boundaries

- Only the gateway opens network connections or starts the gateway, so every
  request that leaves passes the pass and NordVPN checks and leaves as
  key-gate's user, under the firewall rule. Checked by the rule "only the
  gateway opens connections".
- Only the NordVPN check runs another program, by absolute path with a
  cleared environment that holds only `HOME=/run/key-gate`. Checked by the
  rule "only the NordVPN check runs a program".
- `unsafe` code exists only in the root check in `src/cli.rs`, and the crate
  denies it everywhere else. Checked by the rule "unsafe code stays in the
  root check".

No rule checks these; reviews do:

- The crate set stays small and locked: `Cargo.lock` is committed and every
  build runs with `--locked`. Adding or upgrading a crate is a commit of its
  own. The gateway uses one thread per connection, plus one that watches
  the app while the service's answer is relayed, and no async runtime or
  HTTP framework, because it parses only heads and relays bodies byte for
  byte, and the HTTP libraries tried alter headers, decompress or buffer.
  TLS is rustls with ring and compiled-in roots: no OpenSSL and no runtime
  certificate input. There are no dev-dependencies, no vendoring and no
  static (musl) build.
- No log line, command output, error text or panic message carries a key, a
  pass, a query string or store file content, and types that hold a key or a
  pass have no `Debug`. The gateway builds every log line in one function.
- Root never runs cargo or anything inside `target/`. The installed binaries
  are root-owned copies with no RPATH or RUNPATH, and the store folder modes
  are as `src/store.rs` documents.

## Known debt

None.

## Checks

The pre-commit hook runs `python3 tools/check_structure.py --staged`. It fails
on a line that breaks a rule above: fix the code; allowing it is the
orchestrator's or the user's decision. It only notes a large file. Split a
file where its parts change for different reasons, not because of its length.
