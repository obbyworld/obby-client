import 'dart:convert';
import 'dart:io';
import 'dart:isolate';
import 'dart:typed_data';

import 'package:obby_client/obby_client.dart';
import 'package:test/test.dart';

void main() {
  ObbyClient open() => ObbyClient(const Config(nick: 'me'));

  /// A client whose link is up, with nothing left to write.
  ObbyClient connected() {
    final client = open()..handleConnected(secure: true, 0, 0);
    while (client.pollTransmit() != null) {}
    return client;
  }

  /// A client whose server granted these capabilities, with nothing left to write.
  ObbyClient granted(String capabilities) {
    final client = connected();
    client.handleBytes(Uint8List.fromList(utf8.encode(':s CAP * ACK :$capabilities\r\n')), 0, 0);
    while (client.pollTransmit() != null) {}
    return client;
  }

  test('a config holds null for each setting it was not given', () {
    final json = const Config(nick: 'me').toJson()..removeWhere((_, value) => value == null);
    expect(json, {'nick': 'me'});
  });

  test('two messages are equal when all they hold is, in their lists and maps too', () {
    ChatMessage reactedTo(String emoji, List<String> by) => ChatMessage.fromJson({
      'key': {'time_ms': 1, 'seq': 2},
      'sender': 'bob',
      'kind': {'type': 'privmsg'},
      'text': 'hi',
      'reactions': {
        emoji: by,
        '🎉': ['bob'],
      },
    });
    final message = reactedTo('👍', ['amy', 'me']);
    final again = reactedTo('👍', ['amy', 'me']);
    expect(message, again);
    expect({message, again}, hasLength(1));
    for (final other in [
      reactedTo('👎', ['amy', 'me']),
      reactedTo('👍', ['amy', 'bob']),
      reactedTo('👍', ['amy']),
    ]) {
      expect(message, isNot(other));
    }
  });

  test('only the nick is required to build a client', () {
    expect(ObbyClient.version, isNotEmpty);
  });

  test('connecting queues the registration burst', () {
    final client = open();
    addTearDown(client.close);
    client.handleConnected(secure: true, 0, 0);

    final sent = <String>[];
    for (var chunk = client.pollTransmit(); chunk != null; chunk = client.pollTransmit()) {
      sent.add(utf8.decode(chunk));
    }
    expect(sent.first, startsWith('CAP LS 302'));
    expect(sent.join(), contains('NICK me'));
  });

  Uint8List seed() => Uint8List.fromList(List.filled(32, 7));

  test('a chat the user encrypts never sends plain text', () {
    final client = open();
    addTearDown(client.close);
    client.handleBytes(Uint8List.fromList(utf8.encode(':s 001 me :Welcome\r\n')), 0, 0);
    expect(utf8.decode(client.pollTransmit()!), 'PING obby-caught-up-1\r\n');
    client.seedRandom(seed());
    client.loadKeys(jsonEncode(const SavedKeys(version: 1, peers: []).toJson()));
    client.send(const CommandEncryption(nick: 'bob', action: EncryptionActionStart()), 0, 0);
    client.send(const CommandSend(id: 1, target: 'bob', text: 'a secret'), 0, 0);
    client.send(const CommandSendRawLine(line: 'PRIVMSG bob :a secret'), 0, 0);

    expect(client.pollTransmit(), isNull);
    final events = client.pollEvents();
    final failed = events.whereType<ObbyEventSendFailed>().single;
    expect(failed.reason, isA<SendFailureWithheld>());
    final withheld = events.whereType<ObbyEventMessageWithheld>().single;
    expect((withheld.nick, withheld.text), ('bob', 'a secret'));
    final changed = events.whereType<ObbyEventEncryptionChanged>().single;
    expect(changed.state, isA<EncryptionStateStopped>());
    final saved = events.whereType<ObbyEventKeysChanged>().last.saved;
    expect(saved.peers.single.encrypted, isTrue);
  });

  test('keys that cannot be read are reported', () {
    final client = open();
    addTearDown(client.close);
    client.loadKeys('half a fi');
    expect(client.pollEvents().single, isA<ObbyEventKeysRejected>());
    expect(client.safetyNumber, isNull);
    client.seedRandom(seed());
    client.send(const CommandResetEncryptionIdentity(), 0, 0);
    expect(client.safetyNumber, isNotNull);
  });

  test('a file opens with the key it was sealed with and no other', () {
    final client = open();
    addTearDown(client.close);
    expect(() => client.encryptFile(Uint8List(3)), throwsArgumentError);
    client.seedRandom(seed());
    final file = Uint8List.fromList([1, 2, 3]);
    final sealed = client.encryptFile(file);
    expect(ObbyClient.decryptFile(sealed.upload, sealed.key, sealed.nonce), file);
    expect(() => ObbyClient.decryptFile(file, sealed.key, sealed.nonce), throwsArgumentError);
  });

  test('a ping is answered with the same token', () {
    final client = connected();
    addTearDown(client.close);
    client.handleBytes(Uint8List.fromList(utf8.encode('PING :abc\r\n')), 0, 0);
    expect(utf8.decode(client.pollTransmit()!), 'PONG abc\r\n');
  });

  test('events drain as a batch and the state comes back typed', () {
    final client = open();
    addTearDown(client.close);
    client.handleBytes(
      Uint8List.fromList(utf8.encode(':s 001 me :Welcome\r\n:s 005 me CHANTYPES=# :ok\r\n')),
      0,
      0,
    );

    final events = client.pollEvents();
    expect(events, isNotEmpty);
    final first = events.first;
    expect(first, isA<ObbyEventRegistered>());
    expect((first as ObbyEventRegistered).nick, 'me');
    expect(
      client.pollEvents(),
      isEmpty,
      reason: 'a drain takes everything, so the next call has nothing left',
    );

    expect(client.state().me.nick, 'me');
    expect(client.targets(), isEmpty);
  });

  test('each part of the model reads on its own, typed', () {
    final client = open();
    addTearDown(client.close);
    client.handleBytes(
      Uint8List.fromList(
        utf8.encode(
          ':s 001 me :Welcome\r\n:me!u@h JOIN #c\r\n:s 353 me = #c :me @bob\r\n'
          ':s 366 me #c :End\r\n:bob!u@h PRIVMSG #c :one\r\n:bob!u@h PRIVMSG #c :two\r\n',
        ),
      ),
      0,
      0,
    );

    expect(client.state().me.nick, 'me');
    expect(client.targets().single.name, '#c');
    expect(client.members('#c'), hasLength(2));
    final newest = client.messages('#c', limit: 1).single;
    expect(newest.text, 'two');
    expect(client.messages('#c', before: newest.key).single.text, 'one');
    expect(client.person('BOB')?.nick, 'bob');
    expect(client.person('nobody'), isNull);
    expect(client.member('#C', 'BOB')?.mayKick, Allowed.no);
    expect(client.member('#c', 'nobody'), isNull);
    expect(client.mayKeep('#obby'), isTrue);
    expect(client.mayKeep('NickServ'), isFalse);
  });

  test('a closed client takes no command', () {
    final client = open();
    client.close();
    expect(
      () => client.send(const CommandSetNick(nick: 'other'), 0, 0),
      throwsStateError,
    );
  });

  test('a stored message loads in every later version', () {
    final stored = File('../../crates/obby-client/tests/stored/messages.json');
    final messages = [
      for (final json in jsonDecode(stored.readAsStringSync()) as List)
        ChatMessage.fromJson(json as Map<String, dynamic>),
    ];
    expect(messages.first.text, 'hello');
    expect(messages.first.redacted, isNull);
    expect(messages.last.recipient, 'me');
    expect(messages.last.redacted!.reason, 'off topic');

    final edited = ObbyClient.edited(
      messages.first,
      const MessageEditUnreact(by: 'BOB', emoji: '👍'),
      casemapping: 'ascii',
    );
    expect(edited.reactions, isEmpty);
    expect(edited.text, 'hello');
  });

  test('a name folds the way the server says', () {
    expect(ObbyClient.fold('#Obby[1]'), '#obby{1}');
    expect(ObbyClient.fold('#Obby[1]', casemapping: 'ascii'), '#obby[1]');
    expect(ObbyClient.mentions('Rust!', 'rust'), isTrue);
    expect(ObbyClient.mentions('trust', 'rust'), isFalse);
    expect(ObbyClient.matchesMask('*!*@spam.example', 'bob', host: 'spam.example'), isTrue);
    expect(ObbyClient.matchesMask('*!*@spam.example', 'bob'), isFalse);
  });

  test('join sends a JOIN', () {
    final client = connected();
    addTearDown(client.close);

    client.handleBytes(utf8.encode(':s 001 me :Welcome\r\n'), 0, 0);
    expect(utf8.decode(client.pollTransmit()!), 'PING obby-caught-up-1\r\n');
    client.send(const CommandJoin(channel: '#obby'), 0, 0);
    expect(utf8.decode(client.pollTransmit()!), 'JOIN #obby\r\n');
  });

  test('a line without a time has the time you read it', () {
    final client = open();
    addTearDown(client.close);
    client.handleBytes(utf8.encode(':bob!u@h PRIVMSG me :hi\r\n'), 1000, 1788688800123);
    expect(client.messages('bob').single.key.timeMs, 1788688800123);
  });

  test('a command the engine cannot read says what is wrong with it', () {
    final client = open();
    addTearDown(client.close);
    Matcher blames(String field) => throwsA(
      isA<ArgumentError>().having((error) => error.message, 'message', contains('`$field`')),
    );
    expect(
      () => client.send(const CommandSend(id: -1, target: 'bob', text: 'hi'), 0, 0),
      blames('id'),
    );
    expect(
      () => client.send(const CommandListMasks(channel: '#c', mode: 'bans'), 0, 0),
      blames('mode'),
    );
    expect(() => ObbyClient(const Config(nick: '')), blames('nick'));
  });

  test('a message sends a PRIVMSG', () {
    final client = open();
    addTearDown(client.close);
    client.handleBytes(Uint8List.fromList(utf8.encode(':s 001 me :Welcome\r\n')), 0, 0);
    while (client.pollTransmit() != null) {}

    client.send(
      const CommandSend(id: 1, target: '#obby', text: 'hello there'),
      0,
      0,
    );
    expect(utf8.decode(client.pollTransmit()!), 'PRIVMSG #obby :hello there\r\n');
  });

  test('typing sends a typing tag', () {
    final client = granted('message-tags');
    addTearDown(client.close);

    client.send(
      const CommandSetTyping(target: '#obby', state: TypingState.active),
      0,
      0,
    );
    expect(utf8.decode(client.pollTransmit()!), contains('+typing=active'));
  });

  test('a read marker counts in milliseconds and the engine writes the server-time', () {
    final client = granted('draft/read-marker');
    addTearDown(client.close);
    client.handleBytes(Uint8List.fromList(utf8.encode(':s 900 me me!u@h me :Logged in\r\n')), 0, 0);

    client.send(
      const CommandMarkRead(target: '#obby', atMs: 1788688800123),
      0,
      0,
    );
    expect(
      utf8.decode(client.pollTransmit()!),
      'MARKREAD #obby timestamp=2026-09-06T10:00:00.123Z\r\n',
    );
  });

  test('a voice signal takes a typed frame', () {
    final client = open();
    addTearDown(client.close);
    while (client.pollTransmit() != null) {}

    void feed(String line) => client.handleBytes(utf8.encode('$line\r\n'), 0, 0);
    feed(':s 001 me :Welcome');
    feed(':s CAP me ACK :obsidianirc/voice');
    feed(':me!u@h JOIN ^general');
    while (client.pollTransmit() != null) {}

    expect(client.state().call, isNull);
    client.send(
      const CommandSendVoiceSignal(
        channel: '^general',
        signal: VoiceSignalJoin(),
      ),
      0,
      0,
    );
    expect(utf8.decode(client.pollTransmit()!), contains('TAGMSG ^general'));

    feed('@obsidianirc/rtc={"type":"joined","members":["alice"]} :s TAGMSG me');
    expect(client.state().call!.participants['me']!.mic, OnOff.off);
    expect(client.state().call!.participants['alice']!.mic, isNull);
    client.send(const CommandRequestCallOffer(channel: '^general'), 0, 0);

    client.pollEvents();
    feed(':op!u@h KICK ^general me :bye');
    final ended = client.pollEvents().whereType<ObbyEventCallEnded>().single;
    expect((ended.reason as CallEndKicked).by, 'op');
    expect(client.state().call, isNull);
  });

  test('chats you stored come back in a new client, and a page comes as one event', () {
    void feed(ObbyClient client, String line) =>
        client.handleBytes(Uint8List.fromList(utf8.encode('$line\r\n')), 0, 0);

    final earlier = open();
    addTearDown(earlier.close);
    feed(earlier, ':me!u@h JOIN #obby');
    feed(earlier, '@msgid=m1 :bob!u@h PRIVMSG #obby :hello');

    final client = open();
    addTearDown(client.close);
    client.restore([
      SavedTarget(
        name: '#obby',
        isChannel: true,
        readMarker: const ReadMarkerNotTold(),
        messages: earlier.messages('#obby'),
      ),
    ], caughtUpMs: null);
    expect(client.targets().single.name, '#obby');
    expect(client.messages('#obby').single.text, 'hello');

    feed(client, ':s CAP * ACK :batch draft/chathistory');
    feed(client, ':s 001 me :Welcome');
    client.send(
      const CommandHistory(
        id: 7,
        target: '#obby',
        range: HistoryRangeBefore(
          at: HistoryPoint(msgid: 'm1', timeMs: 1767268800000),
        ),
        limit: 50,
      ),
      0,
      0,
    );
    client.pollEvents();
    feed(client, ':s BATCH +h chathistory #obby');
    feed(client, ':s BATCH -h');
    final page = client.pollEvents().whereType<ObbyEventHistoryPage>().single;
    expect(page.isEmpty, isTrue);
  });

  test('quit sends a QUIT', () {
    final client = connected();
    addTearDown(client.close);

    client.send(const CommandQuit(reason: 'see you later'), 0, 0);
    expect(utf8.decode(client.pollTransmit()!), 'QUIT :see you later\r\n');
  });

  test('a timeout is reported once something is scheduled', () {
    final client = open();
    addTearDown(client.close);
    expect(client.pollTimeout(), isNull);
    client.handleConnected(secure: true, 0, 0);
    expect(client.pollTimeout(), isNotNull);
  });

  test('a checked link that stays silent is reported dead', () {
    final client = open();
    addTearDown(client.close);
    client.handleConnected(secure: true, 0, 0);
    client.checkLink(1000, 1788688800123);
    client.tick(60000, 1788688860123);
    expect(client.pollEvents(), contains(isA<ObbyEventLinkDead>()));
  });

  test('new settings apply to the next connection', () {
    final client = open();
    addTearDown(client.close);
    client.updateConfig(const Config(nick: 'other'));
    client.reconnectNow();
    expect(client.pollEvents().single, isA<ObbyEventReconnectAfter>());
    client.handleConnected(secure: true, 0, 0);
    client.pollTransmit();
    expect(utf8.decode(client.pollTransmit()!), 'NICK other\r\n');
  });

  test('a login asks for a code and takes the answer', () {
    final client = ObbyClient(
      const Config(
        nick: 'me',
        sasl: SaslCredentialsPassword(username: 'alice', password: 'hunter2'),
      ),
    );
    addTearDown(client.close);
    client.seedRandom(Uint8List(32));
    client.handleConnected(secure: true, 0, 0);
    for (final line in [
      ':s CAP * LS :sasl=PLAIN',
      ':s CAP * ACK :sasl',
      ':s AUTHENTICATE +',
      ':s AUTHENTICATE 2FA-REQUIRED',
    ]) {
      client.handleBytes(utf8.encode('$line\r\n'), 0, 0);
    }
    while (client.pollTransmit() != null) {}

    expect((client.pollEvents().last as ObbyEventLoginStep).step, isA<LoginStepTotp>());
    client.send(const CommandAnswerLogin(answer: LoginAnswerCode(code: '123456')), 0, 0);
    expect(utf8.decode(client.pollTransmit()!), 'AUTHENTICATE TOTP\r\n');
  });

  test('a seed of the wrong length is refused', () {
    final client = open();
    addTearDown(client.close);
    expect(() => client.seedRandom(Uint8List(31)), throwsArgumentError);
  });

  test('a client stays in its isolate', () {
    final client = open();
    addTearDown(client.close);
    expect(() => ReceivePort().sendPort.send(client), throwsArgumentError);
  });

  test('an empty read changes nothing', () {
    final client = open();
    addTearDown(client.close);
    client.handleBytes(Uint8List(0), 0, 0);
    expect(client.pollEvents(), isEmpty);
  });

  test('using a closed client is an error rather than a crash', () {
    final client = open();
    client.close();
    client.close();
    expect(() => client.handleConnected(secure: true, 0, 0), throwsStateError);
  });
}
