/// The Obby IRCv3 client engine, over its C ABI.
///
/// The engine opens no socket and reads no clock. A host feeds it bytes and time, and drains bytes,
/// events and the next deadline back out. Every method here mirrors one on the Rust side.
library;

import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:typed_data';

import 'package:ffi/ffi.dart';

import 'src/bindings.dart';
import 'types.dart';

export 'types.dart';

/// SASL credentials for authenticating during registration, built by a host to hand to
/// [ObbyClient.new] or [ObbyClient.fromConfig].
///
/// Distinct from the generated [SaslCredentials], which decodes the same wire shape coming back
/// out of a [Config] a host reads, rather than building one to send.
class SaslCredentialsInput {
  SaslCredentialsInput._(this._json);

  final Map<String, dynamic> _json;

  /// `PLAIN`: a username and password sent in the clear. Only safe once the connection is over
  /// TLS, since nothing else protects them.
  factory SaslCredentialsInput.plain({required String username, required String password}) {
    return SaslCredentialsInput._({
      'mechanism': 'plain',
      'username': username,
      'password': password,
    });
  }

  /// `EXTERNAL`: authenticates with the TLS client certificate already on the connection, so no
  /// password is needed at all.
  factory SaslCredentialsInput.external() =>
      SaslCredentialsInput._({'mechanism': 'external'});

  /// `SCRAM-SHA-256`: proves the password without ever putting it on the wire. Preferred over
  /// [SaslCredentialsInput.plain] wherever the server offers it.
  factory SaslCredentialsInput.scram({
    required String username,
    required String password,
    required String nonce,
  }) {
    return SaslCredentialsInput._({
      'mechanism': 'scram',
      'username': username,
      'password': password,
      'nonce': nonce,
    });
  }

  /// The wire shape the engine's `Credentials` type expects.
  Map<String, dynamic> toJson() => _json;
}

/// One connection.
///
/// Call [close] when finished. The engine holds native memory that Dart's collector knows nothing
/// about, so nothing releases it on your behalf.
///
/// One client belongs to one isolate. The native handle is not synchronised, so sending its address
/// to another isolate and rebuilding it there is undefined behaviour, not merely a race. Give each
/// isolate its own client.
///
/// ```dart
/// final client = ObbyClient(nick: 'me');
/// final socket = await Socket.connect('irc.libera.chat', 6667);
/// client.handleConnected();
///
/// socket.listen((chunk) {
///   client.handleBytes(chunk);
///   client.tick(stopwatch.elapsedMilliseconds, DateTime.now().millisecondsSinceEpoch);
///
///   for (final event in client.pollEvents()) {
///     if (event is ObbyEventRegistered) {
///       client.send(const CommandJoin(channel: '#obby'));
///     }
///   }
///   for (var out = client.pollTransmit(); out != null; out = client.pollTransmit()) {
///     socket.add(out);
///   }
/// });
/// ```
class ObbyClient {
  ObbyClient._(this._bindings, this._handle);

  final Bindings _bindings;
  Pointer<ObbyClientHandle> _handle;

  /// Open a connection's engine.
  ///
  /// Only [nick] is required; the engine defaults everything else.
  factory ObbyClient({
    required String nick,
    String? username,
    String? realname,
    String? password,
    SaslCredentialsInput? sasl,
    int? retention,
    List<String>? altNicks,
    String? libraryPath,
  }) {
    return ObbyClient.fromConfig({
      'nick': nick,
      if (username != null) 'username': username,
      if (realname != null) 'realname': realname,
      if (password != null) 'password': password,
      if (sasl != null) 'sasl': sasl,
      if (retention != null) 'retention': retention,
      if (altNicks != null) 'alt_nicks': altNicks,
    }, libraryPath: libraryPath);
  }

  /// Open a connection's engine from a config map already in the wire shape.
  ///
  /// For a host that already has a config to hand, built or loaded some other way. Only `nick` is
  /// required in [config]; every other field has a default.
  factory ObbyClient.fromConfig(Map<String, dynamic> config, {String? libraryPath}) {
    final bindings = Bindings(_load(libraryPath));
    final json = _encodeConfig(config).toNativeUtf8();
    try {
      final handle = bindings.newClient(json);
      if (handle == nullptr) {
        throw ArgumentError.value(config, 'config', 'the engine refused it');
      }
      return ObbyClient._(bindings, handle);
    } finally {
      calloc.free(json);
    }
  }

  /// The engine reads a missing field as its default, and refuses a null one.
  static String _encodeConfig(Map<String, dynamic> config) =>
      jsonEncode({...config}..removeWhere((_, value) => value == null));

  static DynamicLibrary _load(String? path) {
    if (path != null) {
      return DynamicLibrary.open(path);
    }
    final name = Platform.isWindows
        ? 'obby_ffi.dll'
        : Platform.isMacOS
        ? 'libobby_ffi.dylib'
        : 'libobby_ffi.so';
    for (final profile in ['release', 'debug']) {
      final candidate = '../../target/$profile/$name';
      if (File(candidate).existsSync()) {
        return DynamicLibrary.open(candidate);
      }
    }
    return DynamicLibrary.open(name);
  }

  void _alive() {
    if (_handle == nullptr) {
      throw StateError('this client is closed');
    }
  }

  /// Tell the engine the transport is up. Queues the registration burst.
  void handleConnected() {
    _alive();
    _bindings.handleConnected(_handle);
  }

  /// Tell the engine its transport died. The model survives, so a reconnect resumes from it.
  void handleDisconnected() {
    _alive();
    _bindings.handleDisconnected(_handle);
  }

  /// Replace the settings. They apply from the next connection on, so call [reconnectNow] to use
  /// them at once.
  ///
  /// ```dart
  /// client.updateConfig(const Config(nick: 'newnick'));
  /// client.reconnectNow();
  /// ```
  void updateConfig(Config config) {
    _alive();
    final json = _encodeConfig(config.toJson()).toNativeUtf8();
    try {
      if (!_bindings.updateConfig(_handle, json)) {
        throw ArgumentError.value(config, 'config', 'the engine refused it');
      }
    } finally {
      calloc.free(json);
    }
  }

  /// Connect again without waiting. Sends [ObbyEventReconnectAfter] with no delay, and
  /// [ObbyEventLinkDead] first when a link is still open.
  void reconnectNow() {
    _alive();
    _bindings.reconnectNow(_handle);
  }

  /// Ask the server for a sign of life now, and send [ObbyEventLinkDead] within seconds if none
  /// comes. Call it when the app resumes or the network changes.
  void checkLink(int monotonicMs, int unixMs) {
    _alive();
    _bindings.checkLink(_handle, monotonicMs, unixMs);
  }

  /// Feed whatever the transport read. Partial lines are held until the rest arrives.
  void handleBytes(Uint8List data) {
    _alive();
    if (data.isEmpty) {
      return;
    }
    final buffer = calloc<Uint8>(data.length);
    try {
      buffer.asTypedList(data.length).setAll(0, data);
      _bindings.handleBytes(_handle, buffer, data.length);
    } finally {
      calloc.free(buffer);
    }
  }

  /// Bytes to write to the transport, or null when there are none.
  Uint8List? pollTransmit() {
    _alive();
    final bytes = _bindings.pollTransmit(_handle);
    if (bytes.ptr == nullptr || bytes.len == 0) {
      return null;
    }
    // copy before freeing: the returned list would otherwise view memory we are about to release
    final copy = Uint8List.fromList(bytes.ptr.asTypedList(bytes.len));
    _bindings.freeBytes(bytes);
    return copy;
  }

  /// Every event queued since the last call, as the typed [ObbyEvent].
  ///
  /// One crossing per drain rather than one per event, because a call over this boundary costs the
  /// same whether it carries one event or a hundred.
  ///
  /// ```dart
  /// for (final event in client.pollEvents()) {
  ///   switch (event) {
  ///     case ObbyEventRegistered(:final nick):
  ///       print('registered as $nick');
  ///     case ObbyEventModelChanged(:final change):
  ///       print(change);
  ///     case ObbyEventServerReply(:final severity, :final code, :final text):
  ///       print('${severity.wire} $code $text');
  ///     default:
  ///       break;
  ///   }
  /// }
  /// ```
  List<ObbyEvent> pollEvents() =>
      pollEventsJson().map(ObbyEvent.fromJson).toList();

  /// Every event queued since the last call, as the raw wire map, for a host that wants the
  /// escape hatch rather than the typed [pollEvents].
  ///
  /// An event's `type` names it, in `snake_case`, and the rest of the map is that event's fields.
  List<Map<String, dynamic>> pollEventsJson() {
    _alive();
    final decoded = _takeString(_bindings.pollEvents(_handle));
    if (decoded == null) {
      return const [];
    }
    final parsed = jsonDecode(decoded);
    if (parsed is! List) {
      return const [];
    }
    return parsed.whereType<Map<String, dynamic>>().toList();
  }

  /// Everything the connection knows: channels, members, conversations, messages.
  Model model() => Model.fromJson(modelJson());

  /// Everything the connection knows, as the raw wire map, for a host that wants the escape
  /// hatch rather than the typed [model].
  Map<String, dynamic> modelJson() {
    _alive();
    return _takeJson(_bindings.modelJson(_handle)) as Map<String, dynamic>;
  }

  /// The connection itself: phase, nick, capabilities, server settings, bots and calls.
  ClientState state() {
    _alive();
    return ClientState.fromJson(
      _takeJson(_bindings.stateJson(_handle)) as Map<String, dynamic>,
    );
  }

  /// Every channel and private conversation, without members and messages.
  List<TargetSummary> targets() {
    _alive();
    return _takeList(_bindings.targetsJson(_handle), TargetSummary.fromJson);
  }

  /// Everyone in a channel we are in.
  List<Member> members(String channel) {
    _alive();
    return _withString(
      channel,
      (channel) => _takeList(_bindings.membersJson(_handle, channel), Member.fromJson),
    );
  }

  /// Up to [limit] messages, oldest first: the newest ones older than [before], or the newest of
  /// all without it.
  ///
  /// ```dart
  /// final page = client.messages('#obby');
  /// final older = client.messages('#obby', before: page.first.key);
  /// ```
  List<ChatMessage> messages(String target, {MessageKey? before, int limit = 50}) {
    _alive();
    final key = before == null ? nullptr : calloc<ObbyMessageKey>();
    try {
      if (before != null) {
        key.ref
          ..timeMs = before.timeMs
          ..seq = before.seq;
      }
      return _withString(
        target,
        (target) => _takeList(
          _bindings.messagesJson(_handle, target, key, limit),
          ChatMessage.fromJson,
        ),
      );
    } finally {
      if (key != nullptr) {
        calloc.free(key);
      }
    }
  }

  /// What we know about someone, or null when we know nothing.
  Person? person(String nick) {
    _alive();
    return _withString(nick, (nick) {
      final json = _takeJson(_bindings.personJson(_handle, nick));
      return json == null ? null : Person.fromJson(json as Map<String, dynamic>);
    });
  }

  /// A message you stored, with the edit of an [ModelChangeMessageEdited] applied to it.
  ///
  /// [casemapping] is the server's `CASEMAPPING` token, which decides which reactions are by the
  /// same person. It needs no client, so any isolate may call it.
  static ChatMessage edited(
    ChatMessage message,
    MessageEdit edit, {
    String casemapping = '',
    String? libraryPath,
  }) {
    final bindings = _bindingsOf(libraryPath);
    return using((arena) {
      final result = bindings.editedJson(
        jsonEncode(message.toJson()).toNativeUtf8(allocator: arena),
        jsonEncode(edit.toJson()).toNativeUtf8(allocator: arena),
        casemapping.toNativeUtf8(allocator: arena),
      );
      if (result == nullptr) {
        throw ArgumentError.value(edit, 'edit', 'the engine refused it');
      }
      final json = result.toDartString();
      bindings.freeString(result);
      return ChatMessage.fromJson(jsonDecode(json) as Map<String, dynamic>);
    });
  }

  /// Fold a nick or a channel name the way the server does, so two spellings of one name compare
  /// equal.
  ///
  /// [casemapping] is the server's `CASEMAPPING` token, from [ClientState.isupport]. It needs no
  /// client, so any isolate may call it.
  static String fold(String name, {String casemapping = '', String? libraryPath}) {
    final bindings = _bindingsOf(libraryPath);
    return using((arena) {
      final folded = bindings.fold(
        name.toNativeUtf8(allocator: arena),
        casemapping.toNativeUtf8(allocator: arena),
      );
      final text = folded.toDartString();
      bindings.freeString(folded);
      return text;
    });
  }

  static final _opened = <String?, Bindings>{};

  /// The functions that need no client are called often, so we look the library up once.
  static Bindings _bindingsOf(String? libraryPath) =>
      _opened[libraryPath] ??= Bindings(_load(libraryPath));

  /// Advance the clock. [monotonicMs] drives every deadline; [unixMs] only stamps a message the
  /// server did not stamp itself.
  void tick(int monotonicMs, int unixMs) {
    _alive();
    _bindings.tick(_handle, monotonicMs, unixMs);
  }

  /// When [tick] next has something to do, or null when nothing is scheduled.
  int? pollTimeout() {
    _alive();
    final out = calloc<Uint64>();
    try {
      return _bindings.pollTimeout(_handle, out) ? out.value : null;
    } finally {
      calloc.free(out);
    }
  }

  /// Do something on this connection.
  ///
  /// ```dart
  /// client.send(const CommandJoin(channel: '#obby'));
  /// client.send(const CommandSendMessage(target: '#obby', text: 'hello there'));
  /// ```
  void send(Command command) {
    _alive();
    final json = jsonEncode(command.toJson()).toNativeUtf8();
    try {
      if (!_bindings.command(_handle, json)) {
        throw ArgumentError.value(command, 'command', 'the engine refused it');
      }
    } finally {
      calloc.free(json);
    }
  }

  /// The call we are in and everyone in it, or null when we are in none.
  VoiceRoom? call() {
    _alive();
    final json = _takeString(_bindings.callJson(_handle));
    return json == null ? null : VoiceRoom.fromJson(jsonDecode(json) as Map<String, dynamic>);
  }

  /// The engine's version.
  String get version => _bindings.version().toDartString();

  /// Release the engine. Safe to call more than once.
  void close() {
    if (_handle != nullptr) {
      _bindings.freeClient(_handle);
      _handle = nullptr;
    }
  }

  /// Read a string the engine allocated, then hand it back to the engine to free.
  ///
  /// The engine's allocator is not Dart's, so releasing this any other way corrupts the heap.
  String? _takeString(Pointer<Utf8> pointer) {
    if (pointer == nullptr) {
      return null;
    }
    final value = pointer.toDartString();
    _bindings.freeString(pointer);
    return value;
  }

  Object? _takeJson(Pointer<Utf8> pointer) {
    final text = _takeString(pointer);
    return text == null ? null : jsonDecode(text);
  }

  List<T> _takeList<T>(
    Pointer<Utf8> pointer,
    T Function(Map<String, dynamic>) fromJson,
  ) => [
    for (final item in _takeJson(pointer) as List<dynamic>? ?? const [])
      fromJson(item as Map<String, dynamic>),
  ];

  /// Lend the engine a string for the length of one call.
  T _withString<T>(String value, T Function(Pointer<Utf8>) use) {
    final pointer = value.toNativeUtf8();
    try {
      return use(pointer);
    } finally {
      malloc.free(pointer);
    }
  }
}
