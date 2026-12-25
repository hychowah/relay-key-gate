//! The `key-gate` command: the built binary without root, and `cli::run`
//! with root given.

mod support;

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use key_gate::cli::{self, CommandIo};
use key_gate::store;
use support::TempDir;

const KEY: &str = "sk-ant-fake-test-key-0001";

/// Runs `cli::run` as root would, with `key` as what the prompt reads.
fn run_as_root(store_path: &Path, args: &[&str], key: &str) -> (u8, String, String) {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let mut read_key = |_: &str| -> io::Result<String> { Ok(key.to_string()) };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = cli::run(
        &args,
        CommandIo {
            is_root: true,
            store_path,
            read_key: &mut read_key,
            out: &mut out,
            err: &mut err,
        },
    );
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn set_key_without_root_is_refused_before_any_prompt() {
    let output = Command::new(env!("CARGO_BIN_EXE_key-gate"))
        .args(["set-key", "anthropic"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let err = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        err,
        "key-gate: keys and passes change only as root; run it with sudo, as in: sudo key-gate list\n"
    );

    // Through the library: the prompt is never called and no store appears.
    let dir = TempDir::new("cli-not-root");
    let mut read_key = |_: &str| -> io::Result<String> { panic!("prompted without root") };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let args = ["set-key".to_string(), "anthropic".to_string()];
    let io = CommandIo {
        is_root: false,
        store_path: &dir.store(),
        read_key: &mut read_key,
        out: &mut out,
        err: &mut err,
    };
    assert_eq!(cli::run(&args, io), 1);
    assert!(!dir.store().exists());
}

#[test]
fn add_prints_exactly_the_pass() {
    let dir = TempDir::new("cli-add");
    let (code, out, _) = run_as_root(&dir.store(), &["add", "example", "anthropic"], "");
    assert_eq!(code, 0);
    let pass = out.strip_suffix('\n').expect("one line");
    assert!(pass.starts_with("kg_") && pass.len() == 67, "{out:?}");
    let read = store::read(&dir.store()).unwrap();
    assert_eq!(read.app_for(pass), Some(("example", "anthropic")));
}

#[test]
fn list_prints_no_secret() {
    let dir = TempDir::new("cli-list");
    let path = dir.store();
    assert_eq!(run_as_root(&path, &["set-key", "anthropic"], KEY).0, 0);
    let (_, pass, _) = run_as_root(&path, &["add", "example", "anthropic"], "");
    let pass = pass.trim_end();

    let (code, out, err) = run_as_root(&path, &["list"], "");
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "services:\n  anthropic    key set\n  deepseek     no key\n  openai       no key\n  \
         parallel     no key\n\
         apps:\n  example      anthropic\n"
    );
    assert!(err.is_empty());
    for secret in [KEY, pass, &pass[3..]] {
        assert!(!out.contains(secret));
    }
}

/// Standard output that cannot be written, like `> /dev/full`.
struct Full;

impl io::Write for Full {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("no space"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("no space"))
    }
}

// A pass that cannot be printed is not kept.
#[test]
fn add_that_cannot_print_the_pass_adds_no_app() {
    let dir = TempDir::new("cli-add-full");
    let mut read_key = |_: &str| -> io::Result<String> { panic!("no prompt for add") };
    let mut err = Vec::new();
    let args = [
        "add".to_string(),
        "example".to_string(),
        "anthropic".to_string(),
    ];
    let io = CommandIo {
        is_root: true,
        store_path: &dir.store(),
        read_key: &mut read_key,
        out: &mut Full,
        err: &mut err,
    };
    assert_eq!(cli::run(&args, io), 1);
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "key-gate: could not print the pass, so example was not added.\n"
    );
    assert_eq!(store::read(&dir.store()).unwrap().apps().count(), 0);
}
