## 0.8.2

- A message goes out at once also while the engine still asks about many channels after a login. It could wait up to
  9 seconds.
- `InspIRCd` no longer disconnects us after a long row of joins and reactions.
- After a restart, history has no gap in front of messages we sent ourselves.

## 0.8.1

- A pushed `MARKREAD` arrives in `ModelChangeReadMarkerMoved` also where the engine holds no message, so take away
  the notification of that chat up to that time. That includes a person who is not in `targets()`.
- A message whose push comes after the `MARKREAD` that covers it no longer counts as unread in a chat the engine
  holds.
- An encrypted chat is encrypted again after both people lost their connection, also when one of them comes back 17
  to 20 seconds after the other. It stayed open until the next message.

## 0.8.0

What an app has to change:

- Name `ObbyEventCaughtUp` in a `switch` that names every event.
- Stop waiting for an `ObbyEventHistoryPage` of every channel after a login: one with nothing new gets none. Wait
  for `ObbyEventCaughtUp` to know that nothing more is on its way.
- Expect an `ObbyEventHistoryGap` at each reconnect in the channels you heard from last. Their page closes it.
- Give `CommandForgetConversation` the `newest` message the reader saw, as `targets` tells it. When something newer
  came in the meantime, the conversation stays and no `ModelChangeConversationForgotten` comes.
- `restore` has a second argument, `caughtUpMs`, and it is required: the `atMs` of the last `ObbyEventCaughtUp` you
  got, so store each one. Give null when you never got one. An app that is stopped before that event then still finds
  everybody who wrote.
- Store which conversation you let go of with `CommandForgetConversation`, and the time of its `newest`. After a
  restart history can bring it back, so let go of it again when it comes back with nothing later.
- Handle `ModelChangeMessageReplaced`: remove the message at `key` and store the new one, without a notification.
- Answer our `PING` in a test server of your own, or `ObbyEventCaughtUp` does not come and we join late.

What is new:

- `ObbyEventCaughtUp` says once per connection, on every server, that the server is done with what the engine asks
  for by itself after the login: the channels it joins, what you missed in the chats, and how far you have read.
  Something can still be missing, since a server can have refused some of it. What you ask for with
  `CommandHistory` ends in its own events.
- `CommandReadPushed` takes in a line that a web push brought, also before you connect. A message arrives in
  `ModelChangeMessageAdded` with `pushed` set, a `MARKREAD` moves the marker up to the newest message you hold, and
  an `INVITE` arrives in `ObbyEventInvited`. A line that brings nothing new, or a message without a `time`, gives no
  event, so show nothing for it.
- The server's own copy of a pushed message replaces it in a `ModelChangeMessageReplaced`, since a push can hold only
  a part of the text or a wrong time.
- An encrypted message in a push has the `encryption` `MessageEncryptionUnreadable` and no text until that copy
  comes. A long one can be several pushes, and one that comes after that copy is announced and counted once more.
- How far you have read your private chats arrives before the member details of your channels. A chat you
  have read to its end is asked about only once something new comes, right after that message.
- Coming back to many channels takes fewer lines: the engine joins several with one line, joins none that the server
  puts you in by itself, and asks for the history of the channels that have something new. A channel with nothing
  new gets no page, but for the `ObbyEventHistoryPage` that closes a gap you know of. Each channel that is refused
  still tells you in its own `ModelChangeChannelParted`.
- A message to somebody who is gone ends in `ObbyEventSendFailed` also when you asked for their `WHOIS` right
  behind it.
- When the connection of both people of an encrypted chat drops at once, the chat is encrypted again within seconds,
  also when one of the two offers got lost.
- Somebody who takes the free nick of a contact and then changes it no longer shows as
  `EncryptionStateEstablished`. The new name is `EncryptionStateStopped`, and the next message to it offers to
  encrypt, which shows a changed key if it is somebody else.
- Of the old names of a person in an encrypted chat we keep the last ten, and every one the user wrote to. An
  `ObbyEventEncryptionChanged` with `EncryptionStateNone` says when one goes, and a text to that name then leaves as
  it is.
- `TargetSummary.renamedTo` is the new nick of somebody who changed it in an encrypted chat, also after a restart. A
  list of chats can leave out the old name while it has one and its `newest` is null. One that is
  `EncryptionStateStopped` without it is a contact.

## 0.7.1

- A command with an id also ends on a server without `labeled-response`: a kick, an invitation, a topic, a
  change of modes and `CommandManageBot`. It ends in `ObbyEventSendFailed` with the code and the text of a refusal
  that names the command, the channel, the person or the mode, and otherwise in `ObbyEventSendConfirmed` once the
  server is done with it. If you sent a `PING` of your own behind a command, you no longer need it.
- Give every command an id, on every server, or the refusal of a command without one can end the next.
- Without `labeled-response` each command with an id costs two lines, so a long row of them takes about twice as
  long.
- `ObbyEventSendConfirmed` for a command means that the server is done with it and did not refuse it. It can have
  done less, such as cut a topic or leave out a ban that another one covers, so show what is there now. Where
  `ClientState.confirmsCommands` is false, look also to see that it happened, since a server can refuse in a
  sentence alone. A bouncer can answer our `PING` there before the server answers the command, and then a refusal
  comes after `ObbyEventSendConfirmed` as an `ObbyEventRawLine`.
- `targets()` keeps the old name of an encrypted chat after a change of nick, as `EncryptionStateStopped`. A text
  to it was held back before as well, since somebody else can take the name. End encryption there to let go of it.
  A list of chats can leave out the ones that are `EncryptionStateStopped` and whose `newest` is null.
- `TargetSummary.encryption` says for each name whether a text to it leaves as it is: with `EncryptionStateNone`
  and `EncryptionStateOfferReceived`, and to somebody who is not in the list. That includes services, for which
  `mayKeep` is false. After `ObbyEventKeysRejected` no private text leaves.
- An offer to encrypt from somebody who then takes the name of a chat you encrypt is answered at once.

## 0.7.0

`Bot.commands` can be null now: null means that we asked and have no answer yet, and an empty list that it
has none.

A `switch` that names every case needs these new ones:

- `SendFailureInsecureLink`
- `WithheldReason.notEncrypted`
- `ModelChangeConversationForgotten`
- `CommandForgetConversation`, `CommandLogInAsOperator` and `CommandManageBot`

- A bot command whose name is more than one word is left out: one with a space, an `@`, or a character
  that does not show. So is one that begins with a `/` or a `:`.
- `Bot` has its `status`, whether it is `online`, its `realname`, its `channels` and its `transport`, each
  one null where the server does not say it.
- `ClientState.bots` has the ones that serve the network, share a channel with you or have a private chat
  with you. A bot goes when you leave the last channel you share. An operator sees every bot, also one that
  waits for an approval. `ObbyEventBotsChanged` comes for each one that comes, changes or goes.
- The `channels` of a bot follow its joins, parts and kicks. Its `realname` and `prefix` have no characters
  that do not show, and a bot or a channel whose name no message can reach is left out.
- `CommandForgetConversation` lets go of a private chat with its messages, and
  `ModelChangeConversationForgotten` says that it is gone. A new message brings it back, and a change of
  nick or a message the server repeats does not. A message on its way still ends in `ObbyEventSendConfirmed`
  or `ObbyEventSendFailed`. This holds as long as the client lives.
- `ObbyEventNamedModesOffered` comes on every server that lists its modes, and `ClientState.offeredModes` holds
  the same. Without `draft/named-modes` we take them from `PREFIX` and `CHANMODES`, with the names that extension
  has. A mode whose letter means something else on another server has its letter as its name.
  `CommandSetNamedMode` works there too.
- `CommandLogInAsOperator` logs you in as an operator, also on a server without labels. It ends in
  `ObbyEventSendConfirmed`, or in `ObbyEventSendFailed` with what the server says. The code is `NOTICE` when the
  server only wrote a sentence.
- A command with an id that carries a password ends in `SendFailureInsecureLink` when the link is not encrypted,
  also one to this computer, unless you set `allowInsecureLogin` in the `Config`.
- A command with an id that you send before the server lets us in ends at once in `SendFailureDisconnected`.
- `CommandManageBot` approves, suspends, unsuspends or deletes a bot, for an operator. It ends as
  `CommandLogInAsOperator` does, after an `ObbyEventBotsChanged` with what the bot is now.
- `encryptedOnly` in `CommandSend` sends the message encrypted or not at all. In a chat that is not encrypted it
  ends in `ObbyEventSendFailed`, withheld as `WithheldReason.notEncrypted`. The same new reason ends a message
  of an encrypted chat that waited its turn while you ended encryption, which was `notReady`.

## 0.6.0

`ChatMessage` needs `ignored` where you make one yourself. Pass `false`, or what `ObbyClient.matchesMask`
says of its sender.

- When a server forwards a join to another channel, `PartedRefused.forwardedTo` names that channel. Its
  `ModelChangeChannelJoined` follows as the answer to your join.
- `ChatMessage` has the `username` of its sender beside the `host`. Your own message has neither where the
  server does not echo it, and messages you stored before have no `username`.
- The `username` and `host` of a person are known from their join and from the member list, without a
  question to the server. They go when you no longer share a channel, and the `account`, `realname` and
  `operator` with them, so somebody else who takes the nick never has them. When somebody you have a
  private chat with leaves, their picture, `away` and `bot` go too, until the server sends them again.
- A `whois` of a nick that nobody has is answered: `ModelChangeWhoisReceived.whois` is null. A `whois` also
  no longer brings back what an earlier one said about somebody who is gone.
- `ObbyClient.member` reads one person in a channel, and says whether you may kick or ban them and which
  ranks you may give and take. `TargetSummary` says whether you may set the topic, change the modes, invite
  and delete what others said. The answer is `Allowed.yes`, `Allowed.no`, or `Allowed.unknown` where servers
  differ and yours does not say. Offer what is unknown, and show the refusal when one comes. Send
  `CommandRequestModes` to know about the topic.
- `ClientState.extendedBans` holds how the server writes a ban that ends by itself, one that only mutes,
  and one for an account, and null for what it does not have.
- `CommandSetHighlights` takes the reader's own words. A message with one of them has `mentionsMe`, as
  one with their nick does, and counts as a mention.
- `CommandSetIgnored` takes masks such as `*!*@spam.example`. What those people write arrives with
  `ignored` set and counts neither as unread nor as a mention, and nobody sees them typing. A `MessageEditReact` and
  `ObbyEventInvited` have the `username` and `host` of the person where the server says them, to hold against the
  same masks.
- `ObbyClient.mentions` and `ObbyClient.matchesMask` are the two rules themselves, beside
  `ObbyClient.fold`, for the messages you stored.
- Your nick mentions you right behind a colour code, in a `||spoiler||` and next to Chinese, Japanese,
  Thai or Korean too, and in any case of its letters.
- `ModelChangeOurModesChanged` comes when your own user modes change, with all of them. The state has them
  on a server with `draft/named-modes` too, and from the first line where one sends them with a `221`.
- A `WhoisSession` says in `encryption` whether it is encrypted, plain or unknown, where it had `secure`.
  A server can keep that from you, so say nothing about an unknown one. `Whois.sessionCount` is how many
  connections somebody has, also where you may not see them.
- `ObbyEventChannelListFailed` comes when the server refuses your `CommandListChannels`, stops in the middle of
  it for half a minute, or hangs up. The refusal is in it, and no other event brings it.
- `ObbyEventMessageOfTheDay` brings the whole message at once, or null when the server has none. Its lines no
  longer come as raw lines.
- Many joins, reactions, deletions or raw lines at once no longer make a server disconnect you. The first
  ones go out right away and the rest one after another, and your messages go out between them. The rest
  needs `tick`, which `ObbyAsyncClient` calls for you. When the connection goes, a command without an `id` that still waits is dropped
  without an event.
- Give a `CommandKick`, `CommandInvite`, `CommandSetTopic`, `CommandSetMode` or `CommandSetNamedMode` an
  `id`, and `ObbyEventSendConfirmed` or `ObbyEventSendFailed` with that id says how it ended, also when it
  never left. `ClientState.confirmsCommands` says whether the server can do this.
- `SendFailureTooLong` is a new reason, for a command with an `id` that does not fit in one line.
- A join right after you leave the same channel is answered like any other, so a refusal comes as
  `ModelChangeChannelParted`, and joining again while you leave always reaches the server.
- A nick that the server refuses reaches you also while the engine tries to take your own nick back.
- Closing a gap, and catching up after a reconnect, no longer misses a message the server took in a few
  milliseconds late. Such a page can hold a message you have.

## 0.5.1

- What you send goes out as soon as the server can take it. Long lines, and with them every encrypted
  text, waited for about 5 seconds each. Now the first one leaves at once, and the ones after it as the
  server answers. On a server without `echo-message` and `labeled-response` they wait as before.
- A long text no longer makes `UnrealIRCd` and `ObbyIRCd` disconnect you for sending too much.
- A long message on a slow server no longer ends with `ObbyEventSendFailed` while its last part is still on its way.
- Paging through history no longer misses messages that several people wrote in the same moment. A page
  can now hold a message you have, so look it up by its `msgid` before you add it.
- History before and after a message works on a server that takes only times, such as soju.
- Two values of a class of the model are equal when all they hold is equal, so a `ValueNotifier` stays
  quiet when you read the same again. `List` and `Map` themselves still need `listEquals` and
  `mapEquals`. Write a class without fields with `const`, and it is always the same value.

## 0.5.0

Change your code for these:

- The package includes the engine for Android, iOS, macOS, Linux and Windows. Remove `libraryPath`
  from your code, and the library you shipped yourself.
- `ObbyClient` takes a `Config`. Write `ObbyClient(const Config(nick: 'me'))`.
- `send` takes every command, and the method per command is gone, `command` with a map included.
  Write `client.send(const CommandJoin(channel: '#obby'), monotonicMs, unixMs)` for
  `client.join('#obby')`. Its `ArgumentError` says what is wrong with a command.
- `handleConnected`, `handleBytes`, `send`, `checkLink` and `tick` take the time, as `monotonicMs`
  and `unixMs`, which is 0 when you do not know it. Call `tick` only when `pollTimeout` says so.
  `ObbyAsyncClient` does this itself.
- `handleConnected` needs `secure`, which says that the transport is encrypted to a server whose
  certificate was checked.
- `CommandSend` is what `sendMessage`, `sendNotice` and `sendAction` were. It has an `id` you choose,
  which comes back in one `ObbyEventSendConfirmed` or `ObbyEventSendFailed`, and a `kind`.
- `CommandHistory` is what `fetchHistory` was. The page comes as one `ObbyEventHistoryPage`.
- `ObbyEventCommandTimedOut` is gone. A message ends with `ObbyEventSendConfirmed` or
  `ObbyEventSendFailed`, and a request for history with its page or `ObbyEventHistoryFailed`.
- `ObbyAsyncClient` lives through reconnects: build it from a `Config` and `attach` each `Socket`,
  or `attachStream` what is none, such as a WebSocket.
  It closes the socket itself, and it closes one that went silent.
  Its `events` arrive as one list for each input. Call `connectFailed` when a connection does not
  open, and `ObbyEventReconnectAfter` says when to try again.
- `ObbyEventReconnectAbandoned` is gone. No `ObbyEventReconnectAfter` comes when there is nothing to
  retry, such as after a refused login.
- `pollEventsJson` is gone, and `version` is static.
- `model` and `modelJson` are gone. Read the part you need with `state`, `targets`, `members`,
  `messages` and `person`.
- An `ArgumentError` names the field the engine cannot read and leaves out its value. A `Config`
  needs a valid nick, and an unknown field in its JSON is an error.
- `SaslCredentialsPassword` is what `SaslCredentialsPlain` was, and uses SCRAM when the server offers
  it. `SaslCredentialsScram` lost its `nonce`, so call `seedRandom` before you connect. The JSON of
  both names its kind in `type`, where it was `mechanism`.
- `CommandSetMetadata` has a `target`, which is you when you leave it out.
- `Whois.sessions` has one entry for each connection of the person, with the `idleS`, `signonMs`,
  `host` and `secure` that `idle_secs`, `signon_ms`, `actual_host` and `secure` were.
- `Invitation.createdMs` was `created`. `VoiceSignalJoin` and `VoiceSignalLeave` lost their `channel`,
  and an offer and an answer their `chunk`.
- The fields of every type have Dart names, such as `replyTo` for `reply_to`.
- `ModelChangeMessageAdded` carries the message and the unread counts, and the other changes carry
  what changed. `ModelChangeMessageEdited` is what the changes for reactions and deletions were.
- `ModelChangeChannelJoined` has the server's time in `atMs`, or null when it sent none.
- `ReadMarker` says whether the server told us a marker, and `Redaction` who deleted a message.
- `MessageKindJoin` has `netjoin` and `MessageKindQuit` has `netsplit`, for people who come and go
  because two servers found or lost each other.
- `ObbyEventLineRefused` names the `command`, and leaves out the line.
- `Watched.nick` is the nick the way you wrote it. Watch your nicks again when you log in to another
  account, because the list starts empty.
- While you are disconnected, `ClientState.commands` and your own modes are empty.
- Needs Dart 3.10 or newer.

New:

- Every variant and value has its documentation.
- `state`, `targets`, `members`, `messages` and `person` read one part of the model.
- `TargetSummary` has the unread counts of a chat, and for a private one the `person`, whether they
  are `online`, the `encryption` and the `safetyNumber`. `channelMetadata` is what the server holds
  about a channel, and `person` has the metadata of a person.
- `ClientState.services` has the addresses of the services of the server, such as its file hosts.
- `ClientState` has the `loginStep` that waits for an answer, the `bouncerNetworks`, the
  `offeredModes` and the `persistence`, for a listener who comes after their events.
- `ClientState.can` says whether replies, reactions and deletions work on this server.
  A command the server would drop comes back as `ObbyEventCommandRefused`.
- `CommandRunBotCommand` runs a command of a bot, in public or in private, and checks its options
  first. `BotCommand` has those `options` and says where it runs. The engine asks the bots for their
  commands itself, and no bot gets a name that belongs to operators or services.
- `TargetSummary.mayWrite` is false in a moderated channel where we have no rank.
- A command without a connection ends in a `CommandRefused` with `RefusalDisconnected`, unless the
  engine remembers it for the next one, such as an away message or a watched nick.
- `restore` starts from the chats you stored, `ObbyClient.edited` applies an edit to a stored
  message, and `mayKeep` says whether you may store what the user writes to a chat.
- `ObbyEventHistoryGap` names a stretch of a chat that is missing. An `ObbyEventHistoryPage`
  closes it, also one without messages. `ObbyEventEventsLost` says that you read events too late.
  Read your chats again when it comes.
- `CommandEncryption` starts an encrypted private chat. Call `seedRandom` and `loadKeys` first, and
  store what `ObbyEventKeysChanged` holds. It comes after all other events that
  wait. `encryptFile` and `decryptFile` do the same for files.
- `CommandRegister`, `CommandAnswerLogin`, `CommandManageTwoFactor` and the commands beside them
  create, recover and protect an account.
- `CommandKick`, `CommandSetMode`, `CommandListMasks`, `CommandInvite` and `CommandListChannels`.
- `CommandRegisterPush`, `CommandSetPersistence` and `CommandManageBouncer`.
- `ClientState.call` has the call you are in, and `ObbyEventCallEnded` says why one ended.
- `ChatMessage` has `mentionsMe`, `tags`, `host`, `context` and `recipient` for whispers, and
  `invokedBy` for the bot command that a reply answers.
- `updateConfig` changes the settings, `reconnectNow` connects at once, and `checkLink` asks for a
  sign of life, or for the retry that waits.
- A client you forget to close is freed when Dart collects it.
- Dart refuses to send a client to another isolate.

Fixed:

- Your own reactions and deletions show on a server without `echo-message`.
- Everybody leaves in a netsplit of more than 1024 people.

## 0.4.1

- Updates two libraries that had security problems, and limits how deep the JSON in a tag can nest.

## 0.4.0

- A line ends at any CR or LF, and a line that holds one is never sent.
- A reconnect asks for history one chat at a time, the open one first.
- Any bytes from the server count as proof that the link is alive.

## 0.3.0

- `ObbyAsyncClient` drives the engine and gives you its events as a stream.
- The events and the model are typed.
- Whois, bots, invitations, tokens and renamed channels.

## 0.2.0

- A method per command: `join`, `sendMessage`, `setTyping` and the rest, with `TypingState`.
- `connected` and `disconnected` are now `handleConnected` and `handleDisconnected`.
- Commands carry a `type` tag, matching every other binding.

## 0.1.1

- Publish through the release workflow.

## 0.1.0

- First release.
