// What the definitions promise, checked against what the module actually returns.
//
// `tsc` only checks the generated file against itself. This runs the module and asserts the shapes
// a consumer sees: plain objects rather than `Map`, `null` rather than `undefined`, and `number`
// rather than `BigInt`. Those three drifted apart once already.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import init, { ObbyClient, decryptFile, version } from "../pkg/obby_wasm.js";

const wasm = fileURLToPath(new URL("../pkg/obby_wasm_bg.wasm", import.meta.url));
await init({ module_or_path: readFileSync(wasm) });

const client = new ObbyClient({ nick: "runtime" });
client.handleConnected(true, 0, 0);
client.handleBytes(
  new TextEncoder().encode(":server 001 runtime :Welcome\r\n:runtime JOIN #obby\r\n"),
  0,
  0,
);

const events = client.pollEvents();
assert.ok(Array.isArray(events), "pollEvents returns an array");
const registered = events.find((event) => event.type === "registered");
assert.equal(registered.nick, "runtime");

const state = client.state();
assert.equal(state.isupport instanceof Map, false, "a map crosses as a plain object");
assert.equal(state.me.account, null, "an absent option crosses as null");
assert.ok(JSON.stringify(state).length > 0, "the state survives JSON.stringify");
assert.deepEqual(client.targets().map((target) => target.name), ["#obby"]);

assert.match(version(), /^\d+\.\d+\.\d+/);
const wrong = { name: "Error", message: "the field `channel` is missing" };
assert.throws(() => client.send({ type: "part" }, 0, 0), wrong);

client.send({ type: "send", id: 1, target: "#obby", text: "hello" }, 0, 0);
const sent = new TextDecoder().decode(client.pollTransmit());
assert.ok(sent.length > 0);

client.handleBytes(new TextEncoder().encode(":bob PRIVMSG runtime :hi\r\n"), 1000, 1788688800123);
assert.equal(client.messages("bob", undefined, 1)[0].key.time_ms, 1788688800123);

assert.equal(client.state().call, null, "no call crosses as null");
client.handleBytes(
  new TextEncoder().encode(
    ":server CAP runtime ACK :obsidianirc/voice\r\n:runtime JOIN ^general\r\n",
  ),
  0,
  0,
);
client.send({ type: "send_voice_signal", channel: "^general", signal: { type: "join" } }, 0, 0);
client.handleBytes(
  new TextEncoder().encode('@obsidianirc/rtc={"type":"joined"} :server TAGMSG runtime\r\n'),
  0,
  0,
);
const call = client.state().call;
assert.equal(call.joined, true);
assert.equal(call.participants.runtime.mic, "off");

assert.equal(typeof client.pollTimeout(), "number", "milliseconds cross as plain numbers");

const [stored] = JSON.parse(
  readFileSync(
    new URL("../../../crates/obby-client/tests/stored/messages.json", import.meta.url),
  ),
);
const edited = ObbyClient.edited(stored, { type: "react", by: "carol", emoji: "👍" }, "ascii");
assert.deepEqual(edited.reactions, { "👍": ["bob", "carol"] }, "an edit applies to a stored message");
assert.equal(ObbyClient.fold("[Bob]"), "{bob}", "names fold as RFC 1459 says by default");

client.seedRandom(new Uint8Array(32).fill(7));
client.loadKeys({ version: 1, identity: null, peers: [] });
while (client.pollTransmit());
client.send({ type: "encryption", nick: "bob", action: { type: "start" } }, 0, 0);
const incomplete = { type: "encryption", nick: "bob", action: { type: "accept" } };
assert.throws(() => client.send(incomplete, 0, 0), /`safety_number` is missing/);
assert.throws(() => new ObbyClient({ nick: "me", allow_insecure_logn: true }), /`allow_insecure_logn`/);
client.send({ type: "send_raw_line", line: "PRIVMSG bob :a secret" }, 0, 0);
assert.equal(client.pollTransmit(), undefined, "plain text stays here");
const refused = client.pollEvents().find((event) => event.type === "message_withheld");
assert.deepEqual([refused.nick, refused.text], ["bob", "a secret"]);

client.send({ type: "reset_encryption_identity" }, 0, 0);
assert.match(client.safetyNumber(), /^[0-9A-F ]+$/i);
const { saved } = client.pollEvents().findLast((event) => event.type === "keys_changed");
assert.equal(typeof saved.identity.signing_key, "string", "a key crosses as text to store");
const restarted = new ObbyClient({ nick: "runtime" });
restarted.loadKeys(JSON.parse(JSON.stringify(saved)));
assert.equal(restarted.safetyNumber(), client.safetyNumber());
restarted.loadKeys(null);
assert.ok(restarted.pollEvents().some((event) => event.type === "keys_rejected"));
restarted.free();

const photo = new Uint8Array([1, 2, 3]);
const sealed = client.encryptFile(photo);
assert.deepEqual(decryptFile(sealed.upload, sealed.key, sealed.nonce), photo);
assert.throws(() => decryptFile(photo, sealed.key, sealed.nonce), { message: "altered" });

client.free();
console.log("the runtime shapes match the definitions");
