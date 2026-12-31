/// The C functions, in one file, so the unsafe surface of the package is easy to see.
library;

import 'dart:ffi';

import 'package:ffi/ffi.dart';

/// An owned byte buffer the engine handed out.
///
/// Mirrors `obby_bytes_t`. Released only with `obby_client_free_bytes`, never with `free`.
final class ObbyBytes extends Struct {
  external Pointer<Uint8> ptr;

  @Size()
  external int len;
}

/// Where a message sits in its log. Mirrors `obby_message_key_t`.
final class ObbyMessageKey extends Struct {
  @Uint64()
  external int timeMs;

  @Uint64()
  external int seq;
}

/// The opaque engine handle. Mirrors `obby_client_t`.
final class ObbyClientHandle extends Opaque {}

typedef Handle = Pointer<ObbyClientHandle>;

@Native<Handle Function(Pointer<Utf8>)>(symbol: 'obby_client_new')
external Handle newClient(Pointer<Utf8> config);

@Native<Void Function(Handle)>(symbol: 'obby_client_free')
external void freeClient(Handle client);

@Native<Bool Function(Handle, Pointer<Uint8>, Size)>(
  symbol: 'obby_client_seed_random',
  isLeaf: true,
)
external bool seedRandom(Handle client, Pointer<Uint8> seed, int len);

@Native<Void Function(Handle, Bool, Uint64, Uint64)>(symbol: 'obby_client_handle_connected')
external void handleConnected(Handle client, bool secure, int monotonicMs, int unixMs);

@Native<Void Function(Handle)>(symbol: 'obby_client_handle_disconnected')
external void handleDisconnected(Handle client);

@Native<Bool Function(Handle, Pointer<Utf8>)>(symbol: 'obby_client_update_config')
external bool updateConfig(Handle client, Pointer<Utf8> config);

@Native<Void Function(Handle)>(symbol: 'obby_client_reconnect_now')
external void reconnectNow(Handle client);

@Native<Void Function(Handle, Uint64, Uint64)>(symbol: 'obby_client_check_link')
external void checkLink(Handle client, int monotonicMs, int unixMs);

@Native<Void Function(Handle, Pointer<Uint8>, Size, Uint64, Uint64)>(
  symbol: 'obby_client_handle_bytes',
  isLeaf: true,
)
external void handleBytes(
  Handle client,
  Pointer<Uint8> data,
  int len,
  int monotonicMs,
  int unixMs,
);

@Native<ObbyBytes Function(Handle)>(symbol: 'obby_client_poll_transmit')
external ObbyBytes pollTransmit(Handle client);

@Native<Void Function(ObbyBytes)>(symbol: 'obby_client_free_bytes')
external void freeBytes(ObbyBytes bytes);

@Native<Pointer<Utf8> Function(Handle)>(symbol: 'obby_client_poll_events_json')
external Pointer<Utf8> pollEvents(Handle client);

@Native<Pointer<Utf8> Function(Handle)>(symbol: 'obby_client_state_json')
external Pointer<Utf8> stateJson(Handle client);

@Native<Pointer<Utf8> Function(Handle)>(symbol: 'obby_client_targets_json')
external Pointer<Utf8> targetsJson(Handle client);

@Native<Pointer<Utf8> Function(Handle, Pointer<Utf8>)>(symbol: 'obby_client_members_json')
external Pointer<Utf8> membersJson(Handle client, Pointer<Utf8> channel);

@Native<Pointer<Utf8> Function(Handle, Pointer<Utf8>, Pointer<ObbyMessageKey>, Size)>(
  symbol: 'obby_client_messages_json',
)
external Pointer<Utf8> messagesJson(
  Handle client,
  Pointer<Utf8> target,
  Pointer<ObbyMessageKey> before,
  int limit,
);

@Native<Bool Function(Handle, Pointer<Utf8>)>(symbol: 'obby_client_may_keep')
external bool mayKeep(Handle client, Pointer<Utf8> target);

@Native<Pointer<Utf8> Function(Handle, Pointer<Utf8>)>(symbol: 'obby_client_person_json')
external Pointer<Utf8> personJson(Handle client, Pointer<Utf8> nick);

@Native<Pointer<Utf8> Function(Handle, Pointer<Utf8>, Pointer<Utf8>)>(
  symbol: 'obby_client_member_json',
)
external Pointer<Utf8> memberJson(Handle client, Pointer<Utf8> channel, Pointer<Utf8> nick);

@Native<Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>)>(
  symbol: 'obby_client_edited_json',
)
external Pointer<Utf8> editedJson(
  Pointer<Utf8> message,
  Pointer<Utf8> edit,
  Pointer<Utf8> casemapping,
);

@Native<Pointer<Utf8> Function()>(symbol: 'obby_client_last_error')
external Pointer<Utf8> lastError();

@Native<Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>)>(symbol: 'obby_client_fold')
external Pointer<Utf8> fold(Pointer<Utf8> name, Pointer<Utf8> casemapping);

@Native<Bool Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>)>(symbol: 'obby_client_mentions')
external bool mentions(Pointer<Utf8> text, Pointer<Utf8> word, Pointer<Utf8> casemapping);

@Native<
  Bool Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>)
>(symbol: 'obby_client_matches_mask')
external bool matchesMask(
  Pointer<Utf8> mask,
  Pointer<Utf8> nick,
  Pointer<Utf8> username,
  Pointer<Utf8> host,
  Pointer<Utf8> casemapping,
);

@Native<Void Function(Pointer<Utf8>)>(symbol: 'obby_client_free_string')
external void freeString(Pointer<Utf8> string);

@Native<Void Function(Handle, Uint64, Uint64)>(symbol: 'obby_client_tick')
external void tick(Handle client, int monotonicMs, int unixMs);

@Native<Bool Function(Handle, Pointer<Uint64>)>(
  symbol: 'obby_client_poll_timeout',
  isLeaf: true,
)
external bool pollTimeout(Handle client, Pointer<Uint64> outMs);

@Native<Bool Function(Handle, Pointer<Utf8>, Uint64)>(symbol: 'obby_client_restore')
external bool restore(Handle client, Pointer<Utf8> saved, int caughtUpMs);

@Native<Bool Function(Handle, Pointer<Utf8>, Uint64, Uint64)>(
  symbol: 'obby_client_send',
)
external bool send(Handle client, Pointer<Utf8> command, int monotonicMs, int unixMs);

@Native<Bool Function(Handle, Pointer<Utf8>)>(symbol: 'obby_client_load_keys')
external bool loadKeys(Handle client, Pointer<Utf8> saved);

@Native<Pointer<Utf8> Function(Handle)>(symbol: 'obby_client_safety_number')
external Pointer<Utf8> safetyNumber(Handle client);

@Native<Bool Function(Handle, Pointer<Uint8>, Size, Pointer<ObbyBytes>, Pointer<Pointer<Utf8>>)>(
  symbol: 'obby_client_encrypt_file',
  isLeaf: true,
)
external bool encryptFile(
  Handle client,
  Pointer<Uint8> file,
  int len,
  Pointer<ObbyBytes> outUpload,
  Pointer<Pointer<Utf8>> outOpener,
);

@Native<Bool Function(Pointer<Uint8>, Size, Pointer<Utf8>, Pointer<Utf8>, Pointer<ObbyBytes>)>(
  symbol: 'obby_client_decrypt_file',
  isLeaf: true,
)
external bool decryptFile(
  Pointer<Uint8> download,
  int len,
  Pointer<Utf8> key,
  Pointer<Utf8> nonce,
  Pointer<ObbyBytes> out,
);

@Native<Pointer<Utf8> Function()>(symbol: 'obby_client_version')
external Pointer<Utf8> version();
