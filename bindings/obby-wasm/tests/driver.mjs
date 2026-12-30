// The driver against a fake socket: no real network, just the `send`/`onmessage`/`onclose` shape.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import init from "../pkg/obby_wasm.js";
import { connect } from "../pkg/driver.js";

const wasm = fileURLToPath(new URL("../pkg/obby_wasm_bg.wasm", import.meta.url));
await init({ module_or_path: readFileSync(wasm) });

class FakeSocket {
  sent = [];
  onmessage = null;
  onclose = null;
  onopen = null;
  send(data) {
    this.sent.push(data);
  }
  close() {
    this.onclose?.();
  }
}

const socket = new FakeSocket();
const { client, events, close } = connect(socket, { nick: "driver" });

socket.onopen();
assert.ok(socket.sent.length > 0, "connecting queues the registration burst");
const first = new TextDecoder().decode(socket.sent[0]);
assert.ok(first.startsWith("CAP LS 302"), "the registration burst reaches the fake socket");

const stream = events();
socket.onmessage({ data: new TextEncoder().encode(":server 001 driver :Welcome\r\n") });
const { value: registered } = await stream.next();
assert.equal(registered.type, "registered", "a 001 produces a registered event on the stream");
assert.equal(registered.nick, "driver");
assert.equal(client.state().me.nick, "driver", "the underlying client is reachable directly");

close();

// what the host asks for leaves at once, not with the next line from the server
const asking = new FakeSocket();
const asked = connect(asking, { nick: "asking" });
const answers = asked.events();
asked.send({ type: "send", id: 1, target: "bob", text: "too early" });
assert.equal(asking.sent.length, 0, "nothing is written to a socket that is still opening");
assert.equal((await answers.next()).value.type, "send_failed");
asking.onopen();
asking.onmessage({ data: ":server 001 asking :Welcome\r\n" });
assert.equal((await answers.next()).value.type, "registered");
const wrote = () => new TextDecoder().decode(Buffer.concat(asking.sent.splice(0)));
wrote();
asked.send({ type: "join", channel: "#obby", key: null });
assert.equal(wrote(), "JOIN #obby\r\n");
asked.checkLink();
assert.equal(wrote(), "PING asking\r\n");
asked.send({ type: "set_topic", channel: "", topic: null });
assert.equal((await answers.next()).value.type, "command_refused", "a refusal arrives at once too");
asked.client.reconnectNow();
asked.pump();
assert.equal((await answers.next()).value.type, "link_dead", "pump hands out what a client call did");
asked.close();
asked.send({ type: "join", channel: "#obby", key: null });
asked.checkLink();
asked.pump();
asked.close();
assert.equal(wrote(), "", "nothing happens on a handle that is closed");

// a server without server-time leaves the time of a message to us, from the very first chunk on
const early = new FakeSocket();
const clocked = connect(early, { nick: "early" });
early.onopen();
const said = ":server 001 early :Welcome\r\n:bob!u@h PRIVMSG early :hi\r\n";
early.onmessage({ data: new TextEncoder().encode(said) });
const age = Date.now() - clocked.client.messages("bob", undefined, 1)[0].key.time_ms;
assert.ok(age < 60_000, "the first message has the time it came");
clocked.close();

// nothing arrives on a dead link, so only the timer can end it
const silent = new FakeSocket();
const waiting = connect(silent, { nick: "silent" });
silent.onopen();
silent.onmessage({ data: ":server 001 silent :Welcome\r\n" });
const { now } = performance;
const { setTimeout: later } = globalThis;
let alarm;
globalThis.setTimeout = (callback, delay) => (alarm = { callback, delay });
waiting.checkLink();
const due = now.call(performance) + alarm.delay + 1;
performance.now = () => due;
alarm.callback();
performance.now = now;
globalThis.setTimeout = later;
const heard = waiting.events();
assert.equal((await heard.next()).value.type, "registered");
assert.equal((await heard.next()).value.type, "link_dead", "the driver ticks when it is time");
waiting.close();

// a socket handed over already open never fires onopen again
class OpenSocket extends FakeSocket {
  readyState = 1;
}

const open = new OpenSocket();
const started = connect(open, { nick: "already" });
assert.ok(
  open.sent.length > 0,
  "a socket that is already open still gets the registration burst",
);
started.close();

// what the disconnect itself says still reaches a host that is listening
const dropped = new FakeSocket();
const dropping = connect(dropped, { nick: "dropped" });
dropped.onopen();
const last = dropping.events();
dropped.onclose();
assert.equal((await last.next()).value.type, "reconnect_after");
assert.equal((await last.next()).done, true, "the stream ends once it is drained");
dropping.close();

// a socket that never opened asks for the next one as well
const refused = new FakeSocket();
const unopened = connect(refused, { nick: "refused" });
refused.onclose();
assert.equal((await unopened.events().next()).value.type, "reconnect_after");
unopened.close();

// closing detaches the handlers, so a late message cannot reach a freed client
const late = new FakeSocket();
const ending = connect(late, { nick: "late" });
late.onopen();
ending.close();
assert.equal(late.onmessage, null, "close detaches the message handler before freeing the client");
late.onclose?.();

console.log("the driver drives the registration burst and the event stream");
