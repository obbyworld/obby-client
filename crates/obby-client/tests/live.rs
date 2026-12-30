//! A smoke test against a real server.
//!
//! Ignored by default: it needs the network, and a test suite that fails when the wifi drops is a
//! test suite people learn to ignore. Name a server that takes TLS connections, and run it
//! deliberately:
//!
//! ```sh
//! OBBY_LIVE_SERVER=irc.example.org:6697 make live
//! ```
//!
//! Everything else in this repository proves the engine against transcripts we wrote. This proves
//! it against a server we did not, which is the only way to find out what a real ObbyIRCd does that
//! our reading of it missed.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use obby_client::{Client, Command, Config, ConnectionPhase, Event, Now, SendOptions};

const CHANNEL: &str = "#obby-client-smoke";

/// Give up rather than hang if the server never answers.
const DEADLINE: Duration = Duration::from_secs(45);

struct Transport {
    connection: rustls::ClientConnection,
    socket: TcpStream,
}

impl Transport {
    fn open() -> Result<Self, Box<dyn std::error::Error>> {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let config = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server = std::env::var("OBBY_LIVE_SERVER")
            .map_err(|_| "set OBBY_LIVE_SERVER to a host and port, such as irc.example.org:6697")?;
        let (host, _) = server
            .split_once(':')
            .ok_or("OBBY_LIVE_SERVER has no port")?;
        let name = host.to_owned().try_into()?;
        let connection = rustls::ClientConnection::new(Arc::new(config), name)?;
        let socket = TcpStream::connect(&server)?;
        socket.set_read_timeout(Some(Duration::from_millis(200)))?;
        Ok(Self { connection, socket })
    }

    /// Move whatever is pending in both directions. Returns the plaintext that arrived.
    fn pump(&mut self, outbound: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        if !outbound.is_empty() {
            self.connection.writer().write_all(outbound)?;
        }
        while self.connection.wants_write() {
            self.connection.write_tls(&mut self.socket)?;
        }
        if self.connection.wants_read() {
            match self.connection.read_tls(&mut self.socket) {
                Ok(0) => return Err("the server closed the connection".into()),
                Ok(_) => {
                    self.connection.process_new_packets()?;
                }
                // the read timeout firing only means nothing arrived yet
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {}
                Err(error) => return Err(error.into()),
            }
        }
        let mut plaintext = Vec::new();
        let _ = self.connection.reader().read_to_end(&mut plaintext);
        Ok(plaintext)
    }
}

fn now(started: Instant) -> Now {
    Now {
        monotonic_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        unix_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0)),
    }
}

/// What the real server said about us, or nothing when the collector never filled a record.
///
/// A 311 is the one numeric every server sends, so an absent host means nothing collected it.
fn describe_whois(client: &Client, nick: &str) -> Option<String> {
    let whois = client.model().whois(&client.isupport().fold(nick))?;
    whois.host.as_ref()?;
    Some(format!(
        "whois: host {:?}, server {:?}, channels {:?}, sessions {:?}",
        whois.host, whois.server, whois.channels, whois.sessions
    ))
}

/// The vendor WHOIS batch and the token mint only exist on a real `ObbyIRCd`, so this is the only
/// place either handler meets the wire it was written against.
fn ask_about_us(client: &mut Client, nick: &str, now: Now) {
    client.send(Command::Whois { nick: nick.into() }, now);
    let service = "FILEHOST".into();
    client.send(Command::GenerateToken { service }, now);
}

fn outbound(client: &mut Client) -> Vec<u8> {
    core::iter::from_fn(|| client.poll_transmit())
        .flatten()
        .collect()
}

#[test]
#[ignore = "needs the network"]
fn registers_joins_and_speaks_to_a_real_server() -> Result<(), Box<dyn std::error::Error>> {
    let nick = format!("obbyrs{}", std::process::id() % 10_000);
    let mut config = Config::new(nick.clone());
    config.alt_nicks = vec![format!("{nick}_"), format!("{nick}__")];

    let mut client = Client::new(config);
    let mut transport = Transport::open()?;
    let started = Instant::now();
    client.handle_connected(true, now(started));

    let mut joined = false;
    let mut said = false;
    let mut whois_done = false;
    let mut caps = Vec::new();

    while started.elapsed() < DEADLINE {
        let inbound = transport.pump(&outbound(&mut client))?;
        let now = now(started);
        client.handle_bytes(&inbound, now);
        client.tick(now);

        while let Some(event) = client.poll_event() {
            match event {
                Event::CapabilitiesAcknowledged { names } => caps.extend(names),
                Event::Registered { nick } => {
                    println!("registered as {nick}");
                    client.send(
                        Command::Join {
                            channel: CHANNEL.into(),
                            key: None,
                        },
                        now,
                    );
                }
                Event::ModelChanged {
                    change: obby_client::ModelChange::ChannelJoined { channel, .. },
                } if channel == CHANNEL => {
                    joined = true;
                    client.send(
                        Command::Send {
                            id: 1,
                            target: CHANNEL.into(),
                            text: "obby-client smoke test".into(),
                            options: SendOptions::default(),
                        },
                        now,
                    );
                }
                Event::ModelChanged {
                    change: obby_client::ModelChange::MessageAdded { target, .. },
                } if target == CHANNEL && !said => {
                    said = true;
                    ask_about_us(&mut client, &nick, now);
                }
                Event::ModelChanged {
                    change: obby_client::ModelChange::WhoisReceived { .. },
                } => whois_done = true,
                Event::AuthToken {
                    service, endpoint, ..
                } => println!("minted a {service} token for {endpoint:?}"),
                Event::ServerReply { severity, code, .. } => {
                    println!("server reply: {severity:?} {code}");
                }
                _ => {}
            }
        }

        if joined && said && whois_done {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    println!("negotiated {} capabilities: {caps:?}", caps.len());
    println!("casemapping {:?}", client.isupport().casemapping());

    assert_eq!(
        client.phase(),
        ConnectionPhase::Registered,
        "registration did not complete within {DEADLINE:?}"
    );
    assert!(joined, "never joined {CHANNEL}");
    assert!(said, "our own message never came back into the model");
    assert!(whois_done, "the WHOIS reply never finished");

    let whois = describe_whois(&client, &nick).expect("the WHOIS collector filled a record");
    println!("{whois}");
    assert_eq!(
        client.dropped_lines(),
        0,
        "the server sent something we could not parse, which is the whole point of running this"
    );

    let channel = client
        .model()
        .channel(&client.isupport().fold(CHANNEL))
        .expect("the channel we joined");
    println!(
        "{} has {} members and {} messages",
        channel.name,
        channel.members.len(),
        channel.log.len()
    );

    let reason = Some("smoke test done".to_string());
    client.send(Command::Quit { reason }, now(started));
    let _ = transport.pump(&outbound(&mut client));
    Ok(())
}
