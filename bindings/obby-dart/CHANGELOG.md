## 0.5.0

Change your code for these:

- The package includes the engine for Android, iOS, macOS, Linux and Windows. Remove `libraryPath`
  from your code, and the library you shipped yourself.
- `ObbyClient` takes a `Config`. Write `ObbyClient(const Config(nick: 'me'))`.
- `send` takes every command, and the method per command is gone, `command` with a map included.
  Write `client.send(const CommandJoin(channel: '#obby'), monotonicMs, unixMs)` for
  `client.join('#obby')`. Its `ArgumentError` says what is wrong with a command.
- `handleConnected`, `handleBytes`, `send`, `checkLink` and `tick` take the time, as `monotonicMs`
  and `unixMs`. Call `tick` only when `pollTimeout` says so. `ObbyAsyncClient` does this itself.
- `handleConnected` needs `secure`, which says that the transport is encrypted to a server whose
  certificate was checked.
- `CommandSend` is what `sendMessage`, `sendNotice` and `sendAction` were. It has an `id` you choose,
  which comes back in one `ObbyEventSendConfirmed` or `ObbyEventSendFailed`, and a `kind`.
- `CommandHistory` is what `fetchHistory` was. The page comes as one `ObbyEventHistoryPage`.
- `ObbyEventCommandTimedOut` is gone. A message ends with `ObbyEventSendConfirmed` or
  `ObbyEventSendFailed`, and a request for history with its page or `ObbyEventHistoryFailed`.
- `ObbyAsyncClient` lives through reconnects: build it from a `Config` and `attach` each transport.
  Its `events` arrive as one list for each input. Call `connectFailed` when a connection does not
  open, and `ObbyEventReconnectAfter` says when to try again.
- `model` and `modelJson` are gone. Read the part you need with `state`, `targets`, `members`,
  `messages` and `person`.
- An `ArgumentError` names the field the engine cannot read and leaves out its value. A `Config`
  needs a valid nick, and an unknown field in its JSON is an error.
- `ObbyEventMaskListed` and `ObbyEventChannelListed` are now `ObbyEventMasksListed` and
  `ObbyEventChannelsListed`, `WhoisSession.idleSecs` is `idleS`, and `ObbyEventPersistenceChanged`
  has its `setting` and `active` in `status`.
- The model has the docs of every variant and value.
- The JSON of `SaslCredentials` names its kind in `type`, where it was `mechanism`.
- The fields of every type have Dart names, such as `replyTo` for `reply_to`.
- `ModelChangeMessageAdded` carries the message and the unread counts, and the other changes carry
  what changed. `ModelChangeMessageEdited` is what the changes for reactions and deletions were.
- `ReadMarker` says whether the server told us a marker, and `Redaction` who deleted a message.
- `MessageKindJoin` has `netjoin` and `MessageKindQuit` has `netsplit`, for people who come and go
  because two servers found or lost each other.
- `ObbyEventLineRefused` names the `command`, and leaves out the line.
- Needs Dart 3.10 or newer.

New:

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
- `ObbyEventHistoryGap` names a stretch of a chat that is missing. `ObbyEventEventsLost` says that
  you read events too late. Read your chats again when it comes.
- `CommandEncryption` starts an encrypted private chat. Call `seedRandom` and `loadKeys` first, and
  store what `ObbyEventKeysChanged` holds. `encryptFile` and `decryptFile` do the same for files.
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

## 0.4.0

## 0.3.0

## 0.2.0

- A method per command: `join`, `sendMessage`, `setTyping` and the rest, with `TypingState`.
- `connected` and `disconnected` are now `handleConnected` and `handleDisconnected`.
- Commands carry a `type` tag, matching every other binding.

## 0.1.3

## 0.1.2

## 0.1.1

- Publish through the release workflow.

## 0.1.0

- First release.
