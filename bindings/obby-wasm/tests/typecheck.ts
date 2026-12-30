// A consumer that has to keep compiling.
//
// The package's types are generated from the Rust, so this file is what proves they are still
// usable: every shape a host touches, under `tsc --strict`, with no `any` anywhere.

import init, {
  ObbyClient,
  decryptFile,
  type Command,
  type Model,
  type ObbyEvent,
  type SavedKeys,
  type VoiceRoom,
} from "../pkg/obby_wasm.js";

await init();

// only the nick is required, and every other field has a default
const client = new ObbyClient({ nick: "typed", retention: 200 });

// what the page stored last time comes back before we connect
client.restore([
  { name: "#obby", is_channel: true, key: null, topic: null, read_marker: { type: "not_told" }, messages: [] },
]);

client.handleConnected(true);

// every command is a method, with the arguments it actually takes
client.join("#obby");
client.send(1, "#obby", "hello");
client.setTyping("#obby", "active");
client.command({
  type: "history",
  id: 2,
  target: "#obby",
  range: { type: "before", at: { msgid: "m1", time_ms: 1767268800000 } },
  limit: 50,
});
client.markRead("#obby", Date.now());
client.sendVoiceSignal("^general", { type: "join" });
client.requestCallOffer("^general");
client.watchNicks(["alice", "bob"]);

const call: VoiceRoom | null = client.state().call;
for (const person of Object.values(call?.participants ?? {})) {
  console.log(person?.nick, person?.role, person?.mic, person?.speaking);
}

// and the generic form stays, for a command a host builds itself
const join: Command = { type: "join", channel: "#obby", key: null };
client.command(join);

// keys come from the last run, and what changed goes back to the store
const stored: SavedKeys = { version: 1, identity: null, peers: [] };
client.loadKeys(stored);
client.command({ type: "encryption", nick: "alice", action: { type: "start" } });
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
        client.command({ type: "encryption", nick: event.nick, action });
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
    default:
      break;
  }
}

const bytes: Uint8Array | undefined = client.pollTransmit();
client.handleBytes(bytes ?? new Uint8Array());
client.tick(performance.now(), Date.now());

const timeout: number | undefined = client.pollTimeout();
const model: Model = client.model();
console.log(timeout, model.me.nick, Object.keys(model.channels).length);

// the small reads, for a host that shows one part at a time
console.log(client.state().phase, client.targets().map((target) => target.unread));
console.log(client.members("#obby").map((member) => member.prefixes + member.person.nick));
const page = client.messages("#obby", null, 50);
console.log(client.messages("#obby", page[0]?.key, 50).length, client.person("alice")?.account);
for (const message of page) {
  const edited = ObbyClient.edited(message, { type: "react", by: "bob", emoji: "👍" }, "ascii");
  console.log(edited.reactions["👍"]);
}

client.free();
