// The driver against a socket that behaves as a browser's does against an IRC server: every message
// is one line without a line end, and a socket that closes reports it later.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { ObbyAsyncClient } from "../pkg/driver.js";
import init from "../pkg/obby_wasm.js";

await init({ module_or_path: readFileSync(new URL("../pkg/obby_wasm_bg.wasm", import.meta.url)) });

class FakeSocket {
  readyState = 0;
  url = "wss://irc.example.org";
  sent = [];
  isClosed = false;

  opens() {
    this.readyState = 1;
    this.onopen({});
  }
  says(...lines) {
    for (const line of lines) this.onmessage({ data: line });
  }
  closes() {
    this.readyState = 3;
    this.onclose?.({});
  }
  send(data) {
    this.sent.push(new TextDecoder().decode(data));
  }
  close() {
    this.isClosed = true;
  }
}

const welcome = ":server 001 me :Welcome";

/** A driver on an open socket, and what reads its events up to one of a type. */
function start(...lines) {
  const irc = new ObbyAsyncClient({ nick: "me" });
  const socket = new FakeSocket();
  irc.attach(socket);
  socket.opens();
  socket.says(...lines);
  const until = async (type) => {
    const seen = [];
    while (seen.at(-1) !== type) seen.push((await irc.events.next()).value.type);
    return seen;
  };
  return { irc, socket, until };
}

test("a line without a line end is a whole line, as text and as bytes", async () => {
  const { irc, socket, until } = start(new TextEncoder().encode(welcome).buffer);
  await until("registered");
  socket.says(":bob!u@h PRIVMSG me :hi");
  const [message] = irc.client.messages("bob", undefined, 1);
  assert.equal(message.text, "hi");
  assert.ok(Date.now() - message.key.time_ms < 60_000, "it has the time it came");
  irc.close();
});

test("each message we send is one line without a line end", () => {
  const { irc, socket } = start();
  assert.deepEqual(socket.sent, ["CAP LS 302", "NICK me", "USER me 0 * me"]);
  irc.close();
});

test("nothing is written to a socket that is still opening", async () => {
  const irc = new ObbyAsyncClient({ nick: "me" });
  const socket = new FakeSocket();
  irc.attach(socket);
  irc.send({ type: "send", id: 1, target: "bob", text: "too early" });
  assert.deepEqual(socket.sent, []);
  assert.equal((await irc.events.next()).value.type, "send_failed");
  irc.close();
});

test("a socket that is open already is used at once", () => {
  const irc = new ObbyAsyncClient({ nick: "me" });
  const socket = new FakeSocket();
  socket.readyState = 1;
  irc.attach(socket);
  assert.equal(socket.sent[0], "CAP LS 302");
  irc.close();
});

test("a command leaves at once", () => {
  const { irc, socket } = start(welcome);
  socket.sent.length = 0;
  irc.send({ type: "join", channel: "#obby", key: null });
  irc.checkLink();
  assert.deepEqual(socket.sent, ["JOIN #obby", "PING me"]);
  irc.close();
});

test("a lost connection asks for a new one and keeps the chats for it", async () => {
  const { irc, socket, until } = start(welcome, ":me!u@h JOIN #obby", ":bob!u@h PRIVMSG me :hi");
  socket.closes();
  await until("reconnect_after");

  const second = new FakeSocket();
  irc.attach(second);
  second.opens();
  second.says(welcome);
  assert.ok(second.sent.includes("JOIN #obby"));
  assert.equal(irc.client.messages("bob", undefined, 1)[0].text, "hi");
  irc.close();
});

test("a socket that never opened asks for the next one", async () => {
  const irc = new ObbyAsyncClient({ nick: "me" });
  const socket = new FakeSocket();
  irc.attach(socket);
  socket.closes();
  assert.equal((await irc.events.next()).value.type, "reconnect_after");
  irc.close();
});

test("a link that goes silent is closed and asks for a new one", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { irc, socket, until } = start(welcome);
  irc.checkLink();
  const { now } = performance;
  performance.now = () => now.call(performance) + 600_000;
  t.mock.timers.tick(600_000);
  performance.now = now;
  assert.deepEqual(await until("reconnect_after"), ["registered", "link_dead", "reconnect_after"]);
  assert.ok(socket.isClosed);
  irc.close();
});

test("a socket that is replaced is closed, and asks for no other one", async () => {
  const { irc, socket, until } = start(welcome);
  const second = new FakeSocket();
  irc.attach(second);
  assert.ok(socket.isClosed);
  assert.equal(socket.onmessage, null);
  second.opens();
  second.says(welcome);
  await until("registered");
  assert.deepEqual(await until("registered"), ["registered"]);
  irc.close();
});

test("closing ends the events, and closing twice is safe", async () => {
  const { irc, socket, until } = start(welcome);
  await until("registered");
  const last = irc.events.next();
  irc.close();
  irc.close();
  assert.equal((await last).done, true);
  assert.ok(socket.isClosed);
  assert.throws(() => irc.send({ type: "join", channel: "#obby", key: null }));
});
