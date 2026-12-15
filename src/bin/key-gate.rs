//! `key-gate`: the command the user runs with sudo to change keys and passes.
//! See the `cli` module.

use std::io;
use std::path::Path;
use std::process::ExitCode;

use key_gate::cli::{self, CommandIo};
use key_gate::store;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let mut read_key = |prompt: &str| rpassword::prompt_password(prompt);
    let code = cli::run(
        &args,
        CommandIo {
            is_root: cli::is_root(),
            store_path: Path::new(store::PATH),
            read_key: &mut read_key,
            out: &mut io::stdout().lock(),
            err: &mut io::stderr().lock(),
        },
    );
    ExitCode::from(code)
}
