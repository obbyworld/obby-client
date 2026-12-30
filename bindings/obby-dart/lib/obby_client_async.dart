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
  StreamSubscription<List<int>>? _incoming;
  Socket? _socket;
  Timer? _timer;
  bool _isClosed = false;

  /// What happened, together for each input. Never an empty list.
  Stream<List<ObbyEvent>> get events => _events.stream;

  /// Starts a new connection over a socket that is open, in place of the one before it. The driver
  /// closes the socket when it is done with it. [secure] says that it is encrypted to a server whose
  /// certificate was checked.
  void attach(Socket socket, {required bool secure}) {
    _dropSocket();
    // a write that fails says so here alone, and ends the program when nobody listens
    socket.done.then((_) {}, onError: (Object _) => _ended(socket));
    if (_isClosed) return socket.destroy();
    _socket = socket;
    client.seedRandom(Uint8List.fromList(List.generate(32, (_) => _random.nextInt(256))));
    client.handleConnected(secure: secure, _monotonicMs, _unixMs);
    pump();
    _incoming = socket.listen(
      (chunk) {
        client.handleBytes(chunk, _monotonicMs, _unixMs);
        pump();
      },
      onDone: () => _ended(socket),
      onError: (Object _) => _ended(socket),
    );
  }

  void _ended(Socket socket) {
    if (identical(socket, _socket)) detach();
  }

  /// Closes the connection, for one that died without saying so. Does nothing without one.
  void detach() {
    if (_socket == null) return;
    _dropSocket();
    client.handleDisconnected();
    pump();
  }

  /// Reports that the socket you tried to open never opened, so the engine says when to try
  /// again. Does nothing while another one is attached.
  void connectFailed() {
    if (_socket != null || _isClosed) return;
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
    // Without a socket the lines stay in the engine, which reports what it could not send.
    if (_socket case final socket?) {
      for (var bytes = client.pollTransmit(); bytes != null; bytes = client.pollTransmit()) {
        socket.add(bytes);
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

  void _dropSocket() {
    unawaited(_incoming?.cancel());
    _socket?.destroy();
    _incoming = _socket = null;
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
    _dropSocket();
    unawaited(_events.close());
    client.close();
  }
}
