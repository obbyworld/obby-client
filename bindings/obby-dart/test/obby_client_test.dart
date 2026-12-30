import 'dart:convert';
import 'dart:typed_data';

import 'package:obby_client/obby_client.dart';
import 'package:test/test.dart';

void main() {
  ObbyClient open() => ObbyClient(nick: 'me');

  test('only the nick is required to build a client', () {
    final client = open();
    addTearDown(client.close);
    expect(client.version, isNotEmpty);
  });

  test('connecting queues the registration burst', () {
    final client = open();
    addTearDown(client.close);
    client.handleConnected();

    final sent = <String>[];
    for (var chunk = client.pollTransmit(); chunk != null; chunk = client.pollTransmit()) {
      sent.add(utf8.decode(chunk));
    }
    expect(sent.first, startsWith('CAP LS 302'));
    expect(sent.join(), contains('NICK me'));
  });

  test('a ping is answered with the same token', () {
    final client = open();
    addTearDown(client.close);
    client.handleBytes(Uint8List.fromList(utf8.encode('PING :abc\r\n')));
    expect(utf8.decode(client.pollTransmit()!), 'PONG abc\r\n');
  });

  test('events drain as a batch and the model comes back typed', () {
    final client = open();
    addTearDown(client.close);
    client.handleBytes(
      Uint8List.fromList(utf8.encode(':s 001 me :Welcome\r\n:s 005 me CHANTYPES=# :ok\r\n')),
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

    final model = client.model();
    expect(model.me.nick, 'me');
    expect(model.channels, isEmpty);
  });

  test('a closed client takes no command', () {
    final client = open();
    client.close();
    expect(
      () => client.send(const CommandSetNick(nick: 'other')),
      throwsStateError,
    );
  });

  test('join sends a JOIN', () {
    final client = open();
    addTearDown(client.close);
    while (client.pollTransmit() != null) {}

    client.send(const CommandJoin(channel: '#obby'));
    expect(utf8.decode(client.pollTransmit()!), 'JOIN #obby\r\n');
  });

  test('a message sends a PRIVMSG', () {
    final client = open();
    addTearDown(client.close);
    while (client.pollTransmit() != null) {}

    client.send(
      const CommandSendMessage(target: '#obby', text: 'hello there'),
    );
    expect(utf8.decode(client.pollTransmit()!), 'PRIVMSG #obby :hello there\r\n');
  });

  test('typing sends a typing tag', () {
    final client = open();
    addTearDown(client.close);
    while (client.pollTransmit() != null) {}

    client.send(
      const CommandSetTyping(target: '#obby', state: TypingState.active),
    );
    expect(utf8.decode(client.pollTransmit()!), contains('+typing=active'));
  });

  test('a read marker counts in milliseconds and the engine writes the server-time', () {
    final client = open();
    addTearDown(client.close);
    while (client.pollTransmit() != null) {}

    client.send(
      const CommandMarkRead(target: '#obby', atMs: 1788688800123),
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

    void feed(String line) => client.handleBytes(Uint8List.fromList(utf8.encode('$line\r\n')));
    feed(':s 001 me :Welcome');
    feed(':s CAP me ACK :obsidianirc/voice');
    feed(':me!u@h JOIN ^general');
    while (client.pollTransmit() != null) {}

    expect(client.call(), isNull);
    client.send(
      const CommandSendVoiceSignal(
        channel: '^general',
        signal: VoiceSignalJoin(channel: '^general'),
      ),
    );
    expect(utf8.decode(client.pollTransmit()!), contains('TAGMSG ^general'));

    feed('@obsidianirc/rtc={"type":"joined","members":["alice"]} :s TAGMSG me');
    expect(client.call()!.participants['me']!.mic, OnOff.off);
    expect(client.call()!.participants['alice']!.mic, isNull);
    client.send(const CommandRequestCallOffer(channel: '^general'));

    client.pollEvents();
    feed(':op!u@h KICK ^general me :bye');
    final ended = client.pollEvents().whereType<ObbyEventCallEnded>().single;
    expect((ended.reason as CallEndKicked).by, 'op');
    expect(client.call(), isNull);
  });

  test('quit sends a QUIT', () {
    final client = open();
    addTearDown(client.close);
    while (client.pollTransmit() != null) {}

    client.send(const CommandQuit(reason: 'see you later'));
    expect(utf8.decode(client.pollTransmit()!), 'QUIT :see you later\r\n');
  });

  test('a timeout is reported once something is scheduled', () {
    final client = open();
    addTearDown(client.close);
    expect(client.pollTimeout(), isNull);
    client.handleConnected();
    expect(client.pollTimeout(), isNotNull);
  });

  test('using a closed client is an error rather than a crash', () {
    final client = open();
    client.close();
    client.close();
    expect(client.handleConnected, throwsStateError);
  });
}
