//! `key-gate-serve`: the gateway service. systemd runs it as key-gate's own
//! user; it is installed off PATH. See the `gateway` module.

use std::process::ExitCode;

fn main() -> ExitCode {
    key_gate::gateway::serve()
}
