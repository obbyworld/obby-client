//! Chats, as a host drives them: lines in, lines and events out.

#![cfg(test)]

mod abilities;
#[cfg(feature = "obby")]
mod bot_commands;
mod channels;
mod clocks;
mod coming_back;
mod edits;
mod forgetting;
mod history;
mod limits;
mod messages;
mod moderation;
mod operators;
mod paging;
mod pushed;
mod rights;
mod sending;
mod typing;
mod unread;
mod watching;

use obby_client::{Client, Command, Config, Event, Now};

const NOW: Now = Now {
    monotonic_ms: 0,
    unix_ms: 0,
};

/// A client that holds these capabilities, with nothing left to read or write.
fn registered(caps: &str) -> Client {
    let mut client = Client::new(Config::new("me"));
    register(&mut client, caps);
    written(&mut client);
    client
}

fn register(client: &mut Client, caps: &str) {
    client.handle_connected(true, NOW);
    hear(
        client,
        &[
            &format!(":s CAP * LS :{caps}"),
            &format!(":s CAP * ACK :{caps}"),
        ],
    );
    written(client);
    // the server answers what we ask before we join our channels
    hear(
        client,
        &[":s 001 me :Welcome", ":s PONG s :obby-caught-up-0"],
    );
}

fn hear(client: &mut Client, lines: &[&str]) -> Vec<Event> {
    hear_at(client, NOW, lines)
}

fn hear_at(client: &mut Client, now: Now, lines: &[&str]) -> Vec<Event> {
    for line in lines {
        client.handle_bytes(format!("{line}\r\n").as_bytes(), now);
    }
    core::iter::from_fn(|| client.poll_event()).collect()
}

fn written(client: &mut Client) -> Vec<String> {
    core::iter::from_fn(|| client.poll_transmit())
        .map(|line| String::from_utf8_lossy(&line).trim_end().to_string())
        .collect()
}

/// Let go of a conversation whose reader saw all of it.
fn letting_go(client: &Client, nick: &str) -> Command {
    let targets = client.targets().into_iter();
    let mut held = targets.filter(|target| target.name.eq_ignore_ascii_case(nick));
    Command::ForgetConversation {
        nick: nick.into(),
        newest: held.next().and_then(|target| target.newest),
    }
}
