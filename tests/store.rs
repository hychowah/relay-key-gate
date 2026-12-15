//! The store, through its public functions, in a temporary folder.

mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use key_gate::store::{self, StoreError};
use support::TempDir;

const KEY: &str = "sk-ant-fake-test-key-0001";

#[test]
fn keeps_only_pass_hashes_in_a_0640_file_with_no_temporary_files() {
    let dir = TempDir::new("store-file");
    let path = dir.store();
    let empty = store::read(&path).unwrap();
    assert_eq!(empty.apps().count(), 0, "a missing store is empty");

    store::set_key(&path, "anthropic", KEY).unwrap();
    let pass = store::add_app(&path, "example", "anthropic").unwrap();

    assert!(pass.starts_with("kg_"));
    assert_eq!(pass.len(), 3 + 64);
    assert!(
        pass[3..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains(&pass));
    assert!(!text.contains(&pass[3..]));
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    let names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["store.json"]);

    let read = store::read(&path).unwrap();
    assert_eq!(read.app_for(&pass), Some(("example", "anthropic")));
    assert_eq!(read.app_for("kg_wrong"), None);
    assert_eq!(read.key("anthropic"), Some(KEY));
    assert_eq!(read.key("openai"), None);

    store::cancel_app(&path, "example").unwrap();
    let read = store::read(&path).unwrap();
    assert_eq!(read.app_for(&pass), None);
    assert_eq!(read.key("anthropic"), Some(KEY), "cancel leaves the key");
}

#[test]
fn writes_refuse_invalid_names_keys_and_repeats() {
    let dir = TempDir::new("store-checks");
    let path = dir.store();

    for name in [
        "",
        "-example",
        "Example",
        "exam ple",
        "exam/ple",
        "example!",
        &"a".repeat(41),
    ] {
        assert_eq!(
            store::add_app(&path, name, "anthropic").err(),
            Some(StoreError::BadAppName),
            "{name:?}"
        );
    }
    assert!(store::add_app(&path, &"a".repeat(40), "anthropic").is_ok());
    assert!(store::add_app(&path, "0-app", "openai").is_ok());
    assert_eq!(
        store::add_app(&path, "example", "unknown").err(),
        Some(StoreError::UnknownService)
    );
    assert_eq!(
        store::set_key(&path, "unknown", KEY),
        Err(StoreError::UnknownService)
    );

    for key in ["", "sk ant", "sk-ant\t", "sk-ant\nx-other: 1", "sk-ant-ü"] {
        assert_eq!(
            store::set_key(&path, "anthropic", key),
            Err(StoreError::BadKey),
            "{key:?}"
        );
    }

    store::add_app(&path, "example", "anthropic").unwrap();
    assert_eq!(
        store::add_app(&path, "example", "openai").err(),
        Some(StoreError::AppExists)
    );
    assert_eq!(
        store::cancel_app(&path, "nobody"),
        Err(StoreError::NoSuchApp)
    );
    assert!(store::read(&path).unwrap().key("anthropic").is_none());
}

#[test]
fn a_corrupt_store_errors_without_quoting_its_content() {
    let dir = TempDir::new("store-corrupt");
    let path = dir.store();
    let corrupt = [
        r#"{"keys": {"anthropic": "sk-ant-secret-1"}, "apps": {}, "sk-ant-field": 1}"#,
        r#"{"keys": {"anthropic": "sk-ant-secret-1"#,
        r#"{"keys": {"anthropic": 7}, "apps": {"sk-ant-secret-1": {}}}"#,
    ];
    for text in corrupt {
        fs::write(&path, text).unwrap();
        let Err(error) = store::read(&path) else {
            panic!("read a corrupt store: {text}");
        };
        let message = error.to_string();
        assert!(
            message.starts_with("store is not valid JSON (line 1, column "),
            "{message}"
        );
        assert!(!message.contains("sk-ant"), "{message}");
        assert!(
            store::set_key(&path, "anthropic", KEY).is_err(),
            "a write keeps a corrupt store"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
}
