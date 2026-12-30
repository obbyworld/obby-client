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
client.handleConnected(secure: true); // socket is a SecureSocket
client.tick(monotonicMs, unixMs);

socket.listen((data) {
  client.handleBytes(data);
  for (final event in client.pollEvents()) render(event);
  for (var bytes = client.pollTransmit(); bytes != null; bytes = client.pollTransmit()) {
    socket.add(bytes);
  }
});

client.send(const CommandJoin(channel: '#obby'));
client.close();
```

Call `close` when finished, so the native memory is free at once. One client belongs to one isolate,
and Dart refuses to send it to another, so give each isolate its own.

## The async driver

`ObbyAsyncClient`, from `package:obby_client/obby_client_async.dart`, owns the loop above so you
don't have to write it: it flushes `pollTransmit`, ticks the clock, schedules the next `tick` from
`pollTimeout()` with a `Timer`, and hands you the events as a `Stream`.

```dart
import 'package:obby_client/obby_client_async.dart';

final socket = await Socket.connect('irc.libera.chat', 6667);
const config = Config(nick: 'mynick');
final driver = ObbyAsyncClient(config, socket, socket.add, secure: false);

await for (final event in driver.events) {
  if (event is ObbyEventRegistered) driver.send(const CommandJoin(channel: '#obby'));
}
```

The manual loop shown above still works: the async driver is an optional convenience over it, not
a replacement for it.

## Build from source

In a checkout of <https://github.com/obbyworld/obby-client>, or with a git dependency on it, Dart
builds the engine from source. Install [rustup](https://rustup.rs) first, and the Android NDK or
Xcode when you build for a phone. The first build downloads the Rust toolchain.

```sh
cd bindings/obby-dart
dart pub get && dart test
```
