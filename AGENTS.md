# obby-client: agent guide

The protocol and state engine behind every Obby client. One Rust core, bound into C, TypeScript
(browser and Bun), Python and Dart, so porting a client is mostly the UI.

It does no I/O. The host owns the socket, the clock and the screen; the engine owns the protocol and
the model.

## Layout

```
crates/
  obby-proto/          wire format, no state, no connection
    src/message.rs     line parsing and serialisation
    src/tags.rs        message tags and their escaping
    src/casemap.rs     CASEMAPPING and the CaseFolded key type
    src/isupport.rs    005 tokens and the typed settings they drive
    src/mode.rs        MODE parsing, arity driven by CHANMODES and PREFIX
    src/format.rs      mIRC formatting and CTCP into spans
    src/servertime.rs  the server-time tag to milliseconds and back
  tests/               the official ircdocs parser vectors
  obby-client/         the engine
    src/client.rs      the connection: registration, PING, ISUPPORT, the poll loop
    src/client/checks.rs    what stops a command before it reaches the wire
    src/client/bots.rs      what bots offer, and one invocation checked and sent
    src/client/commands.rs  each host command as the lines it becomes
    src/client/compose.rs   one text as the lines and batches a server takes
    src/client/events.rs    what the host has not read yet, up to a limit
    src/client/history.rs   pages of history, for the host and for what we missed while away
    src/client/inbound.rs   where a parsed line goes: batches, the model, the host
    src/client/listings.rs  what a server lists line by line, reported whole
    src/client/markers.rs   how far we read each chat, asked of the server or kept here
    src/client/named_modes.rs  channel modes by name, kept by their letter when they have one
    src/client/reads.rs     the small reads a host uses in place of the whole model
    src/client/pacing.rs    bursts, held back to what a server lets through
    src/client/resume.rs    what a reconnect asks for again, and the chats a host stored
    src/client/sending.rs   a message with a host's id, from the wire to how it ended
    src/caps.rs        capability negotiation state
    src/sasl.rs        mechanisms, response chunking, the exchange state
    src/scram.rs       SCRAM-SHA-256, so the password never crosses the wire
    src/model.rs       channels, members, conversations, the message log
    src/model/unread.rs  what a read marker leaves unread
    src/session.rs     protocol lines folded into the model
    src/session/messages.rs  which chat a line belongs to, its rows, and edits to a message
    src/session/whois.rs     what a WHOIS says, for the person and for each connection
    src/batch.rs       batch tracking, nesting, in-batch dedup
    src/timer.rs       deadlines and reconnect backoff, no clock of its own
    src/wall_clock.rs  what time it is, and which times of a server cannot be true
    src/command.rs     what a host asks the connection to do
    src/monitor.rs     watching who is online
    src/input.rs       the JSON a host hands over, with errors that name the field
    src/json.rs        the JSON a wire tag carries, read without a JSON crate
    src/extensions.rs  the Obby extensions: link previews, command list, invitations, bots
    src/voice.rs       voice signalling frames and their JSON, never the media plane
    src/call.rs        the one call we can be in: who may signal it, whose turn it is to offer, how
                       it ends
    src/room.rs        who is in the call and what they are doing
    src/sdp.rs         session descriptions larger than one line
    src/turn.rs        which relay addresses are well formed
    src/e2ee/          encrypted private chats: handshake, ratchet, wire format, who may send what
    src/random.rs      the generator the host seeds
  tests/chat/          sending, history, unread counts and where a message lands, through the public API
  tests/encryption_model/  random people on a hostile server, where `SEEDS=20000` runs more of them
  tests/hostile/       everything at once on servers that say anything, where `SEEDS=20000` runs more
  tests/model/         random conversations over bad links, where `PROPTEST_CASES=20000` runs more
  tests/transcripts/   recorded sessions, replayed and snapshotted
  examples/echo-bot.rs a working client in one file, built by CI
bindings/
  obby-ffi/            the C ABI, and the only place unsafe lives
  obby-wasm/           one wasm-pack artifact for the browser and for Bun, plus driver.ts, which
                       runs it over a WebSocket
  obby-python/         PyO3, packaged by maturin
  obby-dart/           a Dart package over the C ABI, plus obby_client_async.dart, which runs it
                       over a socket
    hook/build.dart    bundles the library in prebuilt/, which only a release has, or builds it
```

## Commands

```
make check     # after every change
make test      # nextest plus doctests
make fix       # autofix formatting and the mechanical lints
make ci        # everything CI runs, before a commit
```

`make help` lists the rest. The Makefile is the only source of truth for what CI runs; every CI job
body is one `make` target.

A changed snapshot is a behaviour change. Read the diff with `make snap`, and only then
`make snap-accept`. Never accept one blindly and never edit a `.snap` by hand.

## Rules

- Work is done when `make ci` passes. Not before.
- No `unwrap`, `expect`, `panic!`, `todo!` or `unimplemented!` outside tests. Clippy denies them.
- No `#[allow(...)]` to silence a denied lint. `allow_attributes` is denied for exactly this reason:
  fix the code.
- Comments explain why, never what, and never narrate a change.
- A new dependency needs a reason. The core's dependency list is a portability budget: everything in
  it has to build for `wasm32-unknown-unknown` and for `no_std`.
- Commit messages are one line.

## Architecture and decisions

**Sans-io, synchronous, poll-driven.** Bytes and time go in through `handle_bytes`; bytes,
events and the next wake-up come out through `poll_transmit`, `poll_event` and `poll_timeout`. This
is the `quinn-proto` and `rustls` shape. Callbacks are deliberately absent: a callback needs a
different lifetime, threading and re-entrancy contract in each of the five languages this is bound
into, and a drain loop needs none. It also makes every test a pure function of bytes in to events
out, with no runtime and no mocks.

**Effects are queued, never re-entrant.** A handler mutates state and pushes onto the outbound
queues. It never calls back into the engine mid-update, so firing an event can never corrupt the
update that produced it.

**Owned types, not borrowed.** `Message` owns its strings. A borrowed `Message<'a>` parses faster,
but every consumer reaches it across a boundary where a Rust lifetime cannot follow, so the copy has
to happen somewhere. Here it happens once.

**Time is a `u64` of host-supplied milliseconds**, not `Instant`. `Instant` is not `no_std`, does not
exist in wasm, and cannot cross an FFI boundary. The host already has a clock.

**A person is described once.** Nick, account, away state and metadata live on `Person`, keyed by
the folded nick, not copied into a `Membership` per channel. A `Membership` holds only what is
channel-specific, which is the prefixes. One record for one person is what keeps two views of them
from disagreeing.

**The core owns the model, including the messages.** Not just protocol state: channels, members,
private chats, metadata, unread counts and the message lists. Retention is one configurable limit per
target, applied identically to live traffic and to history backfill. Deduplicating a replay and
merging a history page both need to see what is already held, so a forgetful core would push its
hardest logic into every app. Storing is still the app's: it reads the chats, asks `may_keep`, and
hands them back with `restore`.

**Casemapping is a type, not a convention.** A nick or channel is only ever a map key as
`CaseFolded`, produced by the connection's `Casemapping`. `to_lowercase` is wrong on any server that
does not advertise `ascii`, which is most of them: `rfc1459` folds `{}|^` together with `[]\~`, and
getting that wrong gives one person two records.

**The trailing `:` is written only where it is needed** (empty parameter, one containing a space, or
one starting with a colon). Both forms are legal and parse identically; this one round-trips.

**Mode arity comes from the server, never a table.** `parse_channel_modes` reads `CHANMODES` and
`PREFIX` to decide which letters consume an argument. Getting one wrong shifts every argument after
it onto the wrong letter, so an unadvertised letter is treated as taking none: a missing argument is
the cheaper mistake than a shifted one.

**Reconnection is the engine's, dialling is the host's.** The `Client` survives a dead link with its
state intact and says when to retry; the host opens the socket. The replay after `handle_connected`
authenticates, rejoins with the stored channel key, resubscribes MONITOR and metadata, and asks for
history from the last message it saw.

**Nothing returns a `Result` during normal operation.** An unparseable line is counted and dropped.
Everything else is a typed event.

**The TypeScript definitions are generated, never written.** `make ts-types` derives them from the
Rust with `ts-rs`, CI fails on drift, `make ts-check` type-checks a consumer against them and then
runs that consumer against the built module. That last step exists because `tsc` alone only checks
the generated file against itself: it cannot see that `serde_wasm_bindgen` hands JavaScript a `Map`
where the definition says object.

**Nothing has a method per command.** There is one function that takes any `Command`: `command` in
Rust, `send` in TypeScript, Python and Dart, `obby_client_send` in C. The types of the commands are
generated, so a new command needs no line of binding code, and `api_parity.rs` fails on one.

**C speaks JSON and nothing else.** The settings and the commands go in as JSON, and the events and
the reads come out as JSON. A second way in C types would have to grow with every event.

**A driver outlives its connection.** `ObbyAsyncClient` in TypeScript and in Dart holds one engine,
and `attach` gives it the next socket. It closes a socket that went silent, and it never dials: the
host does, when `reconnect_after` says so.

**Every README has one full example, and CI runs it.** `scripts/check-readmes.py` runs each against a
server that hangs up twice, so an example has to drain, wait and connect again.

**The Dart types are closed.** `scripts/generate-model-types.py` writes every command, event and
model type as a sealed class. A host that lists every case in its `switch` gets a compile error for
each thing a new engine adds, so there is no `Unknown` variant and no hand-written copy.

**Everything that crosses a binding serialises `snake_case`.** `Command`, `Event` and `Change` all
have a `type` tag in `snake_case`, so a Python, Dart or JavaScript host reads one convention rather
than guessing per type which side of the boundary chose the casing.

**Every line reaches the host.** Anything the engine does not model yet is emitted as `Event::Raw`,
so a host is never blind to traffic and can implement ahead of the core.

**A handle is not synchronised, and that is a documented contract, not an accident.** Every
`obby-ffi` function turns the raw pointer into an exclusive `&mut Client`, so two threads touching
one handle is undefined behaviour rather than a race with a wrong answer. C cannot enforce this, so
it is stated in the crate docs, in the generated header, on every function that takes a handle, and
in the Dart wrapper. Do not remove those.

**`obby-ffi` is the only crate where `unsafe` is allowed.** Every other crate denies it, and that
crate exists so they can: the C boundary cannot be written without it. Every function there has a
`# Safety` section, and nothing may panic across the boundary, because a panic unwinding into C is
undefined behaviour.

**Feature flags are a portability budget**, not a menu: `std`, `serde`, `obby`, `voice`, `e2ee`. A
stream bridge takes none of the chat model; the web app takes all of it. `voice` is signaling and
room state only, never the media plane. `e2ee` is fully portable, because X25519, Ed25519,
XChaCha20-Poly1305 and HKDF-SHA256 all have pure-Rust implementations that build for wasm.

## Testing

Three layers. Unit tests next to the code. The official ircdocs parser vectors in
`crates/obby-proto/tests`, generated from upstream YAML and never edited by hand. Golden transcripts
in `crates/obby-client/tests/transcripts`, replayed into a snapshot of everything the engine sent
and the model it ended up with.

`make live` runs the engine against the server that `OBBY_LIVE_SERVER` names. It is ignored by
default, because a suite that fails when the network drops is a suite people learn to ignore. It is
the only test here that proves the engine against a server whose answers we did not write down
first, so run it before a release: it asserts zero unparseable lines. Golden transcripts are written
from the specifications first, then captured from a real session, and replayed byte for byte.

## Sources

The protocol this implements lives in three places, all of them outside this repo:

- IRCv3 specifications, <https://ircv3.net/irc/>, and the Modern IRC document,
  <https://modern.ircdocs.horse/>.
- The Obby extensions, <https://github.com/obbyworld/extensions>. Treat it as background, not as a
  specification: it is incomplete and in places wrong. It documents a batch type and an attribution
  tag for channel-bots that do not exist on the wire, and a `manage-bots` permission that exists in
  neither the server nor the client, while the voice signalling it describes covers about half the
  frame types actually in use. Whole subsystems appear nowhere in it. Implement against the wire.
- The client this replaces the protocol half of, <https://github.com/obbyworld/obby>, and the
  server, <https://github.com/obbyworld/ObbyIRCd>.
