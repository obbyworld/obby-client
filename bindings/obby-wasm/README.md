# obby-client

**Write the interface. This handles IRC.**

This is an IRCv3 engine for the browser and for Bun, compiled to WebAssembly. It speaks the protocol,
logs in, and keeps the channels, members and messages, so you can start with the part that people see.

```sh
npm install obby-client
```

## A whole client

This program joins a channel, prints what people say, and connects again when the connection is lost.
Your server or its gateway has to offer IRC over a WebSocket.

```ts
import init from "obby-client";
import { ObbyAsyncClient } from "obby-client/driver";

await init();
const irc = new ObbyAsyncClient({ nick: "mynick" });
const connect = () => irc.attach(new WebSocket("wss://irc.example.org"));
let retry: ReturnType<typeof setTimeout> | undefined;
connect();

for await (const event of irc.events) {
  switch (event.type) {
    case "registered":
      irc.send({ type: "join", channel: "#obby" });
      break;
    case "model_changed":
      if (event.change.type === "message_added") {
        const { target, message } = event.change;
        console.log(`${target} <${message.sender}> ${message.text}`);
      }
      break;
    case "reconnect_after":
      clearTimeout(retry);
      retry = setTimeout(connect, event.after_ms);
      break;
  }
}
```

`ObbyAsyncClient` owns the clock and the timers. Call `irc.checkLink()` when the page wakes up or the
network changes, and `irc.close()` when you are done.

`irc.client` is the engine itself. Read what you want to show from it at any time: `state()`,
`targets()`, `members(channel)`, `messages(chat)` and `person(nick)`.

## Without a build step

```html
<script type="module">
  import init from "https://cdn.jsdelivr.net/npm/obby-client/obby_wasm.js";
  import { ObbyAsyncClient } from "https://cdn.jsdelivr.net/npm/obby-client/driver.js";
</script>
```

Write a version after the name, as in `obby-client@1.2.3`, for a page you ship.

## Without the driver

Use `ObbyClient` when you have another transport than a WebSocket. Its
[reference](https://obbyworld.github.io/obby-client/typescript/) says what to call when.

## Build from source

Run `make wasm` in a checkout of <https://github.com/obbyworld/obby-client>.
