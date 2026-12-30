//! Who we watch for coming online.

use super::{NOW, hear, register, registered, written};
use obby_client::{Client, Command, Config};

fn watch(client: &mut Client, nicks: &[&str]) {
    let nicks = nicks.iter().map(ToString::to_string).collect();
    client.command(Command::WatchNicks { nicks }, NOW);
}

fn watched(client: &Client) -> Vec<(String, bool)> {
    let watched = client.state().watched.into_iter();
    watched
        .map(|watched| (watched.nick, watched.online))
        .collect()
}

#[test]
fn a_new_connection_watches_the_nicks_the_way_the_user_spells_them() {
    let mut client = registered("");
    watch(&mut client, &["Bob[x]"]);
    client.handle_disconnected();
    written(&mut client);
    client.handle_connected(true, NOW);
    hear(&mut client, &[":s 001 me :Welcome"]);
    assert!(written(&mut client).contains(&"MONITOR + Bob[x]".to_owned()));
    assert_eq!(watched(&client), [("Bob[x]".to_owned(), false)]);
}

#[test]
fn people_we_watch_are_as_many_as_the_server_tells_apart() {
    for (casemapping, expected) in [
        ("ascii", vec![("bob[", true), ("bob{", false)]),
        ("rfc1459", vec![("bob[", true)]),
    ] {
        let mut client = Client::new(Config::new("me"));
        watch(&mut client, &["bob[", "bob{"]);
        register(&mut client, "");
        assert!(written(&mut client).contains(&"MONITOR + bob[,bob{".to_owned()));
        let isupport = format!(":s 005 me CASEMAPPING={casemapping} MONITOR=100 :are supported");
        hear(&mut client, &[":s 730 me :BOB[!u@h", &isupport]);
        let expected: Vec<(String, bool)> = expected
            .into_iter()
            .map(|(nick, online)| (nick.to_owned(), online))
            .collect();
        assert_eq!(watched(&client), expected, "{casemapping}");
    }
}
