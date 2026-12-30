//! Every command and every read reaches every binding.
//!
//! Nothing in the compiler notices when a binding lacks one, because each is free to expose whatever
//! it likes. This test notices, and it names the binding that is behind.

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

/// How a file spells one command.
type Spelling = fn(&str) -> String;

/// `SetTopic` as `set_topic`.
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

#[test]
fn every_binding_can_send_every_command() {
    let Some(root) = workspace_root() else {
        return;
    };
    for (binding, file, entry) in [
        (
            "the C ABI",
            "bindings/obby-ffi/src/lib.rs",
            "fn obby_client_command_from_json(",
        ),
        (
            "the WebAssembly binding",
            "bindings/obby-wasm/src/lib.rs",
            "pub fn command(&mut self, command: CommandValue)",
        ),
        (
            "the Python binding",
            "bindings/obby-python/obby_client.pyi",
            "def command(self, command: Command | str)",
        ),
        (
            "the Dart binding",
            "bindings/obby-dart/lib/obby_client.dart",
            "void send(Command command)",
        ),
    ] {
        assert!(
            source(&root.join(file)).contains(entry),
            "{binding} has no `{entry}`, the one way to send any command"
        );
    }

    let typed: [(&str, Spelling); 3] = [
        ("bindings/obby-wasm/src/types.d.ts", |command| {
            format!("\"type\": \"{}\"", snake(command))
        }),
        ("bindings/obby-python/obby_client.pyi", |command| {
            format!("class Command{command}(")
        }),
        ("bindings/obby-dart/lib/src/model.dart", |command| {
            format!("class Command{command} ")
        }),
    ];
    for (file, spelling) in typed {
        let source = source(&root.join(file));
        let missing: Vec<String> = commands(&root)
            .into_iter()
            .filter(|command| !source.contains(&spelling(command)))
            .collect();
        assert!(
            missing.is_empty(),
            "{file} lacks {}. Run `make types`.",
            missing.join(", ")
        );
    }
}

/// The reads a host uses in place of the whole model, which every binding offers by these names.
const READS: [&str; 6] = [
    "state", "targets", "members", "messages", "person", "edited",
];

#[test]
fn every_binding_can_restore_what_a_host_stored() {
    let Some(root) = workspace_root() else {
        return;
    };
    for (binding, file, declaration) in [
        (
            "the C ABI",
            "bindings/obby-ffi/src/lib.rs",
            "fn obby_client_restore(",
        ),
        (
            "the WebAssembly binding",
            "bindings/obby-wasm/src/lib.rs",
            "pub fn restore(",
        ),
        (
            "the Python binding",
            "bindings/obby-python/src/lib.rs",
            "fn restore(",
        ),
        (
            "the Dart package",
            "bindings/obby-dart/lib/obby_client.dart",
            "void restore(",
        ),
    ] {
        let source = source(&root.join(file));
        assert!(
            source.contains(declaration),
            "{binding} has no way to restore"
        );
    }
}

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
