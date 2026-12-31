//! What our rank lets us do in a channel, and what we say when servers differ.

use super::{hear, registered};
use obby_client::{Allowed, Client, MemberDetails, TargetSummary};

use Allowed::{No, Unknown, Yes};

/// A client in `#obby` with this prefix, together with bob, who has another.
fn ranked(ours: &str, theirs: &str) -> Client {
    let mut client = registered("draft/message-redaction");
    hear(
        &mut client,
        &[
            ":s 005 me PREFIX=(Yqaohv)!~&@%+ CHANMODES=beI,k,l,imnpst :are supported",
            ":me!u@h JOIN #obby",
            &format!(":s 353 me = #obby :{ours}me {theirs}bob"),
            ":s 324 me #obby +",
        ],
    );
    client
}

fn obby(client: &Client) -> TargetSummary {
    client.targets().remove(0)
}

fn bob(client: &Client) -> MemberDetails {
    client.member("#obby", "BOB").expect("bob is there")
}

#[test]
fn a_rank_acts_on_the_ones_below_it() {
    for (ours, no_rank, voice, halfop, op, admin, owner) in [
        ("", No, No, No, No, No, No),
        ("+", No, No, No, No, No, No),
        ("%", Yes, Yes, No, No, No, No),
        ("@", Yes, Yes, Yes, Yes, No, No),
        ("&", Yes, Yes, Yes, Yes, No, No),
        ("~", Yes, Yes, Yes, Yes, Yes, Yes),
        ("!", Unknown, Unknown, Unknown, Unknown, Unknown, Unknown),
    ] {
        let kicks = ["", "+", "%", "@", "&", "~"];
        let may_kick = kicks.map(|theirs| bob(&ranked(ours, theirs)).may_kick);
        assert_eq!(
            may_kick,
            [no_rank, voice, halfop, op, admin, owner],
            "{ours}"
        );

        let ranks = bob(&ranked(ours, "")).ranks;
        let known: Vec<_> = ranks.iter().skip(1).map(|rank| rank.may_change).collect();
        assert_eq!(known, [owner, admin, op, halfop, voice], "{ours}");
        assert_eq!((ranks[1].mode, ranks[1].prefix), ('q', '~'));
    }
    // nobody but the server knows what a rank of its own allows
    assert_eq!(bob(&ranked("@", "!")).may_kick, Unknown);
    assert_eq!(bob(&ranked("+", "!")).may_kick, No);
}

#[test]
fn a_ban_needs_the_modes_and_somebody_we_may_kick() {
    for (ours, theirs, may_ban) in [
        ("", "", No),
        ("%", "", Unknown),
        ("%", "@", No),
        ("@", "@", Yes),
        ("@", "~", No),
    ] {
        assert_eq!(
            bob(&ranked(ours, theirs)).may_ban,
            may_ban,
            "{ours}{theirs}"
        );
    }
}

#[test]
fn what_we_may_do_in_a_channel_follows_its_modes_and_our_rank() {
    let rights = |client: &Client| {
        let channel = obby(client);
        [
            channel.may_set_topic,
            channel.may_change_modes,
            channel.may_invite,
            channel.may_delete_others,
        ]
    };
    for (ours, open, closed) in [
        ("", [Yes, No, Unknown, No], [No, No, No, No]),
        ("+", [Yes, No, Unknown, No], [No, No, No, No]),
        (
            "%",
            [Yes, Unknown, Unknown, No],
            [Yes, Unknown, Unknown, No],
        ),
        ("@", [Yes, Yes, Yes, Unknown], [Yes, Yes, Yes, Unknown]),
        ("!", [Yes, Unknown, Unknown, Unknown], [Unknown; 4]),
    ] {
        let mut client = ranked(ours, "");
        assert_eq!(rights(&client), open, "{ours}");
        hear(&mut client, &[":s MODE #obby +ti"]);
        assert_eq!(rights(&client), closed, "{ours}");
    }
    let mut client = ranked("@", "");
    hear(&mut client, &[":s CAP me DEL :draft/message-redaction"]);
    assert_eq!(obby(&client).may_delete_others, No);
    hear(&mut client, &[":bob!u@h PRIVMSG me :hi"]);
    let private = client.targets().remove(1);
    assert!(private.may_write);
    assert_eq!(private.may_set_topic, No);
}

#[test]
fn an_operator_of_the_server_may_get_around_the_rules() {
    let mut client = ranked("", "@");
    hear(&mut client, &[":me MODE me +o", ":s MODE #obby +t"]);
    assert_eq!(bob(&client).may_kick, Unknown);
    assert_eq!(bob(&client).may_ban, Unknown);
    assert_eq!(obby(&client).may_set_topic, Unknown);
}

#[test]
fn nobody_acts_on_themselves_or_in_a_channel_they_left() {
    let mut client = ranked("~", "");
    let me = client.member("#obby", "me").expect("we are there");
    assert_eq!((me.may_kick, me.may_ban), (No, No));
    assert!(me.ranks.iter().all(|rank| rank.may_change == No));
    assert_eq!(me.member.prefixes, "~");
    assert!(client.member("#obby", "carol").is_none());

    client.handle_disconnected();
    assert!(client.member("#obby", "bob").is_none());
    assert_eq!(obby(&client).may_set_topic, No);
}

#[test]
fn a_topic_is_ours_to_set_only_when_we_know_the_modes_or_our_rank_is_enough() {
    let joined = |ours: &str| {
        let mut client = registered("draft/named-modes");
        hear(
            &mut client,
            &[
                ":s 005 me PREFIX=(Yqaohv)!~&@%+ CHANMODES=beI,k,l,imnpst :are supported",
                ":me!u@h JOIN #obby",
                &format!(":s 353 me = #obby :{ours}me bob"),
            ],
        );
        client
    };
    for (ours, untold) in [("", Unknown), ("+", Unknown), ("%", Yes), ("!", Unknown)] {
        let mut client = joined(ours);
        assert_eq!(obby(&client).may_set_topic, untold, "{ours}");
        // one mode that changes says nothing of the others
        hear(&mut client, &[":s MODE #obby +n"]);
        assert_eq!(obby(&client).may_set_topic, untold, "{ours}");
        hear(&mut client, &[":s 324 me #obby +n"]);
        assert_eq!(obby(&client).may_set_topic, Yes, "{ours}");
    }
    let mut client = joined("");
    hear(&mut client, &[":s 324 me #obby +n"]);
    client.handle_disconnected();
    super::register(&mut client, "");
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    assert_eq!(obby(&client).may_set_topic, Unknown);
}
