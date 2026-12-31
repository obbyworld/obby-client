//! What bots offer, and running it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use obby_client::{
    Bot, BotCommand, BotOptionKind, BotOptionProblem, BotStatus, BotTransport, Client, Command,
    Config, Event, HistoryRange, Refusal, Secret,
};

use super::{NOW, hear, hear_at, register, registered, written};
use obby_client::Now;

const PASSWORD: &str = "hunter2";

/// A client in `#obby`, with nothing left to write.
fn joined() -> Client {
    let mut client = registered("message-tags batch echo-message");
    hear(
        &mut client,
        &[
            ":s 005 me CHANTYPES=# CASEMAPPING=ascii BOT=B :are supported",
            ":me!u@h JOIN #obby",
        ],
    );
    written(&mut client);
    client
}

fn in_channel(client: &mut Client, bots: &[&str]) -> Vec<String> {
    for bot in bots {
        hear(client, &[&format!(":s 352 me #obby u h s {bot} HB :0 Bot")]);
    }
    hear(client, &[":s 315 me #obby :End"]);
    written(client)
}

fn offers(client: &mut Client, bot: &str, json: &str) {
    let payload = STANDARD.encode(json);
    let line = format!("@+draft/bot-cmds={payload} :{bot}!u@h TAGMSG me");
    hear(client, &[&line]);
}

fn announced(client: &mut Client, json: &str) {
    let payload = STANDARD.encode(json);
    let line = format!("@obby.world/bot-info={payload} :s TAGMSG me");
    hear(client, &[&line]);
}

/// What the first bot offers.
fn commands_of(client: &Client) -> Vec<BotCommand> {
    client.state().bots[0].commands.clone().unwrap_or_default()
}

fn run(target: &str, bot: Option<&str>, name: &str, options: &[(&str, &str)]) -> Command {
    Command::RunBotCommand {
        target: target.into(),
        bot: bot.map(Into::into),
        name: name.into(),
        options: options
            .iter()
            .map(|(name, value)| ((*name).to_string(), Secret::from(*value)))
            .collect(),
        private: false,
    }
}

fn privately(mut command: Command) -> Command {
    if let Command::RunBotCommand { private, .. } = &mut command {
        *private = true;
    }
    command
}

/// Where the one invocation we wrote went, and what it says.
fn invocation(client: &mut Client, command: Command) -> (String, String) {
    client.send(command, NOW);
    assert_eq!(hear(client, &[]), []);
    let lines = written(client);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = lines.concat();
    let (tag, target) = line.split_once(" TAGMSG ").unwrap_or_default();
    let payload = tag.strip_prefix("@+draft/bot-cmd=").unwrap_or_default();
    let json = STANDARD.decode(payload).unwrap_or_default();
    (
        target.to_string(),
        String::from_utf8_lossy(&json).into_owned(),
    )
}

/// Why we did not run a command.
fn refusal(client: &mut Client, command: Command) -> Option<Refusal> {
    client.send(command, NOW);
    assert_eq!(written(client), [] as [String; 0]);
    match hear(client, &[]).as_slice() {
        [Event::CommandRefused { command, reason }] if command == "run_bot_command" => {
            Some(reason.clone())
        }
        _ => None,
    }
}

const FORECAST: &str = r#"{"prefix":"!","commands":[{"name":"forecast","description":"The weather",
  "contexts":["public","private","pm"],"options":[
  {"name":"city","description":"Where","required":true},
  {"name":"days","type":"int"},
  {"name":"ratio","type":"number"},
  {"name":"metric","type":"bool"},
  {"name":"who","type":"user"},
  {"name":"where","type":"channel"},
  {"name":"kind","type":"string","choices":["Rain","Sun"]},
  {"name":"later","type":"something-new"}]}]}"#;

const LOGIN: &str = r#"{"commands":[{"name":"link","contexts":["public","private"],"options":[
  {"name":"key","type":"password","required":true}]},
  {"name":"shout","options":[{"name":"key","type":"password"}]}]}"#;

fn with_weather() -> Client {
    let mut client = joined();
    in_channel(&mut client, &["weatherbot"]);
    offers(&mut client, "weatherbot", FORECAST);
    client
}

#[test]
fn a_command_says_all_a_host_needs_to_ask_for_its_options() {
    let client = with_weather();
    let bots = client.state().bots;
    let [bot] = bots.as_slice() else {
        panic!("{bots:?}")
    };
    assert_eq!(bot.prefix.as_deref(), Some("!"));
    let command = &commands_of(&client)[0];
    assert_eq!(command.description.as_deref(), Some("The weather"));
    assert_eq!(
        (command.public, command.private, command.pm),
        (true, true, true)
    );
    let kinds: Vec<_> = command
        .options
        .iter()
        .map(|option| (option.name.as_str(), option.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("city", BotOptionKind::Text),
            ("days", BotOptionKind::Integer),
            ("ratio", BotOptionKind::Number),
            ("metric", BotOptionKind::Boolean),
            ("who", BotOptionKind::User),
            ("where", BotOptionKind::Channel),
            ("kind", BotOptionKind::Text),
            ("later", BotOptionKind::Text),
        ]
    );
    let city = &command.options[0];
    assert_eq!(
        (city.description.as_deref(), city.required),
        (Some("Where"), true)
    );
    assert_eq!(command.options[6].choices, ["Rain", "Sun"]);
}

#[test]
fn a_command_runs_where_its_bot_says_in_the_new_words_and_the_old_ones() {
    for (json, expected) in [
        (r#"{"name":"a"}"#, (true, false, false)),
        (r#"{"name":"a","contexts":["pm"]}"#, (false, false, true)),
        (
            r#"{"name":"a","visibility":"private"}"#,
            (false, true, false),
        ),
        (r#"{"name":"a","scopes":["dm"]}"#, (false, false, true)),
        (
            r#"{"name":"a","visibility":"private","scopes":["channel","dm"]}"#,
            (false, true, true),
        ),
    ] {
        let mut client = joined();
        in_channel(&mut client, &["helper"]);
        offers(
            &mut client,
            "helper",
            &format!(r#"{{"commands":[{json}]}}"#),
        );
        let command = commands_of(&client)[0].clone();
        assert_eq!(
            (command.public, command.private, command.pm),
            expected,
            "{json}"
        );
    }
}

#[test]
fn an_invocation_goes_where_only_the_right_people_see_it() {
    let mut client = with_weather();
    let options = [
        ("city", " Zürich \"ZH\" "),
        ("days", "3"),
        ("ratio", "1.5"),
        ("metric", "Yes"),
        ("kind", "rain"),
        ("who", ""),
    ];
    let said = r#"{"name":"forecast","options":{"city":"Zürich \"ZH\"","days":3,"ratio":1.5,"metric":true,"kind":"Rain"}"#;
    assert_eq!(
        invocation(&mut client, run("#obby", None, "FORECAST", &options)),
        ("#obby".into(), format!(r#"{said},"bot":"weatherbot"}}"#))
    );
    let command = privately(run("#obby", None, "forecast", &options));
    assert_eq!(
        invocation(&mut client, command),
        (
            "weatherbot".into(),
            format!(r##"{said},"channel":"#obby"}}"##)
        )
    );
    assert_eq!(
        invocation(&mut client, run("weatherbot", None, "forecast", &options)),
        ("weatherbot".into(), format!("{said}}}"))
    );
}

#[test]
fn a_command_for_one_pair_of_eyes_never_goes_to_a_channel() {
    let mut client = joined();
    in_channel(&mut client, &["helper"]);
    let commands = r#"{"commands":[{"name":"mine","contexts":["private"]},{"name":"ours"}]}"#;
    offers(&mut client, "helper", commands);
    let (target, _) = invocation(&mut client, run("#obby", None, "mine", &[]));
    assert_eq!(target, "helper");

    let not_so = Some(Refusal::Invalid {
        argument: "private".into(),
    });
    let command = privately(run("#obby", None, "ours", &[]));
    assert_eq!(refusal(&mut client, command), not_so);
    let elsewhere = Some(Refusal::Invalid {
        argument: "target".into(),
    });
    assert_eq!(
        refusal(&mut client, run("helper", None, "ours", &[])),
        elsewhere
    );
}

#[test]
fn an_option_that_is_missing_or_wrong_stops_the_command_with_its_name() {
    use BotOptionProblem::{Missing, NotAChoice, NotBoolean, NotInteger, NotNumber, Unknown};
    let mut client = with_weather();
    for (name, value, problem) in [
        ("city", "  ", Missing),
        ("days", "3.5", NotInteger),
        ("days", "three", NotInteger),
        ("ratio", "half", NotNumber),
        ("ratio", "inf", NotNumber),
        ("metric", "perhaps", NotBoolean),
        ("kind", "Snow", NotAChoice),
        ("country", "ch", Unknown),
    ] {
        let mut options = vec![("city", "Bern")];
        options.retain(|(other, _)| *other != name);
        options.push((name, value));
        assert_eq!(
            refusal(&mut client, run("#obby", None, "forecast", &options)),
            Some(Refusal::BotOption {
                option: name.into(),
                problem
            }),
            "{name}={value}"
        );
    }
}

#[test]
fn the_network_and_its_directory_come_before_a_bot_that_names_itself() {
    let mut client = joined();
    in_channel(&mut client, &["abot", "roombot", "zbot"]);
    let mine = r#"{"commands":[{"name":"help"},{"name":"only"}]}"#;
    offers(&mut client, "abot", mine);
    announced(
        &mut client,
        r#"{"nick":"roombot","bot_id":"1","scope":"channel","commands":[{"name":"help"}]}"#,
    );
    let first = |client: &mut Client, bot, name| {
        let (_, json) = invocation(client, run("#obby", bot, name, &[]));
        json.split_once(r#""bot":""#)
            .unwrap()
            .1
            .trim_end_matches("\"}")
            .to_string()
    };
    assert_eq!(first(&mut client, None, "help"), "roombot");
    announced(
        &mut client,
        r#"{"nick":"zbot","bot_id":"2","scope":"server","commands":[{"name":"help"}]}"#,
    );
    announced(
        &mut client,
        r#"{"nick":"away","bot_id":"3","scope":"server","commands":[{"name":"help"}]}"#,
    );
    let order: Vec<_> = client
        .state()
        .bots
        .into_iter()
        .map(|bot| bot.nick)
        .collect();
    assert_eq!(order, ["away", "zbot", "roombot", "abot"]);
    assert_eq!(first(&mut client, None, "help"), "zbot", "away is not here");
    assert_eq!(first(&mut client, None, "only"), "abot");
    assert_eq!(first(&mut client, Some("ABOT"), "help"), "abot");
}

#[test]
fn a_command_nobody_here_offers_is_refused() {
    let mut client = with_weather();
    hear(&mut client, &[":alice!u@h PRIVMSG me :hi"]);
    for command in [
        run("#obby", None, "nothing", &[]),
        run("#obby", Some("alice"), "forecast", &[]),
        run("#elsewhere", None, "forecast", &[]),
        run("alice", None, "forecast", &[]),
    ] {
        assert_eq!(
            refusal(&mut client, command),
            Some(Refusal::UnknownBotCommand)
        );
    }
    hear(&mut client, &[":weatherbot!u@h PART #obby"]);
    let command = run("#obby", None, "forecast", &[("city", "Bern")]);
    assert_eq!(
        refusal(&mut client, command),
        Some(Refusal::UnknownBotCommand)
    );
}

#[test]
fn a_name_that_belongs_to_operators_and_services_never_goes_to_a_bot() {
    let mut client = joined();
    in_channel(&mut client, &["helper"]);
    let commands = |names: &[&str]| {
        let named: Vec<_> = names
            .iter()
            .map(|name| format!(r#"{{"name":"{name}"}}"#))
            .collect();
        named.join(",")
    };
    let names = ["oper", "IDENTIFY", "kick", "sasl", "msg", "setpass", "fine"];
    announced(
        &mut client,
        &format!(
            r#"{{"nick":"helper","bot_id":"1","from_config":true,"commands":[{}]}}"#,
            commands(&names)
        ),
    );
    assert_eq!(commands_of(&client).len(), 1);
    for name in &names[..6] {
        let command = run("#obby", Some("helper"), name, &[]);
        assert_eq!(
            refusal(&mut client, command),
            Some(Refusal::UnknownBotCommand)
        );
    }
}

#[test]
fn a_bot_says_whether_it_told_us_its_commands() {
    let mut client = joined();
    in_channel(&mut client, &["helper"]);
    assert_eq!(client.state().bots[0].commands, None, "asked, no answer");
    offers(&mut client, "helper", r#"{"prefix":"!","commands":[]}"#);
    assert_eq!(client.state().bots[0].commands, Some(vec![]), "it has none");
    announced(&mut client, r#"{"nick":"helper","online":true}"#);
    let bot = client.state().bots[0].clone();
    assert_eq!((bot.online, bot.commands), (Some(true), Some(vec![])));
    assert_eq!(bot.prefix.as_deref(), Some("!"));
}

#[test]
fn a_bot_has_what_the_server_says_of_it_and_nothing_more() {
    let mut client = joined();
    announced(
        &mut client,
        r##"{"event":"add","bot_id":"b1","nick":"helper","realname":"Weather for all",
        "scope":"server","transport":"both","status":"suspended","online":false,
        "from_config":false,"channels":["#obby","#other"],"commands":[]}"##,
    );
    announced(
        &mut client,
        r#"{"nick":"plain","scope":"server","realname":"","status":"asleep","transport":"pigeon"}"#,
    );
    hear(&mut client, &[":me MODE me +o"]);
    let told = Bot {
        nick: "helper".into(),
        id: Some("b1".into()),
        network: true,
        status: Some(BotStatus::Suspended),
        online: Some(false),
        realname: Some("Weather for all".into()),
        channels: Some(vec!["#obby".into(), "#other".into()]),
        transport: Some(BotTransport::Both),
        commands: Some(vec![]),
        ..Bot::default()
    };
    let silent = Bot {
        nick: "plain".into(),
        network: true,
        ..Bot::default()
    };
    assert_eq!(client.state().bots, [told, silent]);
}

fn nicks(client: &Client) -> Vec<String> {
    let bots = client.state().bots;
    bots.into_iter().map(|bot| bot.nick).collect()
}

const OF_OBBY: &str = r##"{"event":"update","bot_id":"1","nick":"local","scope":"channel",
  "status":"active","channels":["#OBBY"],"commands":[{"name":"dice"}]}"##;
const OF_ALL: &str =
    r#"{"event":"add","bot_id":"2","nick":"global","scope":"server","channels":[]}"#;

#[test]
fn a_bot_goes_with_the_last_channel_we_share() {
    let mut client = joined();
    in_channel(&mut client, &["helper", "both", "friend"]);
    announced(&mut client, OF_OBBY);
    announced(&mut client, OF_ALL);
    hear(
        &mut client,
        &[
            ":me!u@h JOIN #more",
            "@bot :both!u@h JOIN #more",
            ":friend!u@h PRIVMSG me :hello",
        ],
    );
    written(&mut client);
    let all = ["global", "local", "both", "friend", "helper"];
    assert_eq!(nicks(&client), all);

    let changed = hear(&mut client, &[":me!u@h PART #obby"]);
    assert_eq!(nicks(&client), ["global", "both", "friend"]);
    for nick in ["local", "helper"] {
        let gone = Event::BotsChanged { nick: nick.into() };
        assert!(changed.contains(&gone), "{nick}");
    }
    // the server still tells everybody when a bot changes
    announced(&mut client, OF_OBBY);
    assert_eq!(nicks(&client), ["global", "both", "friend"]);

    hear(&mut client, &[":me!u@h JOIN #obby"]);
    written(&mut client);
    let mut asked = in_channel(&mut client, &["helper"]);
    client.tick(Now {
        monotonic_ms: 20_000,
        ..NOW
    });
    asked.extend(written(&mut client));
    assert_eq!(asked, ["WHO #obby", "@+draft/bot-cmds-query TAGMSG helper"]);
    assert_eq!(nicks(&client), all);
}

#[test]
fn a_bot_of_another_channel_is_here_once_it_joins_ours() {
    let mut client = joined();
    announced(&mut client, &OF_OBBY.replace("#OBBY", "#else"));
    assert_eq!(nicks(&client), [] as [&str; 0]);
    let changed = hear(&mut client, &["@bot :local!u@h JOIN #obby"]);
    let nick = "local".to_string();
    assert!(changed.contains(&Event::BotsChanged { nick }));
    assert_eq!(nicks(&client), ["local"]);
    assert_eq!(commands_of(&client).len(), 1);
}

#[test]
fn a_bot_stays_with_a_channel_that_gets_a_new_name() {
    let mut client = joined();
    announced(&mut client, OF_OBBY);
    hear(&mut client, &[":s RENAME #obby #new :tidying up"]);
    assert_eq!(nicks(&client), ["local"]);
    let bot = client.state().bots[0].clone();
    assert_eq!(bot.channels, Some(vec!["#new".to_string()]));
}

#[test]
fn an_operator_sees_every_bot_and_nobody_else_one_that_may_not_work() {
    let mut client = joined();
    announced(&mut client, &OF_OBBY.replace("active", "pending"));
    announced(
        &mut client,
        &OF_OBBY.replace("#OBBY", "").replace("local", "far"),
    );
    assert_eq!(nicks(&client), [] as [&str; 0]);
    hear(&mut client, &[":me MODE me +o"]);
    assert_eq!(nicks(&client), ["far", "local"]);
    hear(&mut client, &[":me MODE me -o"]);
    assert_eq!(nicks(&client), [] as [&str; 0]);
}

#[test]
fn the_host_hears_of_every_bot_that_comes_and_goes() {
    let suspended = OF_OBBY.replace("active", "suspended");
    let elsewhere = OF_OBBY.replace("#OBBY", "#else");
    let in_view = ":local!u@h JOIN #obby";
    let private = ":local!u@h PRIVMSG me :hello";
    for (info, before, line, is_here) in [
        (OF_OBBY, in_view, ":local!u@h QUIT :bye", false),
        (OF_OBBY, in_view, ":local!u@h PART #obby", false),
        (OF_OBBY, in_view, ":me!u@h KICK #OBBY local :no", false),
        (&elsewhere, "", private, true),
        (&elsewhere, "", ":me MODE me +o", true),
        (&suspended, ":me MODE me +o", ":me MODE me -o", false),
    ] {
        let mut client = joined();
        announced(&mut client, info);
        hear(&mut client, &[before]);
        assert_eq!(nicks(&client).is_empty(), is_here, "{line}");
        let nick = "local".to_string();
        let changed = Event::BotsChanged { nick };
        assert!(hear(&mut client, &[line]).contains(&changed), "{line}");
        assert_eq!(!nicks(&client).is_empty(), is_here, "{line}");
    }

    let mut client = joined();
    announced(&mut client, &elsewhere);
    hear(&mut client, &[private]);
    let nick = "local".to_string();
    client.send(super::letting_go(&client, &nick), NOW);
    assert!(hear(&mut client, &[]).contains(&Event::BotsChanged { nick }));
    assert_eq!(nicks(&client), [] as [&str; 0]);
}

#[test]
fn the_host_hears_of_a_bot_that_comes_with_a_page_of_history() {
    let mut client = registered("message-tags batch draft/chathistory");
    announced(&mut client, &OF_OBBY.replace("#OBBY", "#else"));
    let page = Command::History {
        id: 1,
        target: "local".into(),
        range: HistoryRange::Latest,
        limit: 50,
    };
    client.send(page, NOW);
    let lines = [
        ":s BATCH +h chathistory local",
        "@batch=h :local!u@h PRIVMSG me :hello",
        ":s BATCH -h",
    ];
    let nick = "local".to_string();
    assert!(hear(&mut client, &lines).contains(&Event::BotsChanged { nick }));
    assert_eq!(nicks(&client), ["local"]);
}

#[test]
fn a_bot_is_in_the_channels_it_joined_and_did_not_leave() {
    let mut client = joined();
    hear(&mut client, &[":me!u@h JOIN #more"]);
    announced(&mut client, OF_OBBY);
    for (line, channels) in [
        (":local!u@h JOIN #more", vec!["#OBBY", "#more"]),
        (":local!u@h JOIN #more", vec!["#OBBY", "#more"]),
        (":local!u@h PART #obby", vec!["#more"]),
        (":local!u@h QUIT :bye", vec![]),
    ] {
        hear(&mut client, &[line]);
        let bots = client.state().bots;
        let held = bots.first().and_then(|bot| bot.channels.clone());
        assert_eq!(held.unwrap_or_default(), channels, "{line}");
    }
}

#[test]
fn bots_from_elsewhere_leave_room_for_the_ones_of_our_channels() {
    let mut client = joined();
    for number in 0..300 {
        let far = OF_OBBY.replace("#OBBY", "#else");
        let far = far.replace("local", &format!("far{number}"));
        let line = format!("@obby.world/bot-info={} :s TAGMSG me", STANDARD.encode(far));
        assert_eq!(hear(&mut client, &[&line]), []);
    }
    announced(&mut client, OF_OBBY);
    assert_eq!(nicks(&client), ["local"]);

    let mut client = joined();
    let named = |number: usize| OF_OBBY.replace("local", &format!("near{number}"));
    (0..256).for_each(|number| announced(&mut client, &named(number)));
    let line = format!(
        "@obby.world/bot-info={} :s TAGMSG me",
        STANDARD.encode(OF_OBBY)
    );
    assert_eq!(hear(&mut client, &[&line]), []);
    assert_eq!(client.state().bots.len(), 256);
}

#[test]
fn a_bot_shows_no_more_than_its_names_and_we_can_write_to_each() {
    let mut client = joined();
    for nick in ["", "a b", r"a\u0007", ":a", "a,b"] {
        let info = OF_ALL.replace("global", nick);
        announced(&mut client, &info);
    }
    assert_eq!(nicks(&client), [] as [&str; 0]);
    for (realname, shown) in [
        (r"Wea\u202ether bot", Some("Weather bot")),
        (r"\u200b", None),
    ] {
        let names = format!(r#""realname":"{realname}","prefix":"\u200b!","bot_id""#);
        let info = OF_ALL.replace(r#""bot_id""#, &names);
        announced(
            &mut client,
            &info.replace("[]", r##"["#a b","#a\u0007","#fine"]"##),
        );
        let bot = client.state().bots[0].clone();
        assert_eq!(bot.channels, Some(vec!["#fine".to_string()]));
        assert_eq!(bot.realname.as_deref(), shown);
        assert_eq!(bot.prefix.as_deref(), Some("!"));
    }
}

#[test]
fn a_command_is_one_word_that_shows() {
    let mut client = joined();
    in_channel(&mut client, &["helper"]);
    let names = [
        "",
        "pay me",
        "pay\\tme",
        "pay\\u00a0me",
        "pay\\u0007",
        "pay@bank",
        "pa\\u200by",
        "\\u202eyap",
        "/quit",
        ":x",
        "wetter-für_2",
    ];
    let listed: Vec<_> = names
        .iter()
        .map(|name| format!(r#"{{"name":"{name}"}}"#))
        .collect();
    offers(
        &mut client,
        "helper",
        &format!(r#"{{"commands":[{}]}}"#, listed.join(",")),
    );
    let commands = commands_of(&client);
    let kept: Vec<_> = commands.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(kept, ["wetter-für_2"]);
}

#[test]
fn a_bare_name_that_is_a_command_of_the_server_is_no_bot_command() {
    let mut client = joined();
    in_channel(&mut client, &["helper"]);
    offers(&mut client, "helper", r#"{"commands":[{"name":"map"}]}"#);
    hear(&mut client, &[":s CMDSLIST +MAP"]);
    let bare = run("#obby", None, "map", &[]);
    assert_eq!(refusal(&mut client, bare), Some(Refusal::UnknownBotCommand));
    let (target, _) = invocation(&mut client, run("#obby", Some("helper"), "map", &[]));
    assert_eq!(target, "#obby");
}

#[test]
fn nothing_is_run_where_the_server_drops_it() {
    let mut client = with_weather();
    hear(
        &mut client,
        &[":s 005 me CLIENTTAGDENY=*,-draft/bot-cmds :are supported"],
    );
    assert_eq!(
        refusal(
            &mut client,
            run("#obby", None, "forecast", &[("city", "Bern")])
        ),
        Some(Refusal::NotOffered {
            capability: "+draft/bot-cmd".into()
        })
    );
    assert_eq!(in_channel(&mut client, &["other"]), [] as [String; 0]);
}

#[test]
fn a_password_stays_between_us_and_the_bot() {
    let mut client = joined();
    in_channel(&mut client, &["helper"]);
    offers(&mut client, "helper", LOGIN);
    let command = run("#obby", None, "link", &[("key", PASSWORD)]);
    assert!(!format!("{command:?}").contains(PASSWORD));

    client.send(command, NOW);
    let lines = written(&mut client);
    assert!(lines[0].ends_with("TAGMSG helper"), "{lines:?}");
    let echo = lines[0].replacen(' ', " :me!u@h ", 1);
    assert_eq!(hear(&mut client, &[&echo]), []);
    let replayed = echo.replacen('@', "@batch=h;", 1);
    let events = hear(
        &mut client,
        &[":s BATCH +h chathistory helper", &replayed, ":s BATCH -h"],
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::TagMessage { .. } | Event::RawLine { .. })),
        "{events:?}"
    );

    let told = STANDARD.encode(format!(
        r#"{{"nick":"me","name":"link","options":{{"key":"{PASSWORD}","other":"x"}}}}"#
    ));
    hear(
        &mut client,
        &[&format!(
            "@+draft/invoked-by={told} :helper!u@h PRIVMSG #obby :done"
        )],
    );
    let answer = client.messages("#obby", None, 1)[0].clone();
    let options = answer.invoked_by.expect("the invocation").options;
    assert_eq!(options.into_keys().collect::<Vec<_>>(), ["other"]);

    let everybody_would_read_it = run("#obby", None, "shout", &[("key", PASSWORD)]);
    let why = refusal(&mut client, everybody_would_read_it);
    assert!(!format!("{why:?}").contains(PASSWORD));
    assert_eq!(
        why,
        Some(Refusal::Invalid {
            argument: "private".into()
        })
    );
    let (target, _) = invocation(&mut client, run("#obby", None, "shout", &[]));
    assert_eq!(target, "#obby", "it is optional");
}

#[test]
fn a_password_needs_a_link_nobody_reads() {
    let mut client = Client::new(Config::new("me"));
    client.handle_connected(false, NOW);
    hear(
        &mut client,
        &[
            ":s CAP * LS :message-tags",
            ":s CAP * ACK :message-tags",
            ":s 001 me :Welcome",
            ":s 005 me CHANTYPES=# :are supported",
            ":me!u@h JOIN #obby",
        ],
    );
    in_channel(&mut client, &["helper"]);
    offers(&mut client, "helper", LOGIN);
    let command = run("#obby", None, "link", &[("key", PASSWORD)]);
    assert_eq!(refusal(&mut client, command), Some(Refusal::InsecureLink));
}

#[test]
fn an_invocation_longer_than_a_tag_is_refused() {
    let mut client = with_weather();
    let long = "x".repeat(4096);
    let command = run("#obby", None, "forecast", &[("city", &long)]);
    assert_eq!(refusal(&mut client, command), Some(Refusal::TooLong));
}

#[test]
fn a_bot_we_meet_is_asked_once_and_again_when_its_commands_change() {
    const ASKED: &str = "@+draft/bot-cmds-query TAGMSG helper";
    let mut client = joined();
    hear(&mut client, &[":s 352 me #obby u h s alice H :0 Alice"]);
    assert_eq!(in_channel(&mut client, &["helper"]), [ASKED]);
    assert_eq!(in_channel(&mut client, &["helper"]), [] as [String; 0]);

    hear(
        &mut client,
        &["@+draft/bot-cmds-changed :helper!u@h TAGMSG #obby"],
    );
    assert_eq!(written(&mut client), [ASKED]);
    hear(
        &mut client,
        &["@+draft/bot-cmds-changed :alice!u@h TAGMSG #obby"],
    );
    assert_eq!(written(&mut client), [] as [String; 0], "alice is a person");

    let back = [
        ":helper!u@h QUIT :new version",
        "@bot :helper!u@h JOIN #obby",
    ];
    hear(&mut client, &back);
    assert_eq!(written(&mut client), [ASKED]);
    hear(
        &mut client,
        &["@bot :another!u@h JOIN #obby", ":carol!u@h JOIN #obby"],
    );
    assert_eq!(
        written(&mut client),
        ["@+draft/bot-cmds-query TAGMSG another"]
    );

    announced(
        &mut client,
        r#"{"nick":"known","bot_id":"1","commands":[]}"#,
    );
    assert_eq!(in_channel(&mut client, &["known"]), [] as [String; 0]);
}

#[test]
fn a_new_connection_asks_the_bots_again() {
    let mut client = with_weather();
    client.handle_disconnected();
    register(&mut client, "message-tags");
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    written(&mut client);
    let asked = in_channel(&mut client, &["weatherbot"]);
    assert_eq!(asked, ["@+draft/bot-cmds-query TAGMSG weatherbot"]);
}

#[test]
fn many_bots_are_asked_at_the_pace_the_server_takes() {
    let mut client = joined();
    let bots: Vec<String> = (0..60).map(|n| format!("bot{n}")).collect();
    let names: Vec<&str> = bots.iter().map(String::as_str).collect();
    let mut asked = in_channel(&mut client, &names).len();
    assert!(asked < 20, "{asked} at once");
    for second in 1..120 {
        let now = Now {
            monotonic_ms: second * 1_000,
            unix_ms: 0,
        };
        client.tick(now);
        hear_at(&mut client, now, &[]);
        asked += written(&mut client)
            .iter()
            .filter(|line| line.contains("bot-cmds-query"))
            .count();
    }
    assert_eq!(asked, 60);
}

#[test]
fn a_list_too_long_for_one_line_arrives_in_pieces() {
    let mut client = joined();
    in_channel(&mut client, &["helper", "other"]);
    let whole = STANDARD.encode(FORECAST);
    let (first, second) = whole.split_at(101);
    hear(
        &mut client,
        &[
            ":helper!u@h BATCH +b draft/bot-cmds me",
            &format!("@batch=b;+draft/bot-cmds={first} :helper!u@h TAGMSG me"),
            "@batch=b;+draft/bot-cmds=xx :other!u@h TAGMSG me",
            &format!("@batch=b;+draft/bot-cmds={second} :helper!u@h TAGMSG me"),
            ":helper!u@h BATCH -b",
        ],
    );
    let bots = client.state().bots;
    let commands: Vec<_> = bots
        .iter()
        .map(|bot| (bot.nick.as_str(), bot.commands.as_ref().map(Vec::len)))
        .collect();
    assert_eq!(commands, [("helper", Some(1)), ("other", None)]);
}

#[test]
fn a_bot_keeps_its_commands_under_a_new_nick() {
    let mut client = with_weather();
    hear(&mut client, &[":weatherbot!u@h NICK rainbot"]);
    let command = run("#obby", None, "forecast", &[("city", "Bern")]);
    let (_, json) = invocation(&mut client, command);
    assert!(json.ends_with(r#""bot":"rainbot"}"#), "{json}");
}
