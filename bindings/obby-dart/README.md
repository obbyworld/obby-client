# obby_client

**Write the interface. This handles IRC.**

An IRCv3 engine with the client model built in, for Dart and Flutter. It parses the protocol,
negotiates capabilities, authenticates, and keeps channels, members, conversations and their
messages. It does no I/O: you feed it bytes and the time, it tells you what happened and what to
send.

```sh
dart pub add obby_client
```

The package includes the native engine for Android, iOS, macOS, Linux and Windows, and Dart puts the
right one into your app when you build or run it. There is nothing else to install. Build a command
line app with `dart build cli`, because `dart compile` refuses packages with a native library.

```dart
import 'package:obby_client/obby_client.dart';

final client = ObbyClient(const Config(nick: 'mynick'));
client.handleConnected(secure: true, monotonicMs, unixMs); // socket is a SecureSocket

socket.listen((data) {
  client.handleBytes(data, monotonicMs, unixMs);
  for (final event in client.pollEvents()) render(event);
  for (var bytes = client.pollTransmit(); bytes != null; bytes = client.pollTransmit()) {
    socket.add(bytes);
  }
});

client.send(const CommandJoin(channel: '#obby'), monotonicMs, unixMs);
client.close();
```

Call `close` when finished, so the native memory is free at once. One client belongs to one isolate,
and Dart refuses to send it to another, so give each isolate its own.

## The async driver

`ObbyAsyncClient`, from `package:obby_client/obby_client_async.dart`, owns the loop and the clock.
You open the transport and `attach` it, and the driver keeps the chats when you attach the next one
after a lost connection.

```dart
import 'package:obby_client/obby_client_async.dart';

final driver = ObbyAsyncClient(const Config(nick: 'mynick'));

Future<void> connect() async {
  try {
    final socket = await SecureSocket.connect('irc.libera.chat', 6697);
    driver.attach(socket, socket.add, secure: true);
  } on IOException {
    driver.connectFailed();
  }
}

driver.events.listen((events) {
  for (final event in events) {
    if (event is ObbyEventRegistered) driver.send(const CommandJoin(channel: '#obby'));
    if (event is ObbyEventReconnectAfter) Timer(Duration(milliseconds: event.afterMs), connect);
  }
});
await connect();
```

## Build from source

In a checkout of <https://github.com/obbyworld/obby-client>, or with a git dependency on it, Dart
builds the engine from source. Install [rustup](https://rustup.rs) first, and the Android NDK or
Xcode when you build for a phone. The first build downloads the Rust toolchain.

```sh
cd bindings/obby-dart
dart pub get && dart test
```
