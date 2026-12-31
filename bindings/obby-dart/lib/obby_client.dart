/// The Obby IRCv3 client engine, over its C ABI.
///
/// The engine opens no socket and reads no clock. A host feeds it bytes and time, and drains bytes,
/// events and the next deadline back out. Every method here mirrors one on the Rust side.
library;

import 'dart:convert';
import 'dart:ffi';
import 'dart:typed_data';

import 'package:ffi/ffi.dart';

import 'src/bindings.dart' as native;
import 'types.dart';

export 'types.dart';

/// One connection.
///
/// Call [close] when finished, so the native memory is free at once. A client you forget is freed
/// when Dart collects it.
///
/// One client belongs to one isolate. The native handle is not synchronised, so sending its address
/// to another isolate and rebuilding it there is undefined behaviour, not merely a race. Dart
/// refuses to send a client to another isolate. Give each isolate its own client.
///
/// `ObbyAsyncClient` from `obby_client_async.dart` runs one for you. To run it yourself, call
/// [handleConnected] when your socket opened and [handleBytes] with what it read. After every call,
/// write out what [pollTransmit] returns until it returns null, read [pollEvents], and set one timer
/// for [pollTimeout] that calls [tick]. Close the socket on [ObbyEventLinkDead], call
/// [handleDisconnected] whenever it closed, and connect again when [ObbyEventReconnectAfter] says so.
class ObbyClient implements Finalizable {
  ObbyClient._(this._handle) {
    _finalizer.attach(this, _handle.cast(), detach: this);
  }

  static final _finalizer = NativeFinalizer(
    Native.addressOf<NativeFunction<Void Function(native.Handle)>>(native.freeClient).cast(),
  );

  native.Handle _handle;

  /// Open a connection's engine.
  factory ObbyClient(Config config) {
    final json = jsonEncode(config.toJson()).toNativeUtf8();
    try {
      final handle = native.newClient(json);
      if (handle == nullptr) {
        throw ArgumentError(_takeString(native.lastError()), 'config');
      }
      return ObbyClient._(handle);
    } finally {
      calloc.free(json);
    }
  }

  void _alive() {
    if (_handle == nullptr) {
      throw StateError('this client is closed');
    }
  }

  /// Hand a new client the chats you stored, before it connects.
  ///
  /// They can be read right away, and once the client connects it joins the channels again and asks
  /// for what it missed.
  ///
  /// [caughtUpMs] is the `atMs` of the last [ObbyEventCaughtUp] you got, or null when you never got one.
  /// Without it a message of somebody can be missing after your app was stopped before that event.
  void restore(List<SavedTarget> saved, {required int? caughtUpMs}) {
    _alive();
    final json = jsonEncode([for (final target in saved) target.toJson()]);
    if (!_withString(json, (json) => native.restore(_handle, json, caughtUpMs ?? 0))) {
      throw ArgumentError(_takeString(native.lastError()), 'saved');
    }
  }

  /// Give the engine 32 bytes from [Random.secure], before every connection. A login with SCRAM
  /// needs them.
  void seedRandom(Uint8List seed) {
    _alive();
    if (!native.seedRandom(_handle, seed.address, seed.length)) {
      throw ArgumentError.value(seed.length, 'seed', 'the seed is 32 bytes long');
    }
  }

  /// Load the encryption keys the last run stored, before connecting, as the JSON of a [SavedKeys].
  ///
  /// On a first run that is `SavedKeys(version: 1, peers: [])`. The engine reads the text itself, so
  /// a damaged store arrives as [ObbyEventKeysRejected] and stops everything private.
  void loadKeys(String json) {
    _alive();
    _withString(json, (saved) => native.loadKeys(_handle, saved));
  }

  /// The number others compare to be sure they encrypt with us, or null before the first encrypted
  /// chat.
  String? get safetyNumber {
    _alive();
    return _takeString(native.safetyNumber(_handle));
  }

  /// Encrypt a file with a key of its own, ready to upload.
  ///
  /// Throws an [ArgumentError] for a file over 25 MiB, or before [seedRandom].
  ({String key, String nonce, Uint8List upload}) encryptFile(Uint8List file) {
    _alive();
    final upload = calloc<native.ObbyBytes>();
    final opener = calloc<Pointer<Utf8>>();
    try {
      if (!native.encryptFile(_handle, file.address, file.length, upload, opener)) {
        throw ArgumentError('the file is too large, or the engine has no seed');
      }
      final json = _takeJson(opener.value) as Map<String, dynamic>;
      return (
        key: json['key'] as String,
        nonce: json['nonce'] as String,
        upload: _takeBytes(upload.ref) ?? Uint8List(0),
      );
    } finally {
      calloc.free(upload);
      calloc.free(opener);
    }
  }

  /// Open the bytes of an encrypted file after downloading them.
  ///
  /// Throws an [ArgumentError] when the key is wrong or a single byte changed. It needs no client, so
  /// any isolate may call it.
  static Uint8List decryptFile(Uint8List download, String key, String nonce) {
    final out = calloc<native.ObbyBytes>();
    try {
      final opened = _withString(
        key,
        (key) => _withString(
          nonce,
          (nonce) => native.decryptFile(download.address, download.length, key, nonce, out),
        ),
      );
      if (!opened) throw ArgumentError('the key is wrong, or the file was changed');
      return _takeBytes(out.ref) ?? Uint8List(0);
    } finally {
      calloc.free(out);
    }
  }

  /// Tell the engine the transport is up. [secure] says that it is encrypted to a server whose
  /// certificate was checked.
  ///
  /// Every input takes two times, because the engine has no clock: [monotonicMs], for instance from
  /// a [Stopwatch], drives every deadline, and [unixMs] stamps a message the server did not stamp
  /// itself.
  void handleConnected(int monotonicMs, int unixMs, {required bool secure}) {
    _alive();
    native.handleConnected(_handle, secure, monotonicMs, unixMs);
  }

  /// Tell the engine its transport died. The model survives, so a reconnect resumes from it.
  void handleDisconnected() {
    _alive();
    native.handleDisconnected(_handle);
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
    final json = jsonEncode(config.toJson()).toNativeUtf8();
    try {
      if (!native.updateConfig(_handle, json)) {
        throw ArgumentError(_takeString(native.lastError()), 'config');
      }
    } finally {
      calloc.free(json);
    }
  }

  /// Connect again without waiting. Sends [ObbyEventReconnectAfter] with no delay, and
  /// [ObbyEventLinkDead] first when a link is still open.
  void reconnectNow() {
    _alive();
    native.reconnectNow(_handle);
  }

  /// Ask the server for a sign of life now, and send [ObbyEventLinkDead] within seconds if none
  /// comes. While a retry waits, ask for it now. Call it when the app resumes or the network changes.
  void checkLink(int monotonicMs, int unixMs) {
    _alive();
    native.checkLink(_handle, monotonicMs, unixMs);
  }

  /// Feed whatever the transport read. Partial lines are held until the rest arrives.
  void handleBytes(Uint8List data, int monotonicMs, int unixMs) {
    _alive();
    native.handleBytes(_handle, data.address, data.length, monotonicMs, unixMs);
  }

  /// Bytes to write to the transport, or null when there are none.
  Uint8List? pollTransmit() {
    _alive();
    return _takeBytes(native.pollTransmit(_handle));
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
  ///   }
  /// }
  /// ```
  List<ObbyEvent> pollEvents() {
    _alive();
    return _takeList(native.pollEvents(_handle), ObbyEvent.fromJson);
  }

  /// The connection itself: phase, nick, capabilities, server settings, bots and calls.
  ClientState state() {
    _alive();
    return ClientState.fromJson(
      _takeJson(native.stateJson(_handle)) as Map<String, dynamic>,
    );
  }

  /// Every channel and private conversation, without members and messages.
  List<TargetSummary> targets() {
    _alive();
    return _takeList(native.targetsJson(_handle), TargetSummary.fromJson);
  }

  /// Everyone in a channel we are in.
  List<Member> members(String channel) {
    _alive();
    return _withString(
      channel,
      (channel) => _takeList(native.membersJson(_handle, channel), Member.fromJson),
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
    final key = before == null ? nullptr : calloc<native.ObbyMessageKey>();
    try {
      if (before != null) {
        key.ref
          ..timeMs = before.timeMs
          ..seq = before.seq;
      }
      return _withString(
        target,
        (target) => _takeList(
          native.messagesJson(_handle, target, key, limit),
          ChatMessage.fromJson,
        ),
      );
    } finally {
      if (key != nullptr) {
        calloc.free(key);
      }
    }
  }

  /// Whether you may store what the user writes to this target. False when it is encrypted or
  /// withheld, for services such as `NickServ`, and for a target that no message can go to.
  ///
  /// Ask for each message. Before [loadKeys] only channels allow it.
  bool mayKeep(String target) {
    _alive();
    return _withString(target, (target) => native.mayKeep(_handle, target));
  }

  /// What we know about someone, or null when we know nothing.
  Person? person(String nick) {
    _alive();
    return _withString(nick, (nick) {
      final json = _takeJson(native.personJson(_handle, nick));
      return json == null ? null : Person.fromJson(json as Map<String, dynamic>);
    });
  }

  /// Who somebody is in a channel, and what we may do with them there, or null when they are not
  /// there.
  ///
  /// It changes with their ranks and ours, so read it again after a [ModelChangeMemberChanged], a
  /// [ModelChangeMembersReset], a [ModelChangeOurModesChanged] and an [ObbyEventIsupportToken].
  MemberDetails? member(String channel, String nick) {
    _alive();
    return using((arena) {
      final json = _takeJson(
        native.memberJson(
          _handle,
          channel.toNativeUtf8(allocator: arena),
          nick.toNativeUtf8(allocator: arena),
        ),
      );
      return json == null ? null : MemberDetails.fromJson(json as Map<String, dynamic>);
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
  }) {
    return using((arena) {
      final result = native.editedJson(
        jsonEncode(message.toJson()).toNativeUtf8(allocator: arena),
        jsonEncode(edit.toJson()).toNativeUtf8(allocator: arena),
        casemapping.toNativeUtf8(allocator: arena),
      );
      if (result == nullptr) {
        throw ArgumentError(_takeString(native.lastError()), 'edit');
      }
      final json = result.toDartString();
      native.freeString(result);
      return ChatMessage.fromJson(jsonDecode(json) as Map<String, dynamic>);
    });
  }

  /// Fold a nick or a channel name the way the server does, so two spellings of one name compare
  /// equal.
  ///
  /// [casemapping] is the server's `CASEMAPPING` token, from [ClientState.isupport]. It needs no
  /// client, so any isolate may call it.
  static String fold(String name, {String casemapping = ''}) {
    return using((arena) {
      final folded = native.fold(
        name.toNativeUtf8(allocator: arena),
        casemapping.toNativeUtf8(allocator: arena),
      );
      final text = folded.toDartString();
      native.freeString(folded);
      return text;
    });
  }

  /// Whether a text has this word standing alone, whatever the case. This is how the engine finds our
  /// nick and the words of [CommandSetHighlights], for the messages you stored.
  ///
  /// [casemapping] is the server's `CASEMAPPING` token. It needs no client, so any isolate may call
  /// it.
  static bool mentions(String text, String word, {String casemapping = ''}) {
    return using(
      (arena) => native.mentions(
        text.toNativeUtf8(allocator: arena),
        word.toNativeUtf8(allocator: arena),
        casemapping.toNativeUtf8(allocator: arena),
      ),
    );
  }

  /// Whether a mask of [CommandSetIgnored] is about this person, for the messages you stored. Without
  /// a [username] or a [host], only a mask that takes any matches.
  ///
  /// [casemapping] is the server's `CASEMAPPING` token. It needs no client, so any isolate may call
  /// it.
  static bool matchesMask(
    String mask,
    String nick, {
    String? username,
    String? host,
    String casemapping = '',
  }) {
    return using(
      (arena) => native.matchesMask(
        mask.toNativeUtf8(allocator: arena),
        nick.toNativeUtf8(allocator: arena),
        username?.toNativeUtf8(allocator: arena) ?? nullptr,
        host?.toNativeUtf8(allocator: arena) ?? nullptr,
        casemapping.toNativeUtf8(allocator: arena),
      ),
    );
  }

  /// Do whatever has fallen due. Call it when [pollTimeout] says so. After the machine slept, read
  /// what the socket holds first, or call [checkLink].
  void tick(int monotonicMs, int unixMs) {
    _alive();
    native.tick(_handle, monotonicMs, unixMs);
  }

  /// When [tick] next has something to do, or null when nothing is scheduled.
  int? pollTimeout() {
    _alive();
    final out = Uint64List(1);
    return native.pollTimeout(_handle, out.address) ? out.single : null;
  }

  /// Do something on this connection.
  ///
  /// ```dart
  /// const hello = CommandSend(id: 1, target: '#obby', text: 'hello there');
  /// client.send(hello, monotonicMs, unixMs);
  /// ```
  ///
  /// Throws an [ArgumentError] for a number that is negative or too large, or a mode of more than
  /// one letter.
  void send(Command command, int monotonicMs, int unixMs) {
    _alive();
    final json = jsonEncode(command.toJson()).toNativeUtf8();
    try {
      if (!native.send(_handle, json, monotonicMs, unixMs)) {
        throw ArgumentError(_takeString(native.lastError()), 'command');
      }
    } finally {
      calloc.free(json);
    }
  }

  /// The engine's version.
  static String get version => native.version().toDartString();

  /// Release the engine. Safe to call more than once.
  void close() {
    if (_handle != nullptr) {
      _finalizer.detach(this);
      native.freeClient(_handle);
      _handle = nullptr;
    }
  }

  /// Read a string the engine allocated, then hand it back to the engine to free.
  ///
  /// The engine's allocator is not Dart's, so releasing this any other way corrupts the heap.
  static String? _takeString(Pointer<Utf8> pointer) {
    if (pointer == nullptr) {
      return null;
    }
    final value = pointer.toDartString();
    native.freeString(pointer);
    return value;
  }

  static Object? _takeJson(Pointer<Utf8> pointer) {
    final text = _takeString(pointer);
    return text == null ? null : jsonDecode(text);
  }

  static List<T> _takeList<T>(
    Pointer<Utf8> pointer,
    T Function(Map<String, dynamic>) fromJson,
  ) => [
    for (final item in _takeJson(pointer) as List<dynamic>? ?? const [])
      fromJson(item as Map<String, dynamic>),
  ];

  /// Copy a buffer the engine allocated, then hand it back to the engine to free. An empty one is
  /// null.
  static Uint8List? _takeBytes(native.ObbyBytes bytes) {
    if (bytes.ptr == nullptr || bytes.len == 0) {
      return null;
    }
    final copy = Uint8List.fromList(bytes.ptr.asTypedList(bytes.len));
    native.freeBytes(bytes);
    return copy;
  }

  /// Lend the engine a string for the length of one call.
  static T _withString<T>(String value, T Function(Pointer<Utf8>) use) {
    final pointer = value.toNativeUtf8();
    try {
      return use(pointer);
    } finally {
      malloc.free(pointer);
    }
  }
}
