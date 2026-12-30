# obby_client

**Write the interface. This handles IRC.**

This is an IRCv3 engine for Dart and Flutter, written in Rust. It speaks the protocol, logs in, and
keeps the channels, members and messages, so you can start with the part that people see.

```sh
dart pub add obby_client
```

The package brings the engine for Android, iOS, macOS, Linux and Windows, so there is nothing else to
install. Build a command line app with `dart build cli`, because `dart compile` refuses packages with a
native library.

## A whole client

This program joins a channel, prints what people say, and connects again when the connection is lost.

```dart
import 'dart:async';
import 'dart:io';

import 'package:obby_client/obby_client_async.dart';

final irc = ObbyAsyncClient(const Config(nick: 'mynick'));

Future<void> connect() async {
  try {
    final socket = await SecureSocket.connect('irc.example.org', 6697);
    irc.attach(socket, secure: true);
  } on IOException {
    irc.connectFailed();
  }
}

Future<void> main() async {
  Timer? retry;
  unawaited(connect());
  await for (final event in irc.events.expand((events) => events)) {
    switch (event) {
      case ObbyEventRegistered():
        irc.send(const CommandJoin(channel: '#obby'));
      case ObbyEventModelChanged(change: ModelChangeMessageAdded(:final target, :final message)):
        print('$target <${message.sender}> ${message.text}');
      case ObbyEventReconnectAfter(:final afterMs):
        retry?.cancel();
        retry = Timer(Duration(milliseconds: afterMs), connect);
      case _:
    }
  }
}
```

`ObbyAsyncClient` owns the clock and the timers. Call `irc.checkLink()` when the app resumes or the
network changes, and `irc.close()` when you are done.

`irc.client` is the engine itself. Read what you want to show from it at any time: `state()`,
`targets()`, `members(channel)`, `messages(chat)` and `person(nick)`.

List every event in your `switch`, without the `case _` above, and Dart tells you about the new ones
after an update. One client belongs to one isolate.

## Build from source

In a checkout of <https://github.com/obbyworld/obby-client>, or with a git dependency on it, Dart builds
the engine itself. Install [rustup](https://rustup.rs) first, and the Android NDK or Xcode when you
build for a phone.
