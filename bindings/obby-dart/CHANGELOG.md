## 0.5.0

- The package includes the engine for Android, iOS, macOS, Linux and Windows. Remove `libraryPath`
  from your code, and the library you shipped yourself.
- `send` takes every command, and the method per command is gone, `command` with a map included.
  Write `client.send(const CommandJoin(channel: '#obby'))` for `client.join('#obby')`.
- `CommandSend` is what `sendMessage`, `sendNotice` and `sendAction` were. It has an `id` you choose,
  which comes back in one `ObbyEventSendConfirmed` or `ObbyEventSendFailed`, and a `kind`.
- `CommandHistory` is what `fetchHistory` was.
- A client you forget to close is freed when Dart collects it.
- Dart refuses to send a client to another isolate.
- `ObbyAsyncClient` lives through reconnects: build it from a `Config` and `attach` each transport.
  Its `events` arrive as one list for each input.
- `ObbyEventEventsLost` says that you read events too late. Read your chats again when it comes.
- `ObbyEventCommandTimedOut` is gone. A message ends with `ObbyEventSendConfirmed` or
  `ObbyEventSendFailed`, and a request for history with its page or `ObbyEventHistoryFailed`.
- Needs Dart 3.10 or newer.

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
