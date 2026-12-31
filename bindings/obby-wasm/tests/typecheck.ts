// A consumer that has to keep compiling.
//
// The package's types are generated from the Rust, so this file is what proves they are still
// usable: every shape a host touches, under `tsc --strict`, with no `any` anywhere.

import init, {
  ObbyClient,
  decryptFile,
  type Command,
  type ObbyEvent,
  type SavedKeys,
  type VoiceRoom,
} from "../pkg/obby_wasm.js";
import { ObbyAsyncClient } from "../driver.js";

await init();

// only the nick is required, and every other field has a default
const client = new ObbyClient({ nick: "typed", retention: 200 });

// what the page stored last time comes back before we connect
client.restore([
  { name: "#obby", is_channel: true, key: null, topic: null, read_marker: { type: "not_told" }, messages: [] },
], 0);

client.handleConnected(true, 0, 0);

// one method takes every command, with the fields it actually has
const join: Command = { type: "join", channel: "#obby" };
client.send(join, 0, 0);
client.send({ type: "send", id: 1, target: "#obby", text: "hello" }, 0, 0);
client.send({ type: "kick", channel: "#obby", nick: "bob" }, 0, 0);
client.send({ type: "set_typing", target: "#obby", state: "active" }, 0, 0);
client.send({
  type: "history",
  id: 2,
  target: "#obby",
  range: { type: "before", at: { msgid: "m1", time_ms: 1767268800000 } },
  limit: 50,
}, 0, 0);
client.send({ type: "mark_read", target: "#obby", at_ms: Date.now() }, 0, 0);
client.send({ type: "send_voice_signal", channel: "^general", signal: { type: "join" } }, 0, 0);
client.send({ type: "watch_nicks", nicks: ["alice", "bob"] }, 0, 0);
// @ts-expect-error a command that lacks a field does not compile
client.send({ type: "request_call_offer" }, 0, 0);

const call: VoiceRoom | null = client.state().call;
for (const person of Object.values(call?.participants ?? {})) {
  console.log(person?.nick, person?.role, person?.mic, person?.speaking);
}

// keys come from the last run, and what changed goes back to the store
const stored: SavedKeys = { version: 1, identity: null, peers: [] };
client.loadKeys(stored);
client.send({ type: "encryption", nick: "alice", action: { type: "start" } }, 0, 0);
const safetyNumber: string | undefined = client.safetyNumber();
const sealed = client.encryptFile(new Uint8Array([1, 2, 3]));
const opened: Uint8Array = decryptFile(sealed.upload, sealed.key, sealed.nonce);
console.log(safetyNumber, opened.length);

const events: ObbyEvent[] = client.pollEvents();
for (const event of events) {
  switch (event.type) {
    case "registered":
      console.log(event.nick);
      break;
    case "model_changed":
      if (event.change.type === "message_added") {
        console.log(event.change.target, event.change.message.text);
      } else if (event.change.type === "message_edited" && event.change.edit.type === "react") {
        console.log(event.change.msgid, event.change.edit.emoji);
      }
      break;
    case "encryption_changed":
      if (event.state.type === "stopped") {
        console.log(event.state.reason, event.safety_number);
      }
      if (event.state.type === "offer_received" && event.safety_number) {
        const action = { type: "accept", safety_number: event.safety_number } as const;
        client.send({ type: "encryption", nick: event.nick, action }, 0, 0);
      }
      break;
    case "keys_changed":
      console.log(event.saved.peers.length);
      break;
    case "message_withheld":
      console.log(event.nick, event.text, event.reason);
      break;
    case "call_ended":
      console.log(event.channel, event.reason.type === "kicked" ? event.reason.by : null);
      break;
    case "server_reply":
      console.log(event.severity, event.code, event.text);
      break;
  }
}

const bytes: Uint8Array | undefined = client.pollTransmit();
client.handleBytes(bytes ?? new Uint8Array(), 0, 0);
client.tick(performance.now(), Date.now());

const timeout: number | undefined = client.pollTimeout();
console.log(timeout, client.state().me.nick);

// the small reads, for a host that shows one part at a time
console.log(client.state().phase, client.targets().map((target) => target.unread));
console.log(client.members("#obby").map((member) => member.prefixes + member.person.nick));
const page = client.messages("#obby", null, 50);
const kept: boolean = client.mayKeep("#obby");
console.log(kept);
console.log(client.messages("#obby", page[0]?.key, 50).length, client.person("alice")?.account);
const seen: boolean = page.some(
  (it) =>
    ObbyClient.mentions(it.text, "rust", "ascii") &&
    !ObbyClient.matchesMask("*!*@spam.example", it.sender, it.username, it.host, "ascii"),
);
console.log(seen);
const allowed: string | undefined = client.member("#obby", "alice")?.may_kick;
console.log(allowed);
for (const message of page) {
  const edited = ObbyClient.edited(message, { type: "react", by: "bob", emoji: "👍" }, "ascii");
  console.log(edited.reactions["👍"]);
}

client.free();

// a browser's own socket fits the driver
const irc = new ObbyAsyncClient({ nick: "typed" });
irc.attach(new WebSocket("wss://irc.example.org"));
irc.close();
