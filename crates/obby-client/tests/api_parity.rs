//! Every command and every read reaches every binding.
//!
//! Nothing in the compiler notices when a binding lacks one, because each is free to expose whatever
//! it likes. This test notices, and it names the binding that is behind.

use std::collections::BTreeSet;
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
            "pub fn send(\n        &mut self,\n        command: CommandValue,",
        ),
        (
            "the Python binding",
            "bindings/obby-python/obby_client.pyi",
            "def send(self, command: Command, monotonic_ms: int, unix_ms: int) ",
        ),
        (
            "the Dart binding",
            "bindings/obby-dart/lib/obby_client.dart",
            "void send(Command command, int monotonicMs, int unixMs)",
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

/// What a source file ships: no comments, and nothing from its tests on.
fn shipped(source: &str) -> String {
    let code = source.split("#[cfg(test)]").next().unwrap_or_default();
    code.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_new_command_needs_no_line_in_any_binding() {
    let Some(root) = workspace_root() else {
        return;
    };
    let commands = commands(&root);
    for (dir, spelling) in [
        (
            "bindings/obby-ffi/src",
            (|command| format!("Command::{command}")) as Spelling,
        ),
        ("bindings/obby-wasm/src", |command| {
            format!("Command::{command}")
        }),
        ("bindings/obby-python/src", |command| {
            format!("Command::{command}")
        }),
        ("bindings/obby-dart/lib", |command| {
            format!("Command{command}(")
        }),
    ] {
        let files = fs::read_dir(root.join(dir)).expect("every binding has its sources there");
        for path in files.flatten().map(|entry| entry.path()) {
            // the generated types name every command, in a directory of their own and a .d.ts
            if !path
                .extension()
                .is_some_and(|it| it == "rs" || it == "dart")
            {
                continue;
            }
            let code = shipped(&source(&path));
            let named: Vec<_> = commands
                .iter()
                .filter(|command| code.contains(&spelling(command)))
                .collect();
            assert!(
                named.is_empty(),
                "{} names {named:?}, where a host sends any command as a value",
                path.display()
            );
        }
    }
}

/// The reads a host uses in place of the whole model, which every binding offers by these names.
const READS: [&str; 6] = [
    "state", "targets", "members", "messages", "person", "edited",
];

#[test]
fn every_binding_has_what_a_host_needs_to_store_its_chats() {
    let Some(root) = workspace_root() else {
        return;
    };
    for (binding, file, declarations) in [
        (
            "the C ABI",
            "bindings/obby-ffi/src/lib.rs",
            ["fn obby_client_restore(", "fn obby_client_may_keep("],
        ),
        (
            "the WebAssembly binding",
            "bindings/obby-wasm/src/lib.rs",
            ["pub fn restore(", "pub fn may_keep("],
        ),
        (
            "the Python binding",
            "bindings/obby-python/src/lib.rs",
            ["fn restore(", "fn may_keep("],
        ),
        (
            "the Dart package",
            "bindings/obby-dart/lib/obby_client.dart",
            ["void restore(", "bool mayKeep("],
        ),
    ] {
        let source = source(&root.join(file));
        for declaration in declarations {
            assert!(
                source.contains(declaration),
                "{binding} has no `{declaration}`"
            );
        }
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
fn python_methods(root: &Path) -> BTreeSet<String> {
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
fn the_type_stub_has_exactly_the_python_methods() {
    let Some(root) = workspace_root() else {
        return;
    };
    let stub: BTreeSet<String> = source(&root.join("bindings/obby-python/obby_client.pyi"))
        .lines()
        .filter_map(|line| line.strip_prefix("    def ")?.split('(').next())
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(
        stub,
        python_methods(&root),
        "mypy and every editor believe the stub on the left"
    );
}
