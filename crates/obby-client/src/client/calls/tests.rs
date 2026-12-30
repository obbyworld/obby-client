//! One call, from joining it to every way it can end, driven the way a host drives it.

use crate::{
    CallEnd, Client, Command, Config, Event, Now, OnOff, VoiceParticipant, VoicePresence,
    VoiceRole, VoiceRoom, VoiceSignal,
};

const ROOM: &str = "^general";

fn feed(client: &mut Client, line: &str) {
    client.handle_bytes(format!("{line}\r\n").as_bytes(), client.clock());
}

fn tick(client: &mut Client, monotonic_ms: u64) {
    client.tick(Now {
        monotonic_ms,
        unix_ms: monotonic_ms,
    });
}

fn sent(client: &mut Client) -> Vec<String> {
    std::iter::from_fn(|| client.poll_transmit())
        .map(|bytes| String::from_utf8_lossy(&bytes).trim_end().to_string())
        .collect()
}

/// Every call event since the last look.
fn heard(client: &mut Client) -> Vec<Event> {
    std::iter::from_fn(|| client.poll_event())
        .filter(|event| {
            matches!(
                event,
                Event::Voice { .. } | Event::CallOfferNeeded { .. } | Event::CallEnded { .. }
            )
        })
        .collect()
}

fn escape(json: &str) -> String {
    json.chars().fold(String::new(), |mut out, c| {
        match c {
            ';' => out.push_str("\\:"),
            ' ' => out.push_str("\\s"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
        out
    })
}

fn unescape(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(':') => out.push(';'),
                Some('s') => out.push(' '),
                Some(c) => out.push(c),
                None => {}
            },
            c => out.push(c),
        }
    }
    out
}

/// A frame the way the server sends it, to our nick or to the channel.
fn frame(client: &mut Client, target: &str, json: &str) {
    let json = escape(json);
    feed(
        client,
        &format!("@obsidianirc/rtc={json} :s TAGMSG {target}"),
    );
}

/// The JSON of every frame we sent.
fn frames(client: &mut Client) -> Vec<serde_json::Value> {
    sent(client)
        .iter()
        .filter_map(|line| line.strip_prefix("@obsidianirc/rtc="))
        .filter_map(|line| line.split_once(' '))
        .map(|(tag, _)| serde_json::from_str(&unescape(tag)).expect("we send valid JSON"))
        .collect()
}

/// A registered client sitting in the voice channel, with no call yet.
fn in_channel() -> Client {
    let mut client = Client::new(Config::new("me"));
    connect(&mut client);
    client
}

fn connect(client: &mut Client) {
    client.handle_connected(true, client.clock());
    feed(client, ":s CAP * LS :message-tags obsidianirc/voice");
    feed(client, ":s CAP * ACK :message-tags obsidianirc/voice");
    feed(client, ":s 001 me :Welcome");
    feed(client, ":s 005 me CHANTYPES=#^$ :are supported");
    for channel in ["^General", "^other", "$stage", "#text"] {
        feed(client, &format!(":me!u@h JOIN {channel}"));
    }
    let _ = (sent(client), heard(client));
}

fn start(client: &mut Client, channel: &str) {
    client.send(
        Command::SendVoiceSignal {
            channel: channel.into(),
            signal: VoiceSignal::Join,
        },
        client.clock(),
    );
}

/// A client in the call, with the first offer asked for and nothing else pending.
fn in_call() -> Client {
    let mut client = in_channel();
    start(&mut client, ROOM);
    frame(
        &mut client,
        "me",
        r#"{"type":"joined","channel":"^General","members":["alice"],"mode":"voice","role":"streamer","streamers":["alice","me"],"turn":{"username":"u","password":"p","urls":["turn:relay.example.org:3478?transport=udp"],"ttl":21600}}"#,
    );
    let _ = (sent(&mut client), heard(&mut client));
    client
}

/// Leave the call and join it again, up to the point where the server has let go of us.
fn restart(client: &mut Client) {
    start(client, ROOM);
    frame(
        client,
        "^General",
        r#"{"type":"presence","member":"me","state":"left","channel":"^General"}"#,
    );
}

fn offer(sdp: &str) -> VoiceSignal {
    VoiceSignal::Offer {
        sdp: sdp.to_string(),
        tracks: None,
    }
}

fn answer(sdp: &str) -> VoiceSignal {
    VoiceSignal::Answer {
        sdp: sdp.to_string(),
        tracks: None,
    }
}

fn room(client: &Client) -> &VoiceRoom {
    client.calls.room().expect("we are in a call")
}

fn person<'a>(client: &'a Client, nick: &str) -> &'a VoiceParticipant {
    room(client)
        .participants
        .values()
        .find(|person| person.nick == nick)
        .expect("they are in the call")
}

/// The one way the call ended, checking that it ended once and is gone.
fn ended(client: &mut Client) -> CallEnd {
    let ends: Vec<CallEnd> = heard(client)
        .into_iter()
        .filter_map(|event| match event {
            Event::CallEnded { reason, .. } => Some(reason),
            _ => None,
        })
        .collect();
    assert_eq!(ends.len(), 1, "a call ends exactly once: {ends:?}");
    assert!(client.calls.room().is_none());
    ends[0].clone()
}

// ------------------------------------------------------------------------- joining

#[test]
fn a_call_is_asked_for_under_the_servers_own_spelling_of_the_channel() {
    let mut client = in_channel();
    start(&mut client, "^GENERAL");
    assert_eq!(
        sent(&mut client),
        [r#"@obsidianirc/rtc={"type":"join","channel":"^General"} TAGMSG ^General"#]
    );
    assert!(!room(&client).joined);
}

#[test]
fn being_first_in_a_call_still_joins_it() {
    let mut client = in_channel();
    start(&mut client, ROOM);
    frame(
        &mut client,
        "me",
        r#"{"type":"joined","channel":"^General","mode":"voice","role":"streamer","streamers":["me"]}"#,
    );
    assert!(room(&client).joined);
    assert_eq!(room(&client).participants.len(), 1);
    assert_eq!(person(&client, "me").mic, Some(OnOff::Off));
}

#[test]
fn signals_to_our_nick_belong_to_the_call_we_started() {
    let mut client = in_channel();
    start(&mut client, ROOM);
    frame(
        &mut client,
        "me",
        r#"{"type":"joined","members":["alice"]}"#,
    );
    let events = heard(&mut client);
    assert!(matches!(
        &events[..],
        [
            Event::Voice { channel, signal: VoiceSignal::Joined { .. } },
            Event::CallOfferNeeded { .. },
        ] if channel == "^General"
    ));
    assert_eq!(room(&client).channel, "^General");
}

#[test]
fn a_call_that_cannot_start_says_why() {
    let mut client = in_channel();
    start(&mut client, "^elsewhere");
    assert_eq!(ended(&mut client), CallEnd::NotInChannel);
    start(&mut client, "#text");
    assert_eq!(ended(&mut client), CallEnd::Unsupported);

    let mut plain = Client::new(Config::new("me"));
    feed(&mut plain, ":s 001 me :Welcome");
    feed(&mut plain, ":s 005 me CHANTYPES=#^$ :are supported");
    feed(&mut plain, ":me!u@h JOIN ^general");
    start(&mut plain, ROOM);
    assert_eq!(ended(&mut plain), CallEnd::Unsupported);
}

#[test]
fn a_refused_join_ends_the_call_with_what_the_server_said() {
    let mut client = in_channel();
    start(&mut client, ROOM);
    frame(&mut client, "me", r#"{"type":"error","error":"room_full"}"#);
    assert_eq!(
        ended(&mut client),
        CallEnd::Refused {
            error: Some("room_full".to_string())
        }
    );

    start(&mut client, ROOM);
    feed(&mut client, ":s 404 me ^General :You need voice (+v)");
    assert!(matches!(ended(&mut client), CallEnd::Refused { .. }));
}

#[test]
fn a_join_nobody_answers_ends_after_half_a_minute() {
    let mut client = in_channel();
    start(&mut client, ROOM);
    tick(&mut client, 29_999);
    assert!(client.calls.room().is_some());
    let _ = frames(&mut client);
    tick(&mut client, 30_000);
    assert_eq!(ended(&mut client), CallEnd::Unanswered);
    assert_eq!(frames(&mut client)[0]["type"], "leave");
}

#[test]
fn a_call_in_another_channel_ends_the_first() {
    let mut client = in_call();
    start(&mut client, "^other");
    let types: Vec<_> = frames(&mut client)
        .iter()
        .map(|frame| (frame["type"].to_string(), frame["channel"].to_string()))
        .collect();
    assert_eq!(
        types,
        [
            (r#""leave""#.to_string(), r#""^General""#.to_string()),
            (r#""join""#.to_string(), r#""^other""#.to_string()),
        ]
    );
    assert!(matches!(
        &heard(&mut client)[..],
        [Event::CallEnded { channel, reason: CallEnd::Left }] if channel == "^General"
    ));
    assert_eq!(room(&client).channel, "^other");
}

fn frame_types(client: &mut Client) -> Vec<String> {
    frames(client)
        .iter()
        .filter_map(|frame| frame["type"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn joining_again_waits_until_the_media_server_has_let_go_of_us() {
    let mut client = in_call();
    start(&mut client, ROOM);
    assert_eq!(frame_types(&mut client), ["leave"]);
    frame(
        &mut client,
        "^General",
        r#"{"type":"presence","member":"me","state":"left"}"#,
    );
    assert_eq!(frame_types(&mut client), ["join"]);
    assert!(
        client.calls.room().is_some(),
        "that was the first call leaving"
    );
}

#[test]
fn joining_again_clears_what_the_media_server_still_has_of_us() {
    let ways_out: [fn(&mut Client); 3] = [
        |client| {
            feed(client, ":op!u@h KICK ^General me :behave");
            feed(client, ":me!u@h JOIN ^General");
        },
        |client| {
            client.handle_disconnected();
            connect(client);
        },
        |client| frame(client, "me", r#"{"type":"joined","channel":"^General"}"#),
    ];
    for (index, out) in ways_out.iter().enumerate() {
        let mut client = in_call();
        out(&mut client);
        assert!(client.calls.room().is_none(), "way out {index}");
        assert_eq!(frames(&mut client), [""; 0], "way out {index}");
        start(&mut client, ROOM);
        assert_eq!(frame_types(&mut client), ["leave"], "way out {index}");
        frame(
            &mut client,
            "^General",
            r#"{"type":"presence","member":"me","state":"left"}"#,
        );
        assert_eq!(frame_types(&mut client), ["join"], "way out {index}");
        assert!(client.calls.room().is_some(), "way out {index}");
    }
}

#[test]
fn a_call_that_cannot_start_leaves_the_one_we_are_in_alone() {
    let mut client = in_call();
    start(&mut client, "^elsewhere");
    assert!(matches!(
        &heard(&mut client)[..],
        [Event::CallEnded { channel, reason: CallEnd::NotInChannel }] if channel == "^elsewhere"
    ));
    assert_eq!(frames(&mut client), [""; 0]);
    assert!(room(&client).joined);

    feed(&mut client, ":s CAP me DEL :obsidianirc/voice");
    start(&mut client, ROOM);
    assert_eq!(ended(&mut client), CallEnd::Unsupported);
}

#[test]
fn a_leave_the_media_server_never_confirms_holds_the_next_join_for_a_moment_only() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: VoiceSignal::Leave,
        },
        client.clock(),
    );
    start(&mut client, ROOM);
    assert_eq!(frame_types(&mut client), ["leave"]);
    tick(&mut client, 1_999);
    assert_eq!(frames(&mut client), [""; 0]);
    tick(&mut client, 2_000);
    assert_eq!(frame_types(&mut client), ["join"]);
    let _ = heard(&mut client);
    tick(&mut client, 32_000);
    assert_eq!(ended(&mut client), CallEnd::Unanswered);
}

// ------------------------------------------------------------------------- who may signal

#[test]
fn only_the_server_can_signal() {
    let mut client = in_call();
    let before = room(&client).clone();
    for line in [
        r#"@obsidianirc/rtc={"type":"presence","member":"eve","state":"joined"} :eve!u@h TAGMSG ^General"#,
        r#"@obsidianirc/rtc={"type":"presence","member":"eve","state":"joined"} :s!u@h TAGMSG ^General"#,
        r#"@obsidianirc/rtc={"type":"presence","member":"eve","state":"joined"} :other.server TAGMSG ^General"#,
        r#"@+obsidianirc/rtc={"type":"presence","member":"eve","state":"joined"} :s TAGMSG ^General"#,
        r#"@batch=h;obsidianirc/rtc={"type":"presence","member":"eve","state":"joined"} :s TAGMSG ^General"#,
    ] {
        feed(&mut client, line);
        assert_eq!(room(&client), &before, "{line}");
    }
    assert_eq!(heard(&mut client), []);
}

#[test]
fn a_signal_with_no_call_of_ours_behind_it_has_no_effect() {
    let mut client = in_channel();
    frame(
        &mut client,
        "^General",
        r#"{"type":"presence","member":"alice","state":"joined"}"#,
    );
    frame(
        &mut client,
        "me",
        r#"{"type":"joined","members":["alice"]}"#,
    );
    frame(&mut client, "me", r#"{"type":"offer","sdp":"v=0"}"#);
    assert!(client.calls.room().is_none());
    assert_eq!(heard(&mut client), []);
}

#[test]
fn a_signal_for_another_channel_has_no_effect_on_our_call() {
    let mut client = in_call();
    let before = room(&client).clone();
    frame(
        &mut client,
        "^other",
        r#"{"type":"presence","member":"eve","state":"joined"}"#,
    );
    frame(
        &mut client,
        "^General",
        r#"{"type":"presence","member":"eve","state":"joined","channel":"^other"}"#,
    );
    frame(
        &mut client,
        "me",
        r#"{"type":"joined","members":["eve"],"channel":"^other"}"#,
    );
    frame(&mut client, "^General", r#"{"type":"offer","sdp":"v=0"}"#);
    assert_eq!(room(&client), &before);
    assert_eq!(heard(&mut client), []);
}

#[test]
fn signalling_is_never_a_message_in_the_channel() {
    let mut client = in_call();
    frame(
        &mut client,
        "^General",
        r#"{"type":"presence","member":"alice","state":"on","kind":"mic"}"#,
    );
    let key = client.isupport().fold(ROOM);
    let channel = client.model().channel(&key).expect("we are in it");
    assert_eq!(channel.log.len(), 0);
}

#[test]
fn a_frame_we_cannot_read_is_counted_and_leaves_the_call_alone() {
    let mut client = in_call();
    let before = client.dropped_lines();
    let ours_to_send = r#"{"type":"mic","state":"on"}"#;
    for (index, json) in ["not-json", r#"{"type":"nonsense"}"#, ours_to_send]
        .into_iter()
        .enumerate()
    {
        frame(&mut client, "^General", json);
        assert_eq!(client.dropped_lines(), before + index as u64 + 1, "{json}");
    }
    assert!(client.calls.room().is_some());
}

// ------------------------------------------------------------------------- who is in it

#[test]
fn people_who_were_there_before_us_are_listed_with_what_the_server_has_not_said() {
    let client = in_call();
    let alice = person(&client, "alice");
    assert_eq!(alice.role, VoiceRole::Publisher);
    assert_eq!(
        alice.mic, None,
        "the server never says who was unmuted already"
    );
    assert_eq!(person(&client, "me").mic, Some(OnOff::Off));
}

#[test]
fn everyone_listening_to_a_stream_is_in_the_roster() {
    let mut client = in_channel();
    start(&mut client, "$stage");
    frame(
        &mut client,
        "me",
        r#"{"type":"joined","channel":"$stage","members":["alice","bob"],"mode":"stream","role":"viewer","streamers":["alice"]}"#,
    );
    assert_eq!(person(&client, "alice").role, VoiceRole::Publisher);
    assert_eq!(person(&client, "bob").role, VoiceRole::Viewer);
    assert_eq!(person(&client, "me").role, VoiceRole::Viewer);

    frame(
        &mut client,
        "$stage",
        r#"{"type":"role","member":"bob","role":"streamer","channel":"$stage"}"#,
    );
    assert_eq!(person(&client, "bob").role, VoiceRole::Publisher);
}

#[test]
fn each_toggle_shows_on_the_person_who_made_it() {
    let mut client = in_call();
    for kind in ["mic", "video", "screen", "hand", "deaf"] {
        frame(
            &mut client,
            "^General",
            &format!(r#"{{"type":"presence","member":"alice","state":"on","kind":"{kind}"}}"#),
        );
    }
    frame(
        &mut client,
        "^General",
        r#"{"type":"presence","member":"alice","state":"speaking","kind":"speaking"}"#,
    );
    let alice = person(&client, "alice");
    for toggle in [alice.mic, alice.video, alice.screen, alice.hand, alice.deaf] {
        assert_eq!(toggle, Some(OnOff::On));
    }
    assert_eq!(alice.speaking, OnOff::On);
}

#[test]
fn a_state_we_do_not_know_keeps_the_person_visible() {
    let mut client = in_call();
    for member in ["alice", "carol"] {
        frame(
            &mut client,
            "^General",
            &format!(r#"{{"type":"presence","member":"{member}","state":"levitating"}}"#),
        );
        assert_eq!(person(&client, member).nick, member);
    }
    assert!(heard(&mut client).iter().all(|event| matches!(
        event,
        Event::Voice {
            signal: VoiceSignal::Presence {
                state: VoicePresence::Unknown,
                ..
            },
            ..
        }
    )));
}

#[test]
fn joined_replaces_the_roster() {
    let mut client = in_call();
    restart(&mut client);
    frame(
        &mut client,
        "me",
        r#"{"type":"joined","channel":"^General","members":["bob"]}"#,
    );
    let mut nicks: Vec<&str> = room(&client)
        .participants
        .values()
        .map(|person| person.nick.as_str())
        .collect();
    nicks.sort_unstable();
    assert_eq!(nicks, ["bob", "me"]);
}

#[test]
fn one_person_under_two_spellings_is_one_person() {
    let mut client = in_call();
    frame(
        &mut client,
        "^General",
        r#"{"type":"presence","member":"ALICE","state":"on","kind":"mic"}"#,
    );
    assert_eq!(room(&client).participants.len(), 2);
    assert_eq!(person(&client, "alice").mic, Some(OnOff::On));
}

#[test]
fn a_flood_of_made_up_people_stops_growing_the_roster() {
    let mut client = in_call();
    for index in 0..3_000 {
        frame(
            &mut client,
            "^General",
            &format!(r#"{{"type":"presence","member":"n{index}","state":"joined"}}"#),
        );
    }
    assert_eq!(room(&client).participants.len(), 1_000);
}

// ------------------------------------------------------------------------- track hints and TURN

#[test]
fn one_bad_track_hint_never_loses_the_rest() {
    let mut client = in_call();
    frame(
        &mut client,
        "me",
        r#"{"type":"offer","sdp":"v=0","tracks":[{"track_id":"t1","member":"alice","kind":"audio"},{"track_id":7},"junk",{"track_id":"t2","mid":"3","member":"alice","kind":"video"}]}"#,
    );
    let tracks = &room(&client).tracks;
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].track_id, "t1");
    assert_eq!(tracks[0].mid, None);
    assert_eq!(tracks[1].mid.as_deref(), Some("3"));
    assert_eq!(tracks[1].kind, "video");
}

fn turn_urls(urls: &str) -> Option<Vec<String>> {
    let mut client = in_channel();
    start(&mut client, ROOM);
    frame(
        &mut client,
        "me",
        &format!(r#"{{"type":"joined","turn":{{"username":"u","password":"p","urls":{urls}}}}}"#),
    );
    let kept = room(&client).turn.as_ref().map(|turn| turn.urls.clone());
    let told = heard(&mut client)
        .into_iter()
        .find_map(|event| match event {
            Event::Voice {
                signal: VoiceSignal::Joined { turn, .. },
                ..
            } => Some(turn.map(|turn| turn.urls)),
            _ => None,
        });
    assert_eq!(told, Some(kept.clone()), "the event and the read agree");
    kept
}

#[test]
fn only_a_well_formed_relay_reaches_the_host() {
    assert_eq!(
        turn_urls(
            r#"["turn:192.168.1.1:3478","stun:stun.example.org","https://example.org","turn:a b"]"#
        ),
        Some(vec![
            "turn:192.168.1.1:3478".to_string(),
            "stun:stun.example.org".to_string()
        ])
    );
    assert_eq!(turn_urls(r#"["https://example.org"]"#), None);
}

#[test]
fn the_relay_password_never_reaches_a_log() {
    let client = in_call();
    let turn = room(&client).turn.clone().expect("the server sent some");
    assert_eq!(turn.password.expose(), "p");
    assert!(format!("{turn:?}").contains("redacted"));
}

// ------------------------------------------------------------------------- every way out

#[test]
fn each_way_out_of_the_channel_ends_the_call_once() {
    let cases: [(&str, CallEnd); 6] = [
        (
            ":op!u@h KICK ^General me :behave",
            CallEnd::Kicked {
                by: Some("op".to_string()),
                reason: Some("behave".to_string()),
            },
        ),
        (":me!u@h PART ^general", CallEnd::Parted),
        (":me!u@h QUIT :bye", CallEnd::Quit),
        (
            ":op!u@h RENAME ^general ^lounge :moved",
            CallEnd::ChannelRenamed {
                to: "^lounge".to_string(),
            },
        ),
        (":me!u@h NICK myself", CallEnd::NickChanged),
        (
            r#"@obsidianirc/rtc={"type":"presence","member":"me","state":"left"} :s TAGMSG ^General"#,
            CallEnd::Removed,
        ),
    ];
    for (line, reason) in cases {
        let mut client = in_call();
        feed(&mut client, line);
        assert_eq!(ended(&mut client), reason, "{line}");
        assert_eq!(
            frames(&mut client),
            [""; 0],
            "{line}: nothing is left to leave"
        );
        client.handle_disconnected();
        assert_eq!(heard(&mut client), [], "{line}: it already ended");
    }
}

#[test]
fn someone_elses_exit_leaves_our_call_alone() {
    let mut client = in_call();
    for line in [
        ":op!u@h KICK ^General alice :behave",
        ":op!u@h KICK ^other me :behave",
        ":alice!u@h PART ^General",
        ":alice!u@h NICK alicia",
        ":me!u@h PART ^other",
        ":op!u@h RENAME #text #words :moved",
        ":s 404 me ^General :You need voice (+v)",
    ] {
        feed(&mut client, line);
        assert!(client.calls.room().is_some(), "{line}");
    }
}

#[test]
fn a_replayed_kick_leaves_the_live_call_alone() {
    let mut client = in_call();
    feed(&mut client, ":s BATCH +h chathistory ^General");
    feed(&mut client, "@batch=h :op!u@h KICK ^General me :last week");
    feed(&mut client, ":s BATCH -h");
    assert!(client.calls.room().is_some());
}

#[test]
fn a_dropped_connection_ends_the_call_and_nothing_rejoins_it() {
    let mut client = in_call();
    client.handle_disconnected();
    assert_eq!(ended(&mut client), CallEnd::Disconnected);

    client.handle_connected(true, client.clock());
    feed(&mut client, ":s CAP * LS :obsidianirc/voice");
    feed(&mut client, ":s CAP * ACK :obsidianirc/voice");
    feed(&mut client, ":s 001 me :Welcome");
    feed(&mut client, ":me!u@h JOIN ^General");
    assert_eq!(frames(&mut client), [""; 0]);
    frame(
        &mut client,
        "me",
        r#"{"type":"joined","channel":"^General","members":["alice"]}"#,
    );
    assert!(client.calls.room().is_none());
}

#[test]
fn a_kill_ends_the_call_with_the_connection_it_cuts() {
    let mut client = in_call();
    feed(&mut client, ":oper!u@h KILL me :spam");
    feed(
        &mut client,
        "ERROR :Closing Link: me (Killed (oper (spam)))",
    );
    client.handle_disconnected();
    assert_eq!(ended(&mut client), CallEnd::Disconnected);
}

#[test]
fn leaving_and_quitting_end_the_call_at_once() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: VoiceSignal::Leave,
        },
        client.clock(),
    );
    assert_eq!(ended(&mut client), CallEnd::Left);
    assert_eq!(frames(&mut client)[0]["type"], "leave");

    let mut client = in_call();
    client.send(Command::Quit { reason: None }, client.clock());
    assert_eq!(ended(&mut client), CallEnd::Quit);
}

#[test]
fn another_session_of_ours_joining_the_call_takes_it_over() {
    let mut client = in_call();
    frame(
        &mut client,
        "me",
        r#"{"type":"joined","channel":"^General","members":["alice"]}"#,
    );
    assert_eq!(ended(&mut client), CallEnd::TakenOver);
    assert_eq!(
        frames(&mut client),
        [""; 0],
        "a leave would end the call the other session just joined"
    );
}

#[test]
fn a_call_that_ended_sends_nothing_more() {
    let mut client = in_call();
    feed(&mut client, ":op!u@h KICK ^General me :behave");
    let _ = heard(&mut client);
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: VoiceSignal::Mic { state: OnOff::On },
        },
        client.clock(),
    );
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("v=0"),
        },
        client.clock(),
    );
    client.send(
        Command::RequestCallOffer {
            channel: ROOM.into(),
        },
        client.clock(),
    );
    assert_eq!(frames(&mut client), [""; 0]);
    assert_eq!(heard(&mut client), []);
}

// ------------------------------------------------------------------------- offers and answers

fn asks_for_an_offer(client: &mut Client) -> bool {
    heard(client)
        .iter()
        .any(|event| matches!(event, Event::CallOfferNeeded { .. }))
}

#[test]
fn one_offer_is_in_flight_at_a_time_and_the_next_waits_for_its_answer() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("first"),
        },
        client.clock(),
    );
    client.send(
        Command::RequestCallOffer {
            channel: ROOM.into(),
        },
        client.clock(),
    );
    client.send(
        Command::RequestCallOffer {
            channel: ROOM.into(),
        },
        client.clock(),
    );
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("too early"),
        },
        client.clock(),
    );
    let sent = frames(&mut client);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["sdp"], "first");
    assert!(!asks_for_an_offer(&mut client));

    frame(&mut client, "me", r#"{"type":"answer","sdp":"v=0"}"#);
    let events = heard(&mut client);
    assert!(matches!(
        &events[..],
        [
            Event::Voice {
                signal: VoiceSignal::Answer { .. },
                ..
            },
            Event::CallOfferNeeded { .. }
        ]
    ));
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("second"),
        },
        client.clock(),
    );
    assert_eq!(frames(&mut client)[0]["sdp"], "second");
    frame(&mut client, "me", r#"{"type":"answer","sdp":"v=0"}"#);
    assert!(!asks_for_an_offer(&mut client), "nothing else was waiting");
    client.send(
        Command::RequestCallOffer {
            channel: ROOM.into(),
        },
        client.clock(),
    );
    assert!(asks_for_an_offer(&mut client));
}

#[test]
fn when_both_sides_offer_ours_gives_way_and_goes_again() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("ours"),
        },
        client.clock(),
    );
    let _ = frames(&mut client);

    frame(&mut client, "me", r#"{"type":"offer","sdp":"theirs"}"#);
    let events = heard(&mut client);
    assert!(matches!(
        &events[..],
        [Event::Voice {
            signal: VoiceSignal::Offer { .. },
            ..
        }]
    ));
    // the server refuses the offer of ours that met its own, which is no news to the host
    frame(
        &mut client,
        "me",
        r#"{"type":"error","error":"set_remote: InvalidModificationError"}"#,
    );
    assert_eq!(heard(&mut client), []);

    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: answer("our answer"),
        },
        client.clock(),
    );
    assert_eq!(frames(&mut client)[0]["type"], "answer");
    assert!(asks_for_an_offer(&mut client));
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("again"),
        },
        client.clock(),
    );
    assert_eq!(frames(&mut client)[0]["sdp"], "again");
}

#[test]
fn an_offer_that_arrives_while_the_host_makes_one_goes_first() {
    let mut client = in_call();
    frame(&mut client, "me", r#"{"type":"offer","sdp":"theirs"}"#);
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("made too late"),
        },
        client.clock(),
    );
    assert_eq!(frames(&mut client), [""; 0]);
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: answer("ours"),
        },
        client.clock(),
    );
    assert_eq!(frames(&mut client).len(), 1);
    assert!(asks_for_an_offer(&mut client));
}

#[test]
fn an_answer_nobody_asked_for_goes_nowhere_in_either_direction() {
    let mut client = in_call();
    frame(&mut client, "me", r#"{"type":"answer","sdp":"v=0"}"#);
    assert_eq!(heard(&mut client), []);
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: answer("v=0"),
        },
        client.clock(),
    );
    assert_eq!(frames(&mut client), [""; 0]);
}

#[test]
fn a_refused_offer_is_reported_and_frees_the_next_one() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("bad"),
        },
        client.clock(),
    );
    client.send(
        Command::RequestCallOffer {
            channel: ROOM.into(),
        },
        client.clock(),
    );
    frame(
        &mut client,
        "me",
        r#"{"type":"error","error":"set_remote: failed to unmarshal SDP"}"#,
    );
    assert!(matches!(
        &heard(&mut client)[..],
        [
            Event::Voice {
                signal: VoiceSignal::Error { .. },
                ..
            },
            Event::CallOfferNeeded { .. }
        ]
    ));
}

#[test]
fn a_call_the_media_server_forgot_is_over() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("v=0"),
        },
        client.clock(),
    );
    frame(
        &mut client,
        "me",
        r#"{"type":"error","error":"not_in_room"}"#,
    );
    assert_eq!(ended(&mut client), CallEnd::Removed);
}

#[test]
fn an_offer_nobody_answers_ends_the_call() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("v=0"),
        },
        client.clock(),
    );
    tick(&mut client, 119_999);
    assert!(client.calls.room().is_some());
    tick(&mut client, 120_000);
    assert_eq!(ended(&mut client), CallEnd::Unanswered);
}

#[test]
fn an_offer_in_many_parts_has_as_long_for_each_of_them() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer(&"x".repeat(20_000)),
        },
        client.clock(),
    );
    assert_eq!(frames(&mut client).len(), 3);
    tick(&mut client, 359_999);
    assert!(client.calls.room().is_some());
    tick(&mut client, 360_000);
    assert_eq!(ended(&mut client), CallEnd::Unanswered);
}

#[test]
fn an_error_about_something_else_leaves_our_offer_waiting_for_its_answer() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("v=0"),
        },
        client.clock(),
    );
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: VoiceSignal::Promote {
                target: "alice".to_string(),
            },
        },
        client.clock(),
    );
    frame(
        &mut client,
        "me",
        r#"{"type":"error","error":"not_streamer"}"#,
    );
    let _ = heard(&mut client);
    frame(&mut client, "me", r#"{"type":"answer","sdp":"v=0"}"#);
    assert!(matches!(
        &heard(&mut client)[..],
        [Event::Voice {
            signal: VoiceSignal::Answer { .. },
            ..
        }]
    ));
}

#[test]
fn candidates_wait_for_the_description_they_belong_to() {
    let candidate = r#"{"type":"ice","cand":"candidate:1","mid":"0","mlineidx":0}"#;
    let ours = VoiceSignal::Ice {
        cand: "candidate:2".to_string(),
        mid: Some("0".to_string()),
        mlineidx: Some(0),
    };
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: ours,
        },
        client.clock(),
    );
    frame(&mut client, "me", candidate);
    assert_eq!(frames(&mut client), [""; 0]);
    assert_eq!(heard(&mut client), []);

    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer("v=0"),
        },
        client.clock(),
    );
    let types: Vec<_> = frames(&mut client)
        .iter()
        .map(|frame| frame["type"].to_string())
        .collect();
    assert_eq!(types, [r#""offer""#, r#""ice""#]);

    frame(&mut client, "me", r#"{"type":"answer","sdp":"v=0"}"#);
    assert!(matches!(
        &heard(&mut client)[..],
        [
            Event::Voice {
                signal: VoiceSignal::Answer { .. },
                ..
            },
            Event::Voice {
                signal: VoiceSignal::Ice { .. },
                ..
            }
        ]
    ));
}

// ------------------------------------------------------------------------- large signals

#[test]
fn an_offer_larger_than_a_line_crosses_in_lines_the_server_takes() {
    let sdp = "a=fmtp:111 minptime=10; \\useinband \"fec\" 👍\r\n".repeat(900);
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer(&sdp),
        },
        client.clock(),
    );
    let lines = sent(&mut client);
    assert!(lines.len() > 1);
    let mut joined = String::new();
    for (index, line) in lines.iter().enumerate() {
        let tags = line.find(' ').expect("the tags end at a space") + 1;
        assert!(tags <= 7_800, "the tags of part {index} take {tags} bytes");
        let tag = &line["@obsidianirc/rtc=".len()..tags - 1];
        let part: serde_json::Value = serde_json::from_str(&unescape(tag)).expect("valid JSON");
        assert_eq!(part["seq"], index);
        assert_eq!(part["total"], lines.len());
        joined.push_str(part["sdp"].as_str().expect("every part carries a slice"));
    }
    assert_eq!(joined, sdp);
}

#[test]
fn a_description_too_large_for_the_server_is_reported_and_never_half_sent() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.into(),
            signal: offer(&"x".repeat(600_000)),
        },
        client.clock(),
    );
    assert_eq!(sent(&mut client), [""; 0]);
    assert!(matches!(
        &heard(&mut client)[..],
        [Event::Voice {
            signal: VoiceSignal::Error { .. },
            ..
        }]
    ));
}

#[test]
fn two_runs_never_give_their_parts_the_same_id() {
    let ids: Vec<_> = [1_000, 2_000]
        .into_iter()
        .map(|started_at| {
            let mut client = in_call();
            tick(&mut client, started_at);
            client.send(
                Command::SendVoiceSignal {
                    channel: ROOM.into(),
                    signal: offer(&"x".repeat(20_000)),
                },
                client.clock(),
            );
            frames(&mut client)[0]["id"].clone()
        })
        .collect();
    assert_ne!(ids[0], ids[1]);
}

fn part(seq: u32, total: u32, sdp: &str) -> String {
    format!(
        r#"{{"type":"offer","sdp":"{sdp}","id":"abc","seq":{seq},"total":{total},"tracks":[{{"track_id":"t{seq}","member":"alice","kind":"audio"}}]}}"#
    )
}

#[test]
fn an_offer_in_parts_reaches_the_host_whole() {
    let mut client = in_call();
    frame(&mut client, "me", &part(1, 3, "b"));
    frame(&mut client, "me", &part(0, 3, "a"));
    frame(&mut client, "me", &part(0, 3, "a"));
    assert_eq!(heard(&mut client), []);
    frame(&mut client, "me", &part(2, 3, "c"));
    let events = heard(&mut client);
    let [
        Event::Voice {
            signal: VoiceSignal::Offer { sdp, tracks },
            ..
        },
    ] = &events[..]
    else {
        panic!("one whole offer: {events:?}");
    };
    assert_eq!(sdp, "abc");
    let tracks = tracks.as_ref().expect("the first part carries the hints");
    assert_eq!(tracks[0].track_id, "t0");
}

#[test]
fn an_offer_in_parts_survives_the_host_sleeping_through_the_middle_of_it() {
    let mut client = in_call();
    frame(&mut client, "me", &part(0, 2, "a"));
    tick(&mut client, 86_400_000);
    frame(&mut client, "me", &part(1, 2, "b"));
    assert_eq!(heard(&mut client).len(), 1);
}

#[test]
fn parts_die_with_the_call_they_came_in() {
    let mut client = in_call();
    frame(&mut client, "me", &part(0, 2, "a"));
    restart(&mut client);
    frame(&mut client, "me", r#"{"type":"joined"}"#);
    let _ = heard(&mut client);
    frame(&mut client, "me", &part(1, 2, "b"));
    assert_eq!(heard(&mut client), []);
}

#[test]
fn a_command_object_reaches_the_same_call() {
    let mut client = in_call();
    client.send(
        Command::SendVoiceSignal {
            channel: ROOM.to_string(),
            signal: VoiceSignal::Mic { state: OnOff::On },
        },
        client.clock(),
    );
    assert_eq!(
        sent(&mut client),
        [r#"@obsidianirc/rtc={"type":"mic","state":"on"} TAGMSG ^General"#]
    );
}
