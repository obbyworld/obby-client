//! A bot that answers everybody who says hello, and connects again when the connection is lost.
//!
//! ```sh
//! cargo run --example echo-bot -- irc.example.org:6667 '#obby' mynick
//! ```
//!
//! It uses plain TCP, which needs no TLS crate. For port 6697 wrap the socket in the TLS library you
//! like: the engine never touches the socket.

use std::env;
use std::error::Error;
use std::io::{ErrorKind, Read, Write, stdout};
use std::net::TcpStream;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use obby_client::{Client, Command, Config, Event, ModelChange, Now, SendOptions};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let [address, channel, nick] = args.as_slice() else {
        return Err("usage: echo-bot <server:port> <channel> <nick>".into());
    };
    let started = Instant::now();
    let mut client = Client::new(Config::new(nick.as_str()));
    loop {
        if let Err(error) = talk(&mut client, address, channel, started) {
            writeln!(stdout(), "{error}")?;
        }
        client.handle_disconnected();
        let mut events = std::iter::from_fn(|| client.poll_event());
        let wait = events.find_map(|event| match event {
            Event::ReconnectAfter { after_ms } => Some(Duration::from_millis(after_ms)),
            _ => None,
        });
        // without a wait there is nothing to retry, such as after a refused login
        let Some(wait) = wait else { return Ok(()) };
        sleep(wait);
    }
}

/// One connection, until it ends.
fn talk(
    client: &mut Client,
    address: &str,
    channel: &str,
    started: Instant,
) -> Result<(), Box<dyn Error>> {
    let mut socket = TcpStream::connect(address)?;
    client.handle_connected(false, now(started)?);
    let mut buffer = [0; 8192];
    loop {
        while let Some(event) = client.poll_event() {
            match event {
                Event::Registered { nick } => {
                    writeln!(stdout(), "registered as {nick}")?;
                    let channel = channel.into();
                    client.send(Command::Join { channel, key: None }, now(started)?);
                }
                Event::ModelChanged {
                    change:
                        ModelChange::MessageAdded {
                            target, message, ..
                        },
                } => {
                    writeln!(stdout(), "{target} <{}> {}", message.sender, message.text)?;
                    if message.text.contains("hello") && !message.own && !message.historical {
                        let hello = Command::Send {
                            id: 1,
                            target,
                            text: format!("hello {}", message.sender).into(),
                            options: SendOptions::default(),
                        };
                        client.send(hello, now(started)?);
                    }
                }
                Event::LinkDead => return Ok(()),
                _ => {}
            }
        }
        while let Some(line) = client.poll_transmit() {
            // when a write fails, what the server said before it hung up still waits to be read
            let _ = socket.write_all(&line);
        }

        let now_ms = now(started)?.monotonic_ms;
        let wait = client
            .poll_timeout()
            .map(|due| due.saturating_sub(now_ms).max(1));
        // macOS refuses a timeout on a connection that is gone, and the read after it still works
        let _ = socket.set_read_timeout(wait.map(Duration::from_millis));
        match socket.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => {
                client.handle_bytes(buffer.get(..length).unwrap_or_default(), now(started)?);
            }
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(error) => Err(error)?,
        }
        client.tick(now(started)?);
    }
}

/// The two clocks the engine wants: one that never goes backward, and the wall clock.
fn now(started: Instant) -> Result<Now, Box<dyn Error>> {
    Ok(Now {
        monotonic_ms: started.elapsed().as_millis().try_into()?,
        unix_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis()
            .try_into()?,
    })
}
