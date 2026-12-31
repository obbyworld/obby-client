# Changelog

This is for Rust, TypeScript, Python and C. The Dart package has
[its own](bindings/obby-dart/CHANGELOG.md), which also lists what is new in the engine.

## 0.8.2

- A message goes out at once also while the engine still asks about many channels after a login. It could wait up to
  9 seconds.
- `InspIRCd` no longer disconnects us after a long row of joins and reactions.
- After a restart, history has no gap in front of messages we sent ourselves.

## 0.8.1

- A pushed `MARKREAD` arrives in `read_marker_moved` also where the engine holds no message, so take away the
  notification of that chat up to that time. That includes a person who is not in `targets`.
- A message whose push comes after the `MARKREAD` that covers it no longer counts as unread in a chat the engine
  holds.
- An encrypted chat is encrypted again after both people lost their connection, also when one of them comes back 17
  to 20 seconds after the other. It stayed open until the next message.

## 0.8.0

What an app has to change:

- Name `Event::CaughtUp`, `caught_up`, in a `match` or a `switch` that names every event.
- Stop waiting for a `history_page` of every channel after a login: one with nothing new gets none. Wait for
  `caught_up` to know that nothing more is on its way.
- Expect a `history_gap` at each reconnect in the channels you heard from last. Their page closes it.
- Give `forget_conversation` the `newest` message the reader saw, as `targets` tells it. When something newer came
  in the meantime, the conversation stays and no `conversation_forgotten` comes.
- `restore` has a second argument, and it is required: the `at_ms` of the last `caught_up` you got, so store each
  one. Give nothing when you never got one, which is 0 in TypeScript and C. A program that is stopped before that
  event then still finds everybody who wrote.
- Store which conversation you let go of with `forget_conversation`, and the time of its `newest`. After a restart
  history can bring it back, so let go of it again when it comes back with nothing later.
- Handle `ModelChange::MessageReplaced`, `message_replaced`: remove the message at `key` and store the new one,
  without announcing it.
- Answer our `PING` in a test server of your own, or `caught_up` does not come and we join late.

What is new:

- `caught_up` says once per connection, on every server, that the server is done with what the engine asks for by
  itself after the login: the channels it joins, what you missed in the chats, and how far you have read.
  Something can still be missing, since a server can have refused some of it. What you ask for with `history`
  ends in its own events.
- `read_pushed` takes in a line that a web push brought, also before you connect. A message arrives in
  `message_added` with `pushed` set, a `MARKREAD` moves the marker up to the newest message you hold, and an
  `INVITE` arrives in `invited`. A line that brings nothing new, or a message without a `time`, gives no event, so
  show nothing for it.
- The server's own copy of a pushed message replaces it in a `message_replaced`, since a push can hold only a part
  of the text or a wrong time.
- An encrypted message in a push has the `encryption` `unreadable` and no text until that copy comes. A long one can
  be several pushes, and one that comes after that copy is announced and counted once more.
- How far you have read your private chats arrives before the member details of your channels. A chat you
  have read to its end is asked about only once something new comes, right after that message.
- Coming back to many channels takes fewer lines: the engine joins several with one line, joins none that the server
  puts you in by itself, and asks for the history of the channels that have something new. A channel with nothing
  new gets no page, but for the `history_page` that closes a gap you know of. Each channel that is refused
  still tells you in its own `channel_parted`.
- In `obby-proto`, `Isupport::targmax` returns `u32::MAX` for a command that takes as many targets as fit.
- A message to somebody who is gone ends in `send_failed` also when you asked for their `WHOIS` right behind it.
- When the connection of both people of an encrypted chat drops at once, the chat is encrypted again within seconds,
  also when one of the two offers got lost.
- Somebody who takes the free nick of a contact and then changes it no longer shows as `established`. The new name is
  `stopped`, and the next message to it offers to encrypt, which shows a changed key if it is somebody else.
- Of the old names of a person in an encrypted chat we keep the last ten, and every one the user wrote to. An
  `encryption_changed` with `none` says when one goes, and a text to that name then leaves as it is.
- `renamed_to` of a chat in `targets` is the new nick of somebody who changed it in an encrypted chat, also after a
  restart. A list of chats can leave out the old name while it has one and its `newest` is null. One that is
  `stopped` without it is a contact.

## 0.7.1

- A command with an id also ends on a server without `labeled-response`: a kick, an invitation, a topic, a
  change of modes and `manage_bot`. It ends in `send_failed` with the code and the text of a refusal that names
  the command, the channel, the person or the mode, and otherwise in `send_confirmed` once the server is done
  with it. If you sent a `PING` of your own behind a command, you no longer need it.
- Give every command an id, on every server, or the refusal of a command without one can end the next.
- Without `labeled-response` each command with an id costs two lines, so a long row of them takes about twice as
  long.
- `send_confirmed` for a command means that the server is done with it and did not refuse it. It can have done
  less, such as cut a topic or leave out a ban that another one covers, so show what is there now. Where
  `confirms_commands` in the state is false, look also to see that it happened, since a server can refuse in a
  sentence alone. A bouncer can answer our `PING` there before the server answers the command, and then a refusal
  comes after `send_confirmed` as a `raw_line`.
- `targets` keeps the old name of an encrypted chat after a change of nick, as `stopped`. A text to it was held
  back before as well, since somebody else can take the name. End encryption there to let go of it. A list of
  chats can leave out the ones that are `stopped` and whose `newest` is null.
- The `encryption` of a chat in `targets` says for each name whether a text to it leaves as it is: with `none`
  and `offer_received`, and to somebody who is not in the list. That includes services, for which `may_keep` is
  false. After `keys_rejected` no private text leaves.
- An offer to encrypt from somebody who then takes the name of a chat you encrypt is answered at once.

## 0.7.0

`commands` of a `Bot` can be null now: null means that we asked and have no answer yet, and an empty
list that it has none.

A `match` or a `switch` that names every case needs these new ones, under their names in Rust and in
the JSON of TypeScript, Python and C:

- `SendFailure::InsecureLink`, `insecure_link`
- `WithheldReason::NotEncrypted`, `not_encrypted`
- `ModelChange::ConversationForgotten`, `conversation_forgotten`
- `Command::ForgetConversation`, `LogInAsOperator` and `ManageBot`, `forget_conversation`,
  `log_in_as_operator` and `manage_bot`

In Rust, TypeScript and Python a `Bot` you write yourself needs `status`, `online`, `realname`, `channels`
and `transport`, and in Rust a `SendOptions` without `..` needs `encrypted_only`.

A `send` with a field we do not have is refused, as a wrong value is: `send` throws in TypeScript and
Python, and `obby_client_send` returns `false` in C. A misplaced `encrypted_only` would let the text
leave in the open.

- A bot command whose name is more than one word is left out: one with a space, an `@`, or a character
  that does not show. So is one that begins with a `/` or a `:`.
- A `Bot` has its `status`, whether it is `online`, its `realname`, its `channels` and its `transport`,
  each one only where the server says it.
- `bots` in the state has the ones that serve the network, share a channel with you or have a private chat
  with you. A bot goes when you leave the last channel you share. An operator sees every bot, also one that
  waits for an approval. `bots_changed` comes for each one that comes, changes or goes.
- The `channels` of a bot follow its joins, parts and kicks. Its `realname` and `prefix` have no characters
  that do not show, and a bot or a channel whose name no message can reach is left out.
- `forget_conversation` lets go of a private chat with its messages, and `conversation_forgotten` says that
  it is gone. A new message brings it back, and a change of nick or a message the server repeats does not.
  A message on its way still ends in `send_confirmed` or `send_failed`. This holds as long as the client lives.
- `named_modes_offered` comes on every server that lists its modes, and `offered_modes` holds the same. Without
  `draft/named-modes` we take them from `PREFIX` and `CHANMODES`, with the names that extension has. A mode whose
  letter means something else on another server has its letter as its name. `set_named_mode` works there too.
- `log_in_as_operator` logs you in as an operator, also on a server without labels. It ends in `send_confirmed`,
  or in `send_failed` with what the server says. The code is `NOTICE` when the server only wrote a sentence.
- A command with an id that carries a password ends in `send_failed` with `insecure_link` when the link is not
  encrypted, also one to this computer, unless you set `allow_insecure_login`.
- A command with an id that you send before the server lets us in ends at once in `send_failed` with
  `disconnected`.
- `manage_bot` approves, suspends, unsuspends or deletes a bot, for an operator. It ends as `log_in_as_operator`
  does, after a `bots_changed` with what the bot is now.
- `encrypted_only` in the options of a `send` sends the message encrypted or not at all. In a chat that is not
  encrypted it ends in `send_failed`, withheld as `not_encrypted`, and in a build without encryption as
  `invalid`. `not_encrypted` also ends a message of an encrypted chat that waited its turn while you ended
  encryption, which was `not_ready`.

## 0.6.0

In Rust these have new fields, so a literal or a pattern without `..` needs them: `ChatMessage`
(`username`, `ignored`), `Parted::Refused` (`forwarded_to`), `MessageEdit::React` and `Event::Invited`
(`username`, `host`), and `Command::Kick`, `Invite`, `SetTopic`, `SetMode` and `SetNamedMode` (`id`).

- When a server forwards a join to another channel, the refusal names that channel in `forwarded_to`. The
  `channel_joined` of it follows as the answer to your join.
- A message has the `username` of its sender beside the `host`. Your own message has neither where the
  server does not echo it, and messages you stored before have no `username`.
- The `username` and `host` of a person are known from their join and from the member list, without a
  question to the server. They go when you no longer share a channel, and the `account`, `realname` and
  `operator` with them, so somebody else who takes the nick never has them. When somebody you have a
  private chat with leaves, their picture, `away` and `bot` go too, until the server sends them again.
- A `whois` of a nick that nobody has is answered: `whois` is empty in `whois_received`. A `whois` also
  no longer brings back what an earlier one said about somebody who is gone.
- `member` reads one person in a channel, and says whether you may kick or ban them and which ranks you
  may give and take. `targets` says whether you may set the topic, change the modes, invite and delete
  what others said. The answer is `yes`, `no`, or `unknown` where servers differ and yours does not say.
  Offer what is unknown, and show the refusal when one comes. Send `request_modes` to know about the topic.
- `extended_bans` in the state holds how the server writes a ban that ends by itself, one that only
  mutes, and one for an account, and nothing for what it does not have.
- `set_highlights` takes the reader's own words. A message with one of them has `mentions_me`, as one
  with their nick does, and counts as a mention.
- `set_ignored` takes masks such as `*!*@spam.example`. What those people write arrives with `ignored`
  set and counts neither as unread nor as a mention, and nobody sees them typing. A `react` edit and
  `invited` have the `username` and `host` of the person where the server says them, to hold against the
  same masks.
- `mentions` and `matches_mask` are the two rules themselves, beside `fold`, for the messages you stored.
- Your nick mentions you right behind a colour code, in a `||spoiler||` and next to Chinese, Japanese,
  Thai or Korean too, and in any case of its letters.
- `our_modes_changed` comes when your own user modes change, with all of them. The state has them on a
  server with `draft/named-modes` too, and from the first line where one sends them with a `221`.
- A `whois` says in `encryption` whether each session is encrypted, plain or unknown, where it had
  `secure`. A server can keep that from you, so say nothing about an unknown one. `session_count` is how
  many connections somebody has, also where you may not see them.
- `channel_list_failed` comes when the server refuses your `list_channels`, stops in the middle of it for
  half a minute, or hangs up. The refusal is in it, and no other event brings it.
- `message_of_the_day` brings the whole message at once, or nothing when the server has none. Its lines no
  longer come as raw lines.
- Many joins, reactions, deletions or raw lines at once no longer make a server disconnect you. The first
  ones go out right away and the rest one after another, and your messages go out between them. The rest
  needs `tick`. When the connection goes, a command without an `id` that still waits is dropped
  without an event.
- Give a `kick`, `invite`, `set_topic`, `set_mode` or `set_named_mode` an `id`, and `send_confirmed` or
  `send_failed` with that id says how it ended, also when it never left. `confirms_commands` in the state
  says whether the server can do this. Leave `id` out, or null, to send it as before.
- `send_failed` has a new reason, `too_long`, for a command with an `id` that does not fit in one line.
- A join right after you leave the same channel is answered like any other, so a refusal comes as
  `channel_parted`, and joining again while you leave always reaches the server.
- A nick that the server refuses reaches you also while the engine tries to take your own nick back.
- Closing a gap, and catching up after a reconnect, no longer misses a message the server took in a few
  milliseconds late. Such a page can hold a message you have.

## 0.5.1

- What you send goes out as soon as the server can take it. Long lines, and with them every encrypted
  text, waited for about 5 seconds each. Now the first one leaves at once, and the ones after it as the
  server answers. On a server without `echo-message` and `labeled-response` they wait as before.
- A long text no longer makes `UnrealIRCd` and `ObbyIRCd` disconnect you for sending too much.
- A long message on a slow server no longer ends with `send_failed` while its last part is still on its way.
- Paging through history no longer misses messages that several people wrote in the same moment. A page
  can now hold a message you have, so look it up by its `msgid` before you add it.
- History before and after a message works on a server that takes only times, such as soju.
- The examples for Rust, C and Python print the last lines of a server that hangs up while they write,
  such as the reason in its `ERROR`. If your program started from one, read on after a write that fails.

## 0.5.0

Change your code for these, in every language:

- Pass the time with `handle_connected`, `handle_bytes`, `send` and `check_link`, as you did with
  `tick`: a monotonic one, and the wall clock, which is 0 when you do not know it.
- `handle_connected` asks whether the link is encrypted. The engine sends passwords only over one that
  is, unless you set `allow_insecure_login`.
- One function, `send`, takes every command. The function for each command is gone.
- `send` is the command for messages, notices and actions. You choose its `id`, and one `send_confirmed`
  or `send_failed` event comes back with it. `command_timed_out` is gone.
- `history` is the command that `fetch_history` was, and one `history_page` or `history_failed` event
  answers it.
- Call `seed_random` with 32 random bytes before you connect. A login with SCRAM and encrypted chats
  need them.
- The `plain` login is now `password`, which uses SCRAM when the server offers it. `scram` lost its
  `nonce`. In JSON the login names its kind in `type`, where it was `mechanism`.
- A nick the engine cannot use, and a field it does not know, are errors. The error names the field and
  never its value.
- A command without a connection comes back as `command_refused`.
- After `link_dead`, close your socket and call `handle_disconnected`. A `reconnect_after` event says
  when to try again. When there is nothing to retry, such as after a refused login, none comes, and
  `reconnect_abandoned` is gone.
- Changes to the model carry what changed. `message_edited` is what the changes for reactions and
  deletions were, and `member_changed`, `member_left` and `members_reset` replace
  `channel_members_changed`. `channel_joined` has the server's time in `at_ms`, or nothing when it
  sent none.
- `watched` has each nick the way you wrote it. Watch your nicks again when you log in to another
  account, because the list starts empty.
- While you are disconnected, `commands` and your own modes are empty.
- `keys_changed` comes after all other events that wait, so read events until there are none.
- A `history_page` without messages can close a gap that `history_gap` named.

In Rust:

- `Client::command` is now `Client::send`. `ModelChange::WhoisReceived` carries what `whois` returned,
  and `state()` holds what `voice_room`, `bots`, `allowed_commands` and `watch_list` gave.
- `Scram`, the SDP chunks and the parts of the encryption are private: the engine does that work.
- A type has the same name in every language, except `Event`, which is `ObbyEvent` elsewhere:

| 0.4              | 0.5                |
| ---------------- | ------------------ |
| `Change`         | `ModelChange`      |
| `Credentials`    | `SaslCredentials`  |
| `Phase`          | `ConnectionPhase`  |
| `Typing`         | `TypingState`      |
| `Participant`    | `VoiceParticipant` |
| `PresenceState`  | `VoicePresence`    |
| `Role`           | `VoiceRole`        |
| `Room`           | `VoiceRoom`        |
| `RoomKind`       | `VoiceRoomKind`    |
| `Signal`         | `VoiceSignal`      |
| `ToggleKind`     | `VoiceToggle`      |
| `TrackHint`      | `VoiceTrackHint`   |
| `proto::Message` | `RawMessage`       |
| `proto::Source`  | `MessageSource`    |
| `proto::Tag`     | `MessageTag`       |
| `proto::Tags`    | `MessageTags`      |

In TypeScript, Python and C:

- `model` is gone. Read the part you need with `state`, `targets`, `members`, `messages` and `person`.

In TypeScript:

- `ObbyAsyncClient` replaces `connect` in `obby-client/driver`. It keeps your chats over a lost
  connection: `attach` each new `WebSocket` to it. It also reads servers that leave out the line end,
  which most do.
- What the package throws is an `Error`.
- An optional field may be left out, or be `null`.

In Python:

- Write `Client({"nick": "me"})`. `from_config` and the keyword arguments are gone, and every value is
  a dict.

In C:

- `obby_client_new` takes JSON, and `obby_client_poll_events_json` returns the events. The config
  struct, the event kinds and the functions that read an event are gone.
- `obby_client_send` was `obby_client_command_from_json`. `obby_client_last_error` says what
  is wrong with JSON the engine could not read.
- The header works in C++.
