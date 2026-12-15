# key-gate agent rules

key-gate lets apps on this computer use API keys without holding them. It
keeps the real keys under its own Linux user and sends requests only while
NordVPN is connected. Read the
[README](README.md) for setup, usage and security limits.

## Working rules

- Follow the current user request. A saved plan describes work; it does not
  authorize it.
- Keep agreed product behavior. Settle routine technical choices from
  evidence; ask the user about product changes or missing access.
- Build the smallest thing a current requirement needs. No option, layer or
  extension point without a current caller.
- Read [docs/architecture.md](docs/architecture.md) before adding code, and
  put new code where it says.
- Work in your own worktree and branch under `.claude/worktrees/<name>`.
  Name it for the work in two to four lowercase words joined by hyphens, such
  as `nordvpn-check`; its branch carries the same name, and a `worktree-`
  prefix a tool adds is fine. Never let a tool pick an id for a name. Use the
  main checkout only to merge.
- Commit finished, checked work on your branch with the smart-commit skill.
- Reviews and merges: the main session, named orchestrator, follows the
  orchestrate skill, and change sessions follow the deliver-change skill and
  send it their committed branch. While no orchestrator runs, the session
  running a phase (finish-phase) reviews each slice's branch, fast-forward
  merges it, and makes the decisions this guide gives the orchestrator.
- Push only when the user asks.
- Change another repository only when the user asks, following its rules.
- Keep personal details and private machine notes out of tracked files.

## Keys, passes and root

- Keys and passes never appear in tracked files, logs, command output, commit
  messages or chat. Never print the key store, a pass file or the output of
  `key-gate add`.
- Agents never run `sudo` and never ask for or handle the sudo password. The
  user runs `deploy/install.sh` from a checkout of the reviewed main commit,
  and the `key-gate` commands.
- A live API call that spends money needs the user's approval each time.
  Tests use only loopback, temporary folders and the test upstream, never the
  real store, NordVPN or a provider.
- key-gate is Rust with a small, locked crate set. Prefer the standard
  library. Adding or upgrading a crate is a commit of its own, approved by the
  orchestrator. Build, test and lint only with `--locked`.
- Root never runs cargo, a build script or anything inside `target/`. The
  user's account builds with `cargo build --release --locked` in a checkout of
  the reviewed main commit; `sudo deploy/install.sh` only copies the two
  binaries to root-owned paths. Nothing that root or the service runs may
  come from a path the user can write; a binary must have no RPATH or RUNPATH.
- `unsafe` code exists only in the root check. Types that hold a key or a
  pass get no `Debug`. Error and panic texts never include a key, a pass or
  file content.

## Checks

Run the tests and enable the hook as
[docs/development.md](docs/development.md) says. The pre-commit hook runs the
structure check and the records check. Fix a structure-check failure by
removing the forbidden import, never by adding an allow entry: allowing a file
or changing a rule is the orchestrator's or the user's decision. A size note
is a reason to look at a file, not to split it.

## Project records

Follow [docs/records-policy.md](docs/records-policy.md). Plans and working
documents go under `docs/plans/<initiative>/`. Logs and raw output go in
ignored `tmp/`. Commit checks: `python3 tools/check_records.py --staged`
after staging. Do not commit if it fails.
