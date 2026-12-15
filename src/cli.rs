//! The `key-gate` command, which the user runs with sudo to change keys and
//! passes:
//!
//! - `set-key <service>` asks for the service's key at a hidden prompt and
//!   stores it, replacing any key the service had.
//! - `add <app> <service>` gives a new app a pass for the service and prints
//!   the pass, alone, on standard output. The pass is shown only this once;
//!   if it cannot be printed, the app is not added.
//! - `cancel <app>` cancels the app's pass.
//! - `list` shows which services have a key and which apps have a pass.
//!
//! Every command refuses to run without root, before it reads anything or
//! prompts. The store's owner and modes are the real boundary; the check
//! makes the refusal say what to do. It is the one `unsafe` call in key-gate.
//!
//! No command prints a key. Keys come only from the prompt, never from the
//! arguments, so they stay out of the shell history and process list.

use std::io::{self, Write};
use std::path::Path;

use crate::services::services;
use crate::store;

/// What a command reads and writes, so tests can run it without root.
pub struct CommandIo<'a> {
    /// Whether the process runs as root; see [`is_root`].
    pub is_root: bool,
    /// The store file.
    pub store_path: &'a Path,
    /// Asks for a key with the given prompt, without echoing it.
    pub read_key: &'a mut dyn FnMut(&str) -> io::Result<String>,
    /// Standard output.
    pub out: &'a mut dyn Write,
    /// Standard error.
    pub err: &'a mut dyn Write,
}

const USAGE: &str = "usage:
  sudo key-gate set-key <service>      store a service's key (asked for, hidden)
  sudo key-gate add <app> <service>    give an app a pass; prints the pass
  sudo key-gate cancel <app>           cancel an app's pass
  sudo key-gate list                   show services with keys and apps";

/// Runs the command in `args` (without the program name) and returns the
/// exit status: 0 done, 1 refused or failed, 2 bad arguments.
pub fn run(args: &[String], io: CommandIo) -> u8 {
    if !io.is_root {
        let _ = writeln!(
            io.err,
            "key-gate: keys and passes change only as root; run it with sudo, as in: sudo key-gate list"
        );
        return 1;
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let path = io.store_path;
    let result = match args.as_slice() {
        ["set-key", service] => {
            let prompt = format!("{service} key (hidden): ");
            match (io.read_key)(&prompt) {
                Ok(key) => store::set_key(path, service, &key)
                    .map(|()| format!("key-gate: the {service} key is set.")),
                Err(_) => {
                    let _ = writeln!(
                        io.err,
                        "key-gate: could not read the key from the terminal."
                    );
                    return 1;
                }
            }
        }
        ["add", app, service] => match store::add_app(path, app, service) {
            Ok(pass) => {
                // The store keeps only the pass's hash: if it cannot be
                // printed it is lost, so the app is not kept either.
                let printed = writeln!(io.out, "{pass}").and_then(|()| io.out.flush());
                if printed.is_err() {
                    let _ = store::cancel_app(path, app);
                    let _ = writeln!(
                        io.err,
                        "key-gate: could not print the pass, so {app} was not added."
                    );
                    return 1;
                }
                let _ = writeln!(
                    io.err,
                    "key-gate: {app} has a {service} pass, printed once on standard output."
                );
                return 0;
            }
            Err(error) => Err(error),
        },
        ["cancel", app] => {
            store::cancel_app(path, app).map(|()| format!("key-gate: {app}'s pass is cancelled."))
        }
        ["list"] => store::read(path).map(|store| list(&store)),
        _ => {
            let _ = writeln!(io.err, "{USAGE}");
            return 2;
        }
    };
    match result {
        Ok(text) => {
            let _ = writeln!(io.out, "{text}");
            0
        }
        Err(error) => {
            let _ = writeln!(io.err, "key-gate: {error}.");
            1
        }
    }
}

/// The services with their key status, then the apps with their service.
fn list(store: &store::Store) -> String {
    let with_key: Vec<&str> = store.services_with_key().collect();
    let mut text = String::from("services:");
    for service in services() {
        let status = if with_key.contains(&service.name) {
            "key set"
        } else {
            "no key"
        };
        text.push_str(&format!("\n  {:<12} {status}", service.name));
    }
    text.push_str("\napps:");
    let mut any = false;
    for (app, service) in store.apps() {
        any = true;
        text.push_str(&format!("\n  {app:<12} {service}"));
    }
    if !any {
        text.push_str("\n  none");
    }
    text
}

/// Whether the process runs as root (effective user id 0).
#[allow(unsafe_code)]
pub fn is_root() -> bool {
    // SAFETY: geteuid takes no arguments, touches no memory and cannot fail.
    unsafe { libc::geteuid() == 0 }
}
