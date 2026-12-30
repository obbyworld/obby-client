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

typedef _NewNative = Pointer<ObbyClientHandle> Function(Pointer<Utf8>);
typedef _FreeNative = Void Function(Pointer<ObbyClientHandle>);
typedef _Free = void Function(Pointer<ObbyClientHandle>);
typedef _VoidOnClientNative = Void Function(Pointer<ObbyClientHandle>);
typedef _VoidOnClient = void Function(Pointer<ObbyClientHandle>);
typedef _HandleConnectedNative = Void Function(Pointer<ObbyClientHandle>, Bool);
typedef _HandleConnected = void Function(Pointer<ObbyClientHandle>, bool);
typedef _SeedRandomNative =
    Bool Function(Pointer<ObbyClientHandle>, Pointer<Uint8>, Size);
typedef _SeedRandom =
    bool Function(Pointer<ObbyClientHandle>, Pointer<Uint8>, int);
typedef _HandleBytesNative =
    Void Function(Pointer<ObbyClientHandle>, Pointer<Uint8>, Size);
typedef _HandleBytes =
    void Function(Pointer<ObbyClientHandle>, Pointer<Uint8>, int);
typedef _PollTransmitNative = ObbyBytes Function(Pointer<ObbyClientHandle>);
typedef _FreeBytesNative = Void Function(ObbyBytes);
typedef _FreeBytes = void Function(ObbyBytes);
typedef _StringOnClientNative = Pointer<Utf8> Function(Pointer<ObbyClientHandle>);
typedef _FreeStringNative = Void Function(Pointer<Utf8>);
typedef _FreeString = void Function(Pointer<Utf8>);
typedef _TickNative =
    Void Function(Pointer<ObbyClientHandle>, Uint64, Uint64);
typedef _Tick = void Function(Pointer<ObbyClientHandle>, int, int);
typedef _PollTimeoutNative =
    Bool Function(Pointer<ObbyClientHandle>, Pointer<Uint64>);
typedef _PollTimeout =
    bool Function(Pointer<ObbyClientHandle>, Pointer<Uint64>);
typedef _CommandNative = Bool Function(Pointer<ObbyClientHandle>, Pointer<Utf8>);
typedef _Command = bool Function(Pointer<ObbyClientHandle>, Pointer<Utf8>);
typedef _StringOnStringNative =
    Pointer<Utf8> Function(Pointer<ObbyClientHandle>, Pointer<Utf8>);
typedef _MessagesNative =
    Pointer<Utf8> Function(
      Pointer<ObbyClientHandle>,
      Pointer<Utf8>,
      Pointer<ObbyMessageKey>,
      Size,
    );
typedef _Messages =
    Pointer<Utf8> Function(
      Pointer<ObbyClientHandle>,
      Pointer<Utf8>,
      Pointer<ObbyMessageKey>,
      int,
    );
typedef _EditedNative =
    Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);
typedef _FoldNative = Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>);
typedef _VersionNative= Pointer<Utf8> Function();

/// The C functions, looked up once.
///
/// Kept apart from the Dart API in `client.dart` so the unsafe surface is one file, mirroring how
/// the Rust side keeps all its `unsafe` in `obby-ffi` alone.
class Bindings {
  Bindings(DynamicLibrary library)
    : newClient = library.lookupFunction<_NewNative, _NewNative>(
        'obby_client_new_from_json',
      ),
      freeClient = library.lookupFunction<_FreeNative, _Free>(
        'obby_client_free',
      ),
      seedRandom = library.lookupFunction<_SeedRandomNative, _SeedRandom>(
        'obby_client_seed_random',
      ),
      handleConnected = library.lookupFunction<_HandleConnectedNative, _HandleConnected>(
        'obby_client_handle_connected',
      ),
      handleDisconnected = library.lookupFunction<_VoidOnClientNative, _VoidOnClient>(
        'obby_client_handle_disconnected',
      ),
      updateConfig = library.lookupFunction<_CommandNative, _Command>(
        'obby_client_update_config',
      ),
      reconnectNow = library.lookupFunction<_VoidOnClientNative, _VoidOnClient>(
        'obby_client_reconnect_now',
      ),
      checkLink = library.lookupFunction<_TickNative, _Tick>(
        'obby_client_check_link',
      ),
      handleBytes = library.lookupFunction<_HandleBytesNative, _HandleBytes>(
        'obby_client_handle_bytes',
      ),
      pollTransmit = library
          .lookupFunction<_PollTransmitNative, _PollTransmitNative>(
            'obby_client_poll_transmit',
          ),
      freeBytes = library.lookupFunction<_FreeBytesNative, _FreeBytes>(
        'obby_client_free_bytes',
      ),
      pollEvents = library
          .lookupFunction<_StringOnClientNative, _StringOnClientNative>(
            'obby_client_poll_events_json',
          ),
      modelJson = library
          .lookupFunction<_StringOnClientNative, _StringOnClientNative>(
            'obby_client_model_json',
          ),
      callJson = library
          .lookupFunction<_StringOnClientNative, _StringOnClientNative>(
            'obby_client_call_json',
          ),
      stateJson = library
          .lookupFunction<_StringOnClientNative, _StringOnClientNative>(
            'obby_client_state_json',
          ),
      targetsJson = library
          .lookupFunction<_StringOnClientNative, _StringOnClientNative>(
            'obby_client_targets_json',
          ),
      membersJson = library
          .lookupFunction<_StringOnStringNative, _StringOnStringNative>(
            'obby_client_members_json',
          ),
      messagesJson = library.lookupFunction<_MessagesNative, _Messages>(
        'obby_client_messages_json',
      ),
      personJson = library
          .lookupFunction<_StringOnStringNative, _StringOnStringNative>(
            'obby_client_person_json',
          ),
      editedJson = library.lookupFunction<_EditedNative, _EditedNative>(
        'obby_client_edited_json',
      ),
      fold = library.lookupFunction<_FoldNative, _FoldNative>(
        'obby_client_fold',
      ),
      freeString = library.lookupFunction<_FreeStringNative, _FreeString>(
        'obby_client_free_string',
      ),
      tick = library.lookupFunction<_TickNative, _Tick>('obby_client_tick'),
      pollTimeout = library.lookupFunction<_PollTimeoutNative, _PollTimeout>(
        'obby_client_poll_timeout',
      ),
      command = library.lookupFunction<_CommandNative, _Command>(
        'obby_client_command_from_json',
      ),
      version = library.lookupFunction<_VersionNative, _VersionNative>(
        'obby_client_version',
      );

  final Pointer<ObbyClientHandle> Function(Pointer<Utf8>) newClient;
  final void Function(Pointer<ObbyClientHandle>) freeClient;
  final bool Function(Pointer<ObbyClientHandle>, Pointer<Uint8>, int) seedRandom;
  final void Function(Pointer<ObbyClientHandle>, bool) handleConnected;
  final void Function(Pointer<ObbyClientHandle>) handleDisconnected;
  final bool Function(Pointer<ObbyClientHandle>, Pointer<Utf8>) updateConfig;
  final void Function(Pointer<ObbyClientHandle>) reconnectNow;
  final void Function(Pointer<ObbyClientHandle>, int, int) checkLink;
  final void Function(Pointer<ObbyClientHandle>, Pointer<Uint8>, int)
  handleBytes;
  final ObbyBytes Function(Pointer<ObbyClientHandle>) pollTransmit;
  final void Function(ObbyBytes) freeBytes;
  final Pointer<Utf8> Function(Pointer<ObbyClientHandle>) pollEvents;
  final Pointer<Utf8> Function(Pointer<ObbyClientHandle>) modelJson;
  final Pointer<Utf8> Function(Pointer<ObbyClientHandle>) callJson;
  final Pointer<Utf8> Function(Pointer<ObbyClientHandle>) stateJson;
  final Pointer<Utf8> Function(Pointer<ObbyClientHandle>) targetsJson;
  final Pointer<Utf8> Function(Pointer<ObbyClientHandle>, Pointer<Utf8>)
  membersJson;
  final Pointer<Utf8> Function(
    Pointer<ObbyClientHandle>,
    Pointer<Utf8>,
    Pointer<ObbyMessageKey>,
    int,
  )
  messagesJson;
  final Pointer<Utf8> Function(Pointer<ObbyClientHandle>, Pointer<Utf8>)
  personJson;
  final Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>)
  editedJson;
  final Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>) fold;
  final void Function(Pointer<Utf8>) freeString;
  final void Function(Pointer<ObbyClientHandle>, int, int) tick;
  final bool Function(Pointer<ObbyClientHandle>, Pointer<Uint64>) pollTimeout;
  final bool Function(Pointer<ObbyClientHandle>, Pointer<Utf8>) command;
  final Pointer<Utf8> Function() version;
}
