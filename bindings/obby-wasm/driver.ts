import { ObbyClient, type Command, type Config, type ObbyEvent } from "./pkg/obby_wasm.js";

/** The part of a `WebSocket` we use. A browser's own and the one of the `ws` package both fit. */
export interface SocketLike {
  binaryType: string;
  readonly readyState: number;
  readonly url: string;
  // `any`, because a browser and `ws` each have an event class of their own
  onopen: ((event: any) => void) | null;
  onmessage: ((event: any) => void) | null;
  onclose: ((event: any) => void) | null;
  send(data: Uint8Array<ArrayBuffer>): void;
  close(): void;
}

const OPEN = 1;
const LINE_END = new TextEncoder().encode("\r\n");

/**
 * Drives one {@link ObbyClient} over one WebSocket after another, so its chats and settings outlive
 * a lost connection. It owns the clock and the timers.
 *
 * Call {@link attach} with every socket you open. When one closes, or never opens, a
 * `reconnect_after` event says when to open the next. A later one replaces the wait before it.
 *
 * @example
 * ```ts
 * await init();
 * const irc = new ObbyAsyncClient({ nick: "mynick" });
 * const connect = () => irc.attach(new WebSocket("wss://irc.example.org"));
 * connect();
 *
 * let retry;
 * for await (const event of irc.events) {
 *   if (event.type === "registered") irc.send({ type: "join", channel: "#obby", key: null });
 *   if (event.type === "reconnect_after") {
 *     clearTimeout(retry);
 *     retry = setTimeout(connect, event.after_ms);
 *   }
 * }
 * ```
 */
export class ObbyAsyncClient {
  /** The engine. Read from it freely, and call {@link pump} after you changed something on it. */
  readonly client: ObbyClient;

  /** What happened, in order, until {@link close}. One loop reads it. */
  readonly events: AsyncGenerator<ObbyEvent, void, void>;

  #queue: ObbyEvent[] = [];
  #wake: (() => void) | undefined;
  #timer: ReturnType<typeof setTimeout> | undefined;
  #socket: SocketLike | undefined;
  #isClosed = false;

  constructor(config: Config) {
    this.client = new ObbyClient(config);
    this.events = this.#drain();
  }

  /**
   * Starts a new connection over a socket that is open or still opening, in place of the one before
   * it. A `wss:` address tells the engine that passwords may go over it.
   */
  attach(socket: SocketLike): void {
    this.#dropSocket();
    if (this.#isClosed) return socket.close();
    this.#socket = socket;
    socket.binaryType = "arraybuffer";
    socket.onopen = () => {
      this.client.seedRandom(crypto.getRandomValues(new Uint8Array(32)));
      this.client.handleConnected(socket.url.startsWith("wss:"), performance.now(), Date.now());
      this.pump();
    };
    socket.onmessage = ({ data }) => {
      const line = typeof data === "string" ? new TextEncoder().encode(data) : new Uint8Array(data);
      this.client.handleBytes(line, performance.now(), Date.now());
      // an IRC server sends one line in each message, without the line end the engine waits for
      this.client.handleBytes(LINE_END, performance.now(), Date.now());
      this.pump();
    };
    socket.onclose = () => this.detach();
    // a socket that is open already never says so again
    if (socket.readyState === OPEN) socket.onopen(undefined);
  }

  /** Closes the connection, for one that died without saying so. Does nothing without one. */
  detach(): void {
    if (!this.#socket) return;
    this.#dropSocket();
    this.client.handleDisconnected();
    this.pump();
  }

  /** Do something on this connection now. */
  send(command: Command): void {
    this.client.send(command, performance.now(), Date.now());
    this.pump();
  }

  /**
   * Ask the server for a sign of life now, or for the retry that waits. Call it when the page
   * resumes or the network changes.
   */
  checkLink(): void {
    this.client.checkLink(performance.now(), Date.now());
    this.pump();
  }

  /** Writes what the engine wants to send, hands out its events, and sets the next timer. */
  pump(): void {
    if (this.#isClosed) return;
    clearTimeout(this.#timer);
    if (this.#socket?.readyState === OPEN) {
      for (let line = this.client.pollTransmit(); line; line = this.client.pollTransmit()) {
        this.#socket.send(line.slice(0, -LINE_END.length) as Uint8Array<ArrayBuffer>);
      }
      const due = this.client.pollTimeout();
      if (due !== undefined) {
        this.#timer = setTimeout(() => this.#tick(), Math.max(0, due - performance.now()));
      }
    }
    const events = this.client.pollEvents();
    this.#queue.push(...events);
    this.#wake?.();
    if (events.some((event) => event.type === "link_dead")) this.detach();
  }

  /** Closes the connection, ends {@link events} and frees the engine. */
  close(): void {
    if (this.#isClosed) return;
    this.#isClosed = true;
    clearTimeout(this.#timer);
    this.#dropSocket();
    this.#wake?.();
    this.client.free();
  }

  #tick(): void {
    this.client.tick(performance.now(), Date.now());
    this.pump();
  }

  /** Closes the socket and stops listening to it, since it reports its end later. */
  #dropSocket(): void {
    const socket = this.#socket;
    if (!socket) return;
    this.#socket = undefined;
    socket.onopen = socket.onmessage = socket.onclose = null;
    socket.close();
  }

  async *#drain(): AsyncGenerator<ObbyEvent, void, void> {
    while (true) {
      yield* this.#queue.splice(0);
      if (this.#isClosed) return;
      if (this.#queue.length === 0) await new Promise<void>((resolve) => (this.#wake = resolve));
    }
  }
}
