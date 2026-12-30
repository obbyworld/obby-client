/// An async driver for [ObbyClient], which owns the clock and the poll loop.
///
/// A separate library from `obby_client.dart` on purpose: the sans-io engine and its manual loop
/// are untouched and keep working.
library;

import 'dart:async';
import 'dart:math';
import 'dart:typed_data';

import 'obby_client.dart';

/// Drives one [ObbyClient] over one transport after another, so its chats and settings outlive a
/// lost connection.
///
/// Call [attach] with every transport you open. The engine says when to open the next one with
/// [ObbyEventReconnectAfter]. A `Socket`, a `SecureSocket` and a `WebSocket` all fit.
///
/// ```dart
/// final driver = ObbyAsyncClient(const Config(nick: 'mynick'));
///
/// Future<void> connect() async {
///   try {
///     final socket = await SecureSocket.connect('irc.libera.chat', 6697);
///     driver.attach(socket, socket.add, secure: true);
///   } on IOException {
///     driver.connectFailed();
///   }
/// }
///
/// driver.events.listen((events) {
///   for (final event in events) {
///     if (event is ObbyEventRegistered) driver.send(const CommandJoin(channel: '#obby'));
///     if (event is ObbyEventReconnectAfter) Timer(Duration(milliseconds: event.afterMs), connect);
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
  void Function(List<int> data)? _write;
  Timer? _timer;
  bool _isClosed = false;

  /// What happened, together for each input. Never an empty list.
  Stream<List<ObbyEvent>> get events => _events.stream;

  /// Starts a new connection over a transport that is open: bytes in through [incoming], bytes out
  /// through [write]. [secure] says that it is encrypted to a server whose certificate was checked.
  ///
  /// It replaces the transport before it, which you close yourself.
  void attach(
    Stream<List<int>> incoming,
    void Function(List<int> data) write, {
    required bool secure,
  }) {
    detach();
    _write = write;
    client.seedRandom(Uint8List.fromList(List.generate(32, (_) => _random.nextInt(256))));
    client.handleConnected(secure: secure, _monotonicMs, _unixMs);
    pump();
    late final StreamSubscription<List<int>> subscription;
    // An event can end this link while more of its bytes wait in the stream.
    void ifCurrent(void Function() action) {
      if (identical(subscription, _incoming)) action();
    }

    _incoming = subscription = incoming.listen(
      (chunk) => ifCurrent(() {
        client.handleBytes(Uint8List.fromList(chunk), _monotonicMs, _unixMs);
        pump();
      }),
      onDone: () => ifCurrent(detach),
      onError: (Object _) => ifCurrent(detach),
      cancelOnError: true,
    );
  }

  /// Ends the connection, for a transport that died without saying so. Does nothing without one.
  void detach() {
    if (_write == null) return;
    _write = null;
    unawaited(_incoming?.cancel());
    _incoming = null;
    client.handleDisconnected();
    pump();
  }

  /// Reports that the transport you tried to open never opened, so the engine says when to try
  /// again. Does nothing while another one is attached.
  void connectFailed() {
    if (_write != null || _isClosed) return;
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
    // Without a transport the lines stay in the engine, which reports what it could not send.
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
  }

  void _tick() {
    client.tick(_monotonicMs, _unixMs);
    pump();
  }

  int get _monotonicMs => _clock.elapsedMilliseconds;

  int get _unixMs => DateTime.now().millisecondsSinceEpoch;

  /// Ends the connection and [events], and frees the engine.
  void close() {
    if (_isClosed) return;
    _isClosed = true;
    _timer?.cancel();
    unawaited(_incoming?.cancel());
    unawaited(_events.close());
    client.close();
  }
}
