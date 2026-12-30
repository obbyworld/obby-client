import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:obby_client/obby_client_async.dart';
import 'package:test/test.dart';

/// One connection to a server that says what the test tells it to.
class FakeLink extends Stream<Uint8List> implements Socket {
  final _incoming = StreamController<Uint8List>();
  final _done = Completer<void>();
  final sent = StringBuffer();
  bool isClosed = false;

  void attachTo(ObbyAsyncClient driver) => driver.attach(this, secure: true);

  @override
  StreamSubscription<Uint8List> listen(
    void Function(Uint8List)? onData, {
    Function? onError,
    void Function()? onDone,
    bool? cancelOnError,
  }) => _incoming.stream.listen(onData, onError: onError, onDone: onDone);

  @override
  void add(List<int> data) => sent.write(utf8.decode(data));

  @override
  Future<void> get done => _done.future;

  @override
  void destroy() => isClosed = true;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);

  Future<void> refusesWrites() async {
    _done.completeError(const SocketException('broken pipe'));
    await pumpEventQueue();
  }

  Future<void> says(String line) async {
    _incoming.add(utf8.encode('$line\r\n'));
    await pumpEventQueue();
  }

  Future<void> dies() async {
    _incoming.addError(const SocketException('the link died'));
    await pumpEventQueue();
  }

  Future<void> closes() async {
    unawaited(_incoming.close());
    await pumpEventQueue();
  }
}

void main() {
  late ObbyAsyncClient driver;
  late List<ObbyEvent> events;
  late FakeLink link;

  setUp(() {
    driver = ObbyAsyncClient(const Config(nick: 'me'));
    events = [];
    driver.events.listen(events.addAll);
    link = FakeLink()..attachTo(driver);
  });
  tearDown(() => driver.close());

  test('attaching starts the login', () {
    expect('${link.sent}', allOf(startsWith('CAP LS 302'), contains('NICK me')));
  });

  test('what the server says becomes events', () async {
    await link.says(':server 001 me :Welcome');
    expect(events.whereType<ObbyEventRegistered>().single.nick, 'me');
  });

  test('a message in the first chunk has the time it came', () async {
    await link.says(':server 001 me :Welcome\r\n:bob!u@h PRIVMSG me :hi');
    final came = driver.client.messages('bob', limit: 1).single.key.timeMs;
    expect(DateTime.now().millisecondsSinceEpoch - came, lessThan(60000));
  });

  test('a message still waiting when the transport closes ends as failed', () async {
    await link.says(':server 001 me :Welcome');
    driver.send(const CommandSend(id: 7, target: '#obby', text: 'hello'));
    await link.closes();
    final failed = events.whereType<ObbyEventSendFailed>().single;
    expect(failed.id, 7);
    expect(failed.reason, isA<SendFailureUnanswered>());
  });

  test('a lost link asks for a new one and keeps the chats for it', () async {
    await link.says(':server 001 me :Welcome\r\n:me!u@h JOIN #obby');
    await link.dies();
    expect(events.last, isA<ObbyEventReconnectAfter>());

    final next = FakeLink()..attachTo(driver);
    await next.says(':server 001 me :Welcome');
    expect('${next.sent}', contains('JOIN #obby'));
  });

  test('a write that fails ends the link', () async {
    await link.says(':server 001 me :Welcome');
    await link.refusesWrites();
    expect(events.last, isA<ObbyEventReconnectAfter>());
  });

  test('every connection that cannot be opened asks for another one', () async {
    await link.dies();
    driver
      ..connectFailed()
      ..connectFailed();
    await pumpEventQueue();
    final delays = events.whereType<ObbyEventReconnectAfter>().map((event) => event.afterMs);
    expect(delays, [2000, 4000, 8000]);
  });

  test('a connection that cannot be opened ends neither the one we have nor a closed driver', () async {
    await link.says(':server 001 me :Welcome');
    driver.connectFailed();
    await pumpEventQueue();
    expect(events.whereType<ObbyEventReconnectAfter>(), isEmpty);
    driver
      ..close()
      ..connectFailed();
  });

  test('the old transport is not heard after a new one', () async {
    final next = FakeLink()..attachTo(driver);
    await link.says(':server 001 me :Welcome');
    expect(events.whereType<ObbyEventRegistered>(), isEmpty);
    await next.says(':server 001 me :Welcome');
    expect(events.whereType<ObbyEventRegistered>(), hasLength(1));
    expect(link.isClosed, isTrue);
    expect(events.whereType<ObbyEventReconnectAfter>(), isEmpty, reason: 'we have a connection');
  });

  test('what is sent without a transport is reported and never written later', () async {
    await link.says(':server 001 me :Welcome');
    await link.dies();
    driver.send(const CommandSend(id: 9, target: '#obby', text: 'too late'));
    await pumpEventQueue();
    expect(events.whereType<ObbyEventSendFailed>().single.id, 9);

    final next = FakeLink()..attachTo(driver);
    await next.says(':server 001 me :Welcome');
    expect('${next.sent}', isNot(contains('too late')));
  });

  test('a connection that is no socket gets whole lines and is closed once', () async {
    final incoming = StreamController<Uint8List>();
    final lines = <String>[];
    var timesClosed = 0;
    driver.attachStream(
      incoming.stream,
      write: (bytes) => lines.add(utf8.decode(bytes)),
      close: () => timesClosed++,
      secure: true,
    );
    expect(link.isClosed, isTrue);
    incoming.add(utf8.encode(':server 001 me :Welcome\r\n'));
    await pumpEventQueue();
    expect(events.whereType<ObbyEventRegistered>(), hasLength(1));
    expect(lines, everyElement(endsWith('\r\n')));
    expect(lines.where((line) => line.trimRight().contains('\n')), isEmpty);
    unawaited(incoming.close());
    await pumpEventQueue();
    driver.close();
    expect(timesClosed, 1);
    expect(events.last, isA<ObbyEventReconnectAfter>());
  });

  test('checking the link asks the server for an answer', () async {
    await link.says(':server 001 me :Welcome');
    link.sent.clear();
    driver.checkLink();
    expect('${link.sent}', contains('PING'));
  });

  test('a link that answers nothing is closed, and asks for a new one', () async {
    await link.says(':server 001 me :Welcome');
    driver.checkLink();
    while (!events.any((event) => event is ObbyEventReconnectAfter)) {
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
    expect(events.whereType<ObbyEventLinkDead>(), hasLength(1));
    expect(link.isClosed, isTrue);
  });

  test('closing twice, or while bytes are waiting, is safe', () async {
    unawaited(link.says(':server 001 me :Welcome'));
    driver
      ..close()
      ..close();
    await pumpEventQueue();
    expect(events, isEmpty);
  });
}
