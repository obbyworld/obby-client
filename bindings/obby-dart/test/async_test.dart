import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:obby_client/obby_client.dart';
import 'package:obby_client/obby_client_async.dart';
import 'package:test/test.dart';

const config = Config(nick: 'me');

void main() {
  test('connecting queues the registration burst onto the fake socket', () {
    final incoming = StreamController<List<int>>();
    final sent = <String>[];
    final driver = ObbyAsyncClient(
      config,
      incoming.stream,
      (data) => sent.add(utf8.decode(data)),
      secure: true,
    );
    addTearDown(() async {
      await driver.close();
      await incoming.close();
    });

    expect(sent.join(), startsWith('CAP LS 302'));
    expect(sent.join(), contains('NICK me'));
  });

  test('a 001 fed into the incoming stream produces a registered event', () async {
    final incoming = StreamController<List<int>>();
    final driver = ObbyAsyncClient(config, incoming.stream, (_) {}, secure: true);
    addTearDown(() async {
      await driver.close();
      await incoming.close();
    });

    final firstEvent = driver.events.first;
    incoming.add(utf8.encode(':server 001 me :Welcome\r\n'));

    final event = await firstEvent;
    expect(event, isA<ObbyEventRegistered>());
    expect((event as ObbyEventRegistered).nick, 'me');
  });

  test('a message in the first chunk has the time it came', () async {
    final incoming = StreamController<List<int>>();
    final driver = ObbyAsyncClient(config, incoming.stream, (_) {}, secure: true);
    addTearDown(driver.close);

    incoming.add(utf8.encode(':server 001 me :Welcome\r\n:bob!u@h PRIVMSG me :hi\r\n'));
    await pumpEventQueue();
    final came = driver.client.messages('bob', limit: 1).single.key.timeMs;
    expect(DateTime.now().millisecondsSinceEpoch - came, lessThan(60000));
  });

  test('a chunk arriving after the transport errored is dropped', () async {
    final incoming = StreamController<List<int>>();
    final driver = ObbyAsyncClient(config, incoming.stream, (_) {}, secure: true);
    addTearDown(driver.close);

    incoming.addError(const SocketException('the link died'));
    await pumpEventQueue();
    incoming.add(utf8.encode(':server 001 me :Welcome\r\n'));
    await pumpEventQueue();

    expect(driver.client.version, isNotEmpty, reason: 'a late chunk must not reach a dead driver');
  });

  test('the transport closing ends the event stream without closing the client', () async {
    final incoming = StreamController<List<int>>();
    final driver = ObbyAsyncClient(config, incoming.stream, (_) {}, secure: true);
    addTearDown(driver.close);

    final last = driver.events.toList();
    await incoming.close();

    expect(await last, [isA<ObbyEventReconnectAfter>()]);
    expect(driver.client.version, isNotEmpty, reason: 'the engine survives a dead transport');
  });

  test('a message still waiting when the transport closes ends as failed', () async {
    final incoming = StreamController<List<int>>();
    final driver = ObbyAsyncClient(config, incoming.stream, (_) {}, secure: true);
    addTearDown(driver.close);

    final events = driver.events.toList();
    incoming.add(utf8.encode(':server 001 me :Welcome\r\n'));
    await pumpEventQueue();
    driver.send(const CommandSend(id: 7, target: '#obby', text: 'hello'));
    await incoming.close();

    final failed = (await events).whereType<ObbyEventSendFailed>().single;
    expect(failed.id, 7);
    expect(failed.reason, isA<SendFailureUnanswered>());
  });
}
