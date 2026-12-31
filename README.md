# obby-client

[![CI](https://github.com/obbyworld/obby-client/actions/workflows/ci.yml/badge.svg)](https://github.com/obbyworld/obby-client/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/obby-client?logo=rust)](https://crates.io/crates/obby-client)
[![npm](https://img.shields.io/npm/v/obby-client?logo=npm)](https://www.npmjs.com/package/obby-client)
[![PyPI](https://img.shields.io/pypi/v/obby-client?logo=pypi&logoColor=white)](https://pypi.org/project/obby-client/)
[![pub.dev](https://img.shields.io/pub/v/obby_client?logo=dart)](https://pub.dev/packages/obby_client)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

**Write the interface. This handles IRC.**

This is an IRCv3 engine for Rust, C, TypeScript, Python and Dart. It speaks the protocol, logs in, and
keeps the channels, members and messages, so you can start with the part that people see.

You open the socket and read the clock. You give the engine bytes and the time, and it tells you what
happened, what to send, and when to look again. After a lost connection it says when to connect, joins
your channels again and fetches what you missed.

It works with any IRC server. On an Obby server it also does calls, bots and encrypted private chats.

## Install

| Language | Command | Full example |
| --- | --- | --- |
| Rust | `cargo add obby-client` | [below](#a-whole-client) |
| TypeScript | `npm install obby-client` | [bindings/obby-wasm](https://github.com/obbyworld/obby-client/tree/main/bindings/obby-wasm#readme) |
| Python | `pip install obby-client` | [bindings/obby-python](https://github.com/obbyworld/obby-client/tree/main/bindings/obby-python#readme) |
| Dart and Flutter | `dart pub add obby_client` | [bindings/obby-dart](https://github.com/obbyworld/obby-client/tree/main/bindings/obby-dart#readme) |
| C and C++ | [download a library](https://github.com/obbyworld/obby-client/releases) | [bindings/obby-ffi](https://github.com/obbyworld/obby-client/tree/main/bindings/obby-ffi#readme) |

If you only want to parse IRC lines, take `obby-proto`, which is the wire format on its own.

## A whole client

This program joins a channel, prints what people say, and connects again when the connection is lost.

```rust
use std::io::{ErrorKind, Read, Result, Write};
use std::net::TcpStream;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use obby_client::{Client, Command, Config, Event, ModelChange, Now};

fn main() {
    let started = Instant::now();
    let now = || Now {
        monotonic_ms: started.elapsed().as_millis() as u64,
        unix_ms: SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64,
    };
    let mut irc = Client::new(Config::new("mynick"));
    loop {
        if let Err(error) = talk(&mut irc, now) {
            println!("{error}");
        }
        irc.handle_disconnected();
        let wait = std::iter::from_fn(|| irc.poll_event()).find_map(|event| match event {
            Event::ReconnectAfter { after_ms } => Some(Duration::from_millis(after_ms)),
            _ => None,
        });
        // without a wait there is nothing to retry, such as after a refused login
        let Some(wait) = wait else { return };
        sleep(wait);
    }
}

/// One connection, until it ends.
fn talk(irc: &mut Client, now: impl Fn() -> Now) -> Result<()> {
    let mut socket = TcpStream::connect("irc.example.org:6667")?;
    irc.handle_connected(false, now());
    let mut buffer = [0; 8192];
    loop {
        while let Some(event) = irc.poll_event() {
            match event {
                Event::Registered { .. } => {
                    irc.send(Command::Join { channel: "#obby".into(), key: None }, now());
                }
                Event::ModelChanged { change: ModelChange::MessageAdded { target, message, .. } } => {
                    println!("{target} <{}> {}", message.sender, message.text);
                }
                Event::LinkDead => return Ok(()),
                _ => {}
            }
        }
        while let Some(line) = irc.poll_transmit() {
            // when a write fails, what the server said before it hung up still waits to be read
            let _ = socket.write_all(&line);
        }

        let wait = irc.poll_timeout().map(|due| due.saturating_sub(now().monotonic_ms).max(1));
        // macOS refuses a timeout on a connection that is gone, and the read after it still works
        let _ = socket.set_read_timeout(wait.map(Duration::from_millis));
        match socket.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => irc.handle_bytes(&buffer[..length], now()),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(error) => return Err(error),
        }
        irc.tick(now());
    }
}
```

This one uses plain TCP, which needs no other crate. Most networks want TLS on port 6697: wrap the
socket in the TLS library you like and pass `true` to `handle_connected`. The engine sends a password
only over an encrypted link. Before you log in or encrypt, give it 32 random bytes with `seed_random`.

## How to use it

- **Events tell you what changed.** Most programs draw their screen from them.
- **You can read everything at any time**, one part at a time: `state()` for the connection,
  `targets()` for the list of chats, and `members(channel)`, `messages(chat, before, limit)` and
  `person(nick)`.
- **One function, `send`, takes every command.**
- **You store the chats.** Give them back with `restore` when your program starts. Ask
  `may_keep(chat)` before you store a message, because it says no for encrypted chats and for services
  such as `NickServ`, where people type passwords.

The [reference](https://obbyworld.github.io/obby-client) covers every language, and
[llms.txt](https://obbyworld.github.io/obby-client/llms.txt) has every type on one page.

## Work on it

Run `make check` after every change and `make ci` before a commit. `make help` lists the rest, and
[CONTRIBUTING.md](CONTRIBUTING.md) covers releases.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
