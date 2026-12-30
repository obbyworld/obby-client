/// An async driver for [ObbyClient], which owns the clock and the poll loop.
library;

import 'dart:async';
import 'dart:io';
import 'dart:math';
import 'dart:typed_data';

import 'obby_client.dart';

export 'obby_client.dart';

/// Drives one [ObbyClient] over one socket after another, so its chats and settings outlive a
/// lost connection.
///
/// Call [attach] with every [Socket] or [SecureSocket] you open. When one closes, and when you report
/// with [connectFailed] that one did not open, [ObbyEventReconnectAfter] says when to open the next.
/// A later one replaces the wait before it.
///
/// ```dart
/// final irc = ObbyAsyncClient(const Config(nick: 'mynick'));
///
/// Future<void> connect() async {
///   try {
///     final socket = await SecureSocket.connect('irc.example.org', 6697);
///     irc.attach(socket, secure: true);
///   } on IOException {
///     irc.connectFailed();
///   }
/// }
///
/// Timer? retry;
/// irc.events.listen((events) {
///   for (final event in events) {
///     if (event is ObbyEventRegistered) irc.send(const CommandJoin(channel: '#obby'));
///     if (event is ObbyEventReconnectAfter) {
///       retry?.cancel();
///       retry = Timer(Duration(milliseconds: event.afterMs), connect);
///     }
///   }
/// });
/// await connect();
/// ```
class ObbyAsyncClient {
  ObbyAsyncClient(Config config) : client = ObbyClient(config);

  /// The engine. Read from it freely, and call [pump] after you changed something on it.
  final ObbyClient client;

  final _clock = Stopwatch()..start();
  final _random = Random.secure();
  final _events = StreamController<List<ObbyEvent>>();
  StreamSubscription<Uint8List>? _incoming;
  void Function(Uint8List bytes)? _write;
  void Function()? _close;
  Timer? _timer;
  bool _isClosed = false;

  /// What happened, together for each input. Never an empty list.
  Stream<List<ObbyEvent>> get events => _events.stream;

  /// Starts a new connection over a socket that is open, in place of the one before it. The driver
  /// closes the socket when it is done with it. [secure] says that it is encrypted to a server whose
  /// certificate was checked.
  void attach(Socket socket, {required bool secure}) {
    final close = socket.destroy;
    // a write that fails says so here alone, and ends the program when nobody listens
    socket.done.then((_) {}, onError: (Object _) => _ended(close));
    attachStream(socket, write: socket.add, close: close, secure: secure);
  }

  /// Like [attach], for a connection that is no [Socket], such as a WebSocket. The driver gives each
  /// line to [write] with its line end, and calls [close] once when it is done with the connection.
  void attachStream(
    Stream<Uint8List> incoming, {
    required void Function(Uint8List bytes) write,
    required void Function() close,
    required bool secure,
  }) {
    _drop();
    if (_isClosed) return close();
    _write = write;
    _close = close;
    client.seedRandom(Uint8List.fromList(List.generate(32, (_) => _random.nextInt(256))));
    client.handleConnected(secure: secure, _monotonicMs, _unixMs);
    pump();
    _incoming = incoming.listen(
      (chunk) {
        client.handleBytes(chunk, _monotonicMs, _unixMs);
        pump();
      },
      onDone: () => _ended(close),
      onError: (Object _) => _ended(close),
    );
  }

  void _ended(void Function() close) {
    if (identical(close, _close)) detach();
  }

  /// Closes the connection, for one that died without saying so. Does nothing without one.
  void detach() {
    if (_close == null) return;
    _drop();
    client.handleDisconnected();
    pump();
  }

  /// Reports that the socket you tried to open never opened, so the engine says when to try
  /// again. Does nothing while another one is attached.
  void connectFailed() {
    if (_close != null || _isClosed) return;
    client.handleDisconnected();
    pump();
  }

  /// Do something on this connection now.
  void send(Command command) {
    client.send(command, _monotonicMs, _unixMs);
    pump();
  }

  /// Ask the server for a sign of life now, or for the retry that waits. Call it when the app
  /// resumes or the network changes.
  void checkLink() {
    client.checkLink(_monotonicMs, _unixMs);
    pump();
  }

  /// Writes what the engine wants to send, hands out its events, and sets the next timer.
  void pump() {
    if (_isClosed) return;
    // Without a connection the lines stay in the engine, which reports what it could not send.
    if (_write case final write?) {
      for (var bytes = client.pollTransmit(); bytes != null; bytes = client.pollTransmit()) {
        write(bytes);
      }
    }
    final events = client.pollEvents();
    if (events.isNotEmpty) _events.add(events);
    _timer?.cancel();
    if (client.pollTimeout() case final due?) {
      _timer = Timer(Duration(milliseconds: max(0, due - _monotonicMs)), _tick);
    }
    if (events.any((event) => event is ObbyEventLinkDead)) detach();
  }

  void _drop() {
    unawaited(_incoming?.cancel());
    final close = _close;
    _incoming = _write = _close = null;
    close?.call();
  }

  void _tick() {
    client.tick(_monotonicMs, _unixMs);
    pump();
  }

  int get _monotonicMs => _clock.elapsedMilliseconds;

  int get _unixMs => DateTime.now().millisecondsSinceEpoch;

  /// Closes the connection, ends [events] and frees the engine.
  void close() {
    if (_isClosed) return;
    _isClosed = true;
    _timer?.cancel();
    _drop();
    unawaited(_events.close());
    client.close();
  }
}
