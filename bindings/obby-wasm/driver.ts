// The manual drain loop, written once.
//
// `ObbyClient` is sans-io: something has to tell it the time with every input, call `pollTransmit`
// after it, and schedule the next `tick` from `pollTimeout()`. That loop is the same in every host,
// so this writes it once for every consumer. The manual loop in the package README keeps working;
// this is an optional convenience over it.

import { ObbyClient, type Command, type Config, type ObbyEvent } from "./pkg/obby_wasm.js";

/** The slice of `WebSocket` the driver needs, so a Node `ws` socket fits without a DOM lib. */
export interface SocketLike {
  send(data: Uint8Array): void;
  close(): void;
  /** `WebSocket.OPEN` is 1 everywhere; a transport that does not report one is treated as opening. */
  readonly readyState?: number;
  /** A `wss:` address tells the engine that passwords may go over this socket. */
  readonly url?: string;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: (() => void) | null;
  onopen: (() => void) | null;
}

/** A live connection: commands go in through `send`, events come out of `events()`. */
export interface DriverHandle {
  /** The engine, for its reads and its settings. */
  readonly client: Omit<ObbyClient, "send" | "checkLink">;
  events(): AsyncGenerator<ObbyEvent, void, void>;
  /** Do something on this connection now. */
  send(command: Command): void;
  /** Ask the server for a sign of life now. Call it when the page resumes or the network changes. */
  checkLink(): void;
  /**
   * Write and hand out what the engine holds now. Call it after `reconnectNow`, `updateConfig`,
   * `restore` or `loadKeys` on the client.
   */
  pump(): void;
  /** Close the socket and free the client. A command sent after it does nothing. */
  close(): void;
}

/** What `readyState` reads when a socket is already usable. */
const OPEN = 1;

/** Bytes out of `event.data`, whatever shape the transport handed us. */
function toBytes(data: unknown): Uint8Array {
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  if (data instanceof Uint8Array) return data;
  if (typeof data === "string") return new TextEncoder().encode(data);
  throw new TypeError("socket message was neither binary nor text");
}

/**
 * Drive an `ObbyClient` off a socket that is already open (or about to open). Owns the poll loop:
 * tells the engine the time, flushes `pollTransmit` after every input, and schedules the next
 * `tick` from `pollTimeout()` with `setTimeout`, so the loop sleeps until the engine has something
 * to do.
 *
 * @example
 * ```ts
 * const socket = new WebSocket("wss://irc.example.org/webirc");
 * socket.binaryType = "arraybuffer";
 * const { send, events } = connect(socket, { nick: "mynick" });
 * for await (const event of events()) {
 *   if (event.type === "registered") send({ type: "join", channel: "#obby", key: null });
 * }
 * ```
 */
export function connect(socket: SocketLike, config: Config): DriverHandle {
  const client = new ObbyClient(config);
  const queue: ObbyEvent[] = [];
  let wake: (() => void) | undefined;
  let isFreed = false;
  let state: "opening" | "open" | "closed" = "opening";
  let timer: ReturnType<typeof setTimeout> | undefined;

  const pump = () => {
    if (isFreed) return;
    // a browser throws when we write to a socket that is still opening
    if (state === "open") {
      for (let bytes = client.pollTransmit(); bytes; bytes = client.pollTransmit()) {
        socket.send(bytes);
      }
    }
    for (const event of client.pollEvents()) queue.push(event);
    wake?.();
    clearTimeout(timer);
    const deadline = client.pollTimeout();
    if (deadline !== undefined && state === "open") {
      timer = setTimeout(tick, Math.max(0, deadline - performance.now()));
    }
  };

  const tick = () => {
    client.tick(performance.now(), Date.now());
    pump();
  };

  const start = () => {
    state = "open";
    client.seedRandom(crypto.getRandomValues(new Uint8Array(32)));
    const isSecure = socket.url?.startsWith("wss:") ?? false;
    client.handleConnected(isSecure, performance.now(), Date.now());
    pump();
  };

  socket.onopen = start;

  socket.onmessage = (event) => {
    if (state === "closed") return;
    client.handleBytes(toBytes(event.data), performance.now(), Date.now());
    pump();
  };

  socket.onclose = () => {
    if (state === "closed") return;
    state = "closed";
    client.handleDisconnected();
    pump();
  };

  // a socket handed to us already open never fires `onopen` again, and the registration burst would
  // sit in the engine forever waiting for it
  if (socket.readyState === OPEN) start();

  async function* events(): AsyncGenerator<ObbyEvent, void, void> {
    while (state !== "closed" || queue.length > 0) {
      if (queue.length === 0) {
        await new Promise<void>((resolve) => {
          wake = resolve;
        });
        continue;
      }
      yield queue.shift() as ObbyEvent;
    }
  }

  return {
    client,
    events,
    send: (command) => {
      if (isFreed) return;
      client.send(command, performance.now(), Date.now());
      pump();
    },
    checkLink: () => {
      if (isFreed) return;
      client.checkLink(performance.now(), Date.now());
      pump();
    },
    pump,
    close: () => {
      if (isFreed) return;
      isFreed = true;
      state = "closed";
      clearTimeout(timer);
      // the socket delivers its close asynchronously, so a handler still attached would reach a
      // freed client
      socket.onmessage = null;
      socket.onclose = null;
      socket.onopen = null;
      socket.close();
      wake?.();
      client.free();
    },
  };
}
