# obby-client

**Write the interface. This handles IRC.**

An IRCv3 engine with the client model built in, compiled to WebAssembly. It parses the protocol,
negotiates capabilities, authenticates, and keeps channels, members, conversations and their
messages. It does no I/O: you feed it bytes and the time, it tells you what happened and what to
send. One build serves both the browser and Bun, and every shape it hands you is typed.

```sh
npm install obby-client
```

The type definitions ship with the package and are generated from the Rust, so a change to the
engine reaches you as a type error.

```ts
import init, { ObbyClient, type Command, type ObbyEvent } from "obby-client";

await init();
const client = new ObbyClient({ nick: "mynick" });
client.handleConnected(true, performance.now(), Date.now());

socket.onmessage = (message) => {
  client.handleBytes(new Uint8Array(message.data), performance.now(), Date.now());
  for (const event of client.pollEvents()) render(event);
  for (let bytes; (bytes = client.pollTransmit()); ) socket.send(bytes);
};

client.send({ type: "join", channel: "#obby", key: null }, performance.now(), Date.now());
```

`client.send()` takes every command, as an object of the type `Command`.

`client.state()`, `client.targets()`, `client.members()`, `client.messages()` and `client.person()`
read what the connection knows. `client.pollTimeout()` says when to call `client.tick(performance.now(), Date.now())`,
so you can sleep until then.

## The driver

`obby-client/driver` owns the loop above, so you don't have to write it: it flushes
`pollTransmit`, tells the engine the time, schedules the next `tick` from `pollTimeout()`, and hands
you the events as an async iterator.

```ts
import { connect } from "obby-client/driver";

const socket = new WebSocket("wss://irc.example.org/webirc");
socket.binaryType = "arraybuffer";

const { send, events } = connect(socket, { nick: "mynick" });
for await (const event of events()) {
  if (event.type === "registered") send({ type: "join", channel: "#obby", key: null });
}
```

The manual loop shown above still works: the driver is an optional convenience over it, not a
replacement for it.

## Build from source

```sh
wasm-pack build --target web
```
