//! Every command has a method in every binding.
//!
//! A command is added in one place and has to appear in five: the Rust client, the C ABI, the
//! WebAssembly class, the Python class and the Dart class. Nothing in the compiler notices when one
//! of them is forgotten, because each binding is free to expose whatever it likes. This test
//! notices, and it names the binding that is behind.

use std::fs;
use std::path::{Path, PathBuf};

/// The repository root, or `None` when this runs from a packaged crate that has no bindings beside
/// it, which is what happens during `cargo publish`.
fn workspace_root() -> Option<PathBuf> {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while dir.pop() {
        if dir.join("bindings").is_dir() && dir.join("crates").is_dir() {
            return Some(dir);
        }
    }
    None
}

/// The lines from the one a marker opens down to the line that closes it.
fn block<'a>(source: &'a str, marker: &str) -> &'a str {
    let body = &source[source.find(marker).unwrap_or_default()..];
    &body[..body.find("\n}\n").unwrap_or(body.len())]
}

/// Read a source file with its line endings normalised.
///
/// A Windows checkout carries CRLF, and every scan below matches on line shape, so a stray `\r`
/// would silently change where a block ends and what this test believes it read.
///
/// A directory reads as all the files in it, for a type whose methods are split over several.
fn source(path: &Path) -> String {
    if let Ok(entries) = fs::read_dir(path) {
        return entries
            .flatten()
            .map(|entry| source(&entry.path()))
            .collect();
    }
    fs::read_to_string(path)
        .unwrap_or_default()
        .replace("\r\n", "\n")
}

/// Every variant of `Command`, in the order the enum declares them.
fn commands(root: &Path) -> Vec<String> {
    let path = root.join("crates/obby-client/src/command.rs");
    let source = source(&path);
    assert!(
        !source.is_empty(),
        "the command module is missing at {}",
        path.display()
    );
    block(&source, "pub enum Command {")
        .lines()
        .filter_map(|line| {
            let name = line.strip_prefix("    ")?;
            let name = name.strip_suffix(" {").or_else(|| name.strip_suffix(','))?;
            name.chars()
                .next()
                .is_some_and(char::is_uppercase)
                .then(|| name.to_owned())
        })
        .collect()
}

/// `SendMessage` as `send_message`.
fn snake(name: &str) -> String {
    let mut out = String::new();
    for (index, letter) in name.char_indices() {
        if letter.is_uppercase() && index > 0 {
            out.push('_');
        }
        out.extend(letter.to_lowercase());
    }
    out
}

fn assert_every_command_appears(
    root: &Path,
    binding: &str,
    files: &[&str],
    spelling: fn(&str) -> String,
) {
    let source: String = files.iter().map(|file| source(&root.join(file))).collect();
    assert!(
        !source.is_empty(),
        "{binding} has source files at {files:?}"
    );
    let missing: Vec<String> = commands(root)
        .into_iter()
        .map(|command| spelling(&command))
        .filter(|method| !source.contains(&format!("{method}(")))
        .collect();
    assert!(
        missing.is_empty(),
        "{binding} has no method for: {}. Every command needs one, or a host has to fall back to \
         the JSON escape hatch for that one command alone.",
        missing.join(", ")
    );
}

#[test]
fn every_command_has_a_method_in_every_binding() {
    let Some(root) = workspace_root() else {
        return;
    };

    assert_every_command_appears(
        &root,
        "the Rust client",
        &[
            "crates/obby-client/src/client.rs",
            "crates/obby-client/src/client",
        ],
        |command| format!("pub fn {}", snake(command)),
    );
    assert_every_command_appears(&root, "the C ABI", &["bindings/obby-ffi/src"], |command| {
        format!("obby_client_{}", snake(command))
    });
    assert_every_command_appears(
        &root,
        "the WebAssembly binding",
        &["bindings/obby-wasm/src"],
        |command| format!("pub fn {}", snake(command)),
    );
    assert_every_command_appears(
        &root,
        "the Python binding",
        &["bindings/obby-python/src"],
        |command| format!("fn {}", snake(command)),
    );
    assert_every_command_appears(
        &root,
        "the Dart binding",
        &["bindings/obby-dart/lib/src/model.dart"],
        |command| format!("const Command{command}"),
    );
}

/// The reads a host uses in place of the whole model, which every binding offers by these names.
const READS: [&str; 6] = [
    "state", "targets", "members", "messages", "person", "edited",
];

#[test]
fn every_read_is_in_every_binding() {
    let Some(root) = workspace_root() else {
        return;
    };
    for (binding, file, before, after) in [
        (
            "the Rust client",
            "crates/obby-client/src/client/reads.rs",
            "pub fn ",
            "(",
        ),
        (
            "the C ABI",
            "bindings/obby-ffi/src/lib.rs",
            "fn obby_client_",
            "_json(",
        ),
        (
            "the WebAssembly binding",
            "bindings/obby-wasm/src/lib.rs",
            "pub fn ",
            "(",
        ),
        (
            "the Python binding",
            "bindings/obby-python/src/lib.rs",
            "fn ",
            "(",
        ),
        (
            "the Dart binding",
            "bindings/obby-dart/lib/obby_client.dart",
            " ",
            "(",
        ),
    ] {
        let source = source(&root.join(file));
        for read in READS {
            assert!(
                source.contains(&format!("{before}{read}{after}")),
                "{binding} has no way to read {read}"
            );
        }
    }
}

/// Every method name declared inside the Python binding's `#[pymethods]` block.
///
/// `new` is the constructor pyo3 exposes as `__init__`, which is what the stub has to spell.
fn python_methods(root: &Path) -> Vec<String> {
    let path = root.join("bindings/obby-python/src/lib.rs");
    let source = source(&path);
    assert!(
        !source.is_empty(),
        "the Python binding is missing at {}",
        path.display()
    );
    block(&source, "#[pymethods]")
        .lines()
        .filter_map(|line| {
            let name = line.trim().strip_prefix("fn ")?;
            let name = name.split('(').next()?;
            Some(if name == "new" {
                "__init__".to_owned()
            } else {
                name.to_owned()
            })
        })
        .collect()
}

#[test]
fn every_python_method_is_in_the_type_stub() {
    let Some(root) = workspace_root() else {
        return;
    };

    let stub_path = "bindings/obby-python/obby_client.pyi";
    let stub = source(&root.join(stub_path));
    assert!(!stub.is_empty(), "the type stub is missing at {stub_path}");

    let missing: Vec<String> = python_methods(&root)
        .into_iter()
        .filter(|method| !stub.contains(&format!("def {method}(")))
        .collect();
    assert!(
        missing.is_empty(),
        "the type stub has no entry for: {}. A method missing from it is invisible to mypy and to \
         every editor, which is the whole reason the stub exists.",
        missing.join(", ")
    );
}
