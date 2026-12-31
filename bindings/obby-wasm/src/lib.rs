//! WebAssembly bindings for `obby-client`.
//!
//! One `wasm-pack build --target web` artifact serves both the browser and Bun, so nothing here
//! may assume a DOM, a `window`, or a Node built-in. [`ObbyClient`] wraps [`Client`] and mirrors its poll/drain shape: a [`Command`] goes
//! in as a JS value, every pending [`Event`] comes out at once as a JS array, and bytes come out
//! separately from events, matching `poll_transmit` versus `poll_event` in the wrapped API.

use obby_client::proto::Casemapping;
use obby_client::{
    Client, Command, Config, Event, FileError, MessageKey, Now, SavedKeys, from_json,
};
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast as _, JsError, JsValue};

/// The TypeScript definitions of everything that crosses this boundary.
///
/// Generated from the Rust types by `make ts-types`, so a shape can never drift from the engine
/// that produces it. `wasm-bindgen` copies this verbatim into the package's `.d.ts`.
#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = include_str!("types.d.ts");

#[wasm_bindgen]
unsafe extern "C" {
    /// A [`Config`], as TypeScript sees it.
    #[wasm_bindgen(typescript_type = "Config")]
    pub type ConfigValue;

    /// A [`Command`], as TypeScript sees it.
    #[wasm_bindgen(typescript_type = "Command")]
    pub type CommandValue;

    /// Every [`obby_client::SavedTarget`], as TypeScript sees them.
    #[wasm_bindgen(typescript_type = "SavedTarget[]")]
    pub type SavedTargetsValue;

    /// Everything drained by [`ObbyClient::poll_events`], as TypeScript sees it.
    #[wasm_bindgen(typescript_type = "ObbyEvent[]")]
    pub type EventsValue;

    /// A [`obby_client::ClientState`], as TypeScript sees it.
    #[wasm_bindgen(typescript_type = "ClientState")]
    pub type StateValue;

    /// Every [`obby_client::TargetSummary`], as TypeScript sees them.
    #[wasm_bindgen(typescript_type = "TargetSummary[]")]
    pub type TargetsValue;

    /// Every [`obby_client::Member`] of a channel, as TypeScript sees them.
    #[wasm_bindgen(typescript_type = "Member[]")]
    pub type MembersValue;

    /// A page of [`obby_client::ChatMessage`], as TypeScript sees it.
    #[wasm_bindgen(typescript_type = "ChatMessage[]")]
    pub type MessagesValue;

    /// One [`obby_client::ChatMessage`], as TypeScript sees it.
    #[wasm_bindgen(typescript_type = "ChatMessage")]
    pub type MessageValue;

    /// A [`obby_client::MessageEdit`], as TypeScript sees it.
    #[wasm_bindgen(typescript_type = "MessageEdit")]
    pub type MessageEditValue;

    /// A [`MessageKey`], as TypeScript sees it.
    #[wasm_bindgen(typescript_type = "MessageKey")]
    pub type MessageKeyValue;

    /// A [`obby_client::Person`] we may not know, as TypeScript sees them.
    #[wasm_bindgen(typescript_type = "Person | null")]
    pub type PersonValue;

    /// A [`obby_client::MemberDetails`] who may not be there, as TypeScript sees them.
    #[wasm_bindgen(typescript_type = "MemberDetails | null")]
    pub type MemberDetailsValue;

    /// [`SavedKeys`], as TypeScript sees them.
    #[wasm_bindgen(typescript_type = "SavedKeys")]
    pub type SavedKeysValue;
}

/// Serialise the way the generated types say we do.
///
/// The default serialiser hands JavaScript a `Map` for every map, `undefined` for every absent
/// option, and a `BigInt` for every 64-bit number. The definitions promise a plain object, `null`
/// and `number`, and this is what keeps that promise, so `JSON.stringify` and `Object.keys` work on
/// anything this returns.
fn to_js<T: serde::Serialize + ?Sized>(value: &T) -> Result<JsValue, serde_wasm_bindgen::Error> {
    value.serialize(&serde_wasm_bindgen::Serializer::json_compatible())
}

/// Read a value a host passed in. The error names the field and leaves out its value.
fn from_js<T: serde::de::DeserializeOwned>(value: JsValue) -> Result<T, JsError> {
    let value: serde_json::Value = serde_wasm_bindgen::from_value(value)
        .map_err(|_| JsError::new("this holds more than plain JSON values"))?;
    Ok(from_json(&value.to_string())?)
}

/// A JavaScript number of milliseconds, or an id, as the engine's `u64`.
///
/// JavaScript has one number type, and `wasm-bindgen` would otherwise put a `BigInt` in every
/// signature that carries one, which a host would have to convert at every call. A
/// millisecond count is exact in an `f64` for the next quarter of a million years.
fn as_u64(value: f64) -> u64 {
    // a host that hands us a NaN, an infinity or a negative gets the epoch, which is wrong but
    // bounded; a panic in the middle of someone's render loop is not
    if value.is_finite() && value >= 0.0 {
        value.trunc() as u64
    } else {
        0
    }
}

fn now(monotonic_ms: f64, unix_ms: f64) -> Now {
    Now {
        monotonic_ms: as_u64(monotonic_ms),
        unix_ms: as_u64(unix_ms),
    }
}

/// The engine's `u64` of milliseconds, as a JavaScript number.
fn as_js_number(value: u64) -> f64 {
    value as f64
}

/// A file ready to upload, and what opens it again.
#[wasm_bindgen(getter_with_clone)]
pub struct SealedFile {
    /// The key, as base64.
    #[wasm_bindgen(readonly)]
    pub key: String,
    /// The nonce, as base64.
    #[wasm_bindgen(readonly)]
    pub nonce: String,
    /// The bytes to upload, under any name that ends in `.obb`.
    #[wasm_bindgen(readonly)]
    pub upload: Vec<u8>,
}

/// Open the bytes of an encrypted file after downloading them, with the key and nonce its message
/// carried. Throws when the key is wrong or a single byte changed.
#[wasm_bindgen(js_name = decryptFile)]
pub fn decrypt_file(download: &[u8], key: &str, nonce: &str) -> Result<Vec<u8>, JsError> {
    obby_client::decrypt_file(download, key, nonce).map_err(file_error)
}

/// The engine's version.
#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

/// An `Error` whose message is one of the words of the type `FileError`.
fn file_error(error: FileError) -> JsError {
    let word = serde_json::to_value(error).unwrap_or_default();
    JsError::new(word.as_str().unwrap_or_default())
}

/// One connection, wrapped for JavaScript.
///
/// A page that talks over a `WebSocket` uses `ObbyAsyncClient` from `obby-client/driver`, which owns
/// the loop. For any other transport, call [`Self::handle_connected`] when it opens and
/// [`Self::handle_bytes`] with what it read. After every call write out what
/// [`Self::poll_transmit`] returns until it returns nothing, read [`Self::poll_events`], and set one
/// timer for [`Self::poll_timeout`] that calls [`Self::tick`]. Close the transport on a `link_dead`
/// event, call [`Self::handle_disconnected`] whenever it closed, and open the next one when a
/// `reconnect_after` event says so.
///
/// The engine holds WebAssembly memory, so call `free` when you are done with it.
#[wasm_bindgen]
pub struct ObbyClient {
    inner: Client,
}

#[wasm_bindgen]
impl ObbyClient {
    /// Build an engine that has not connected yet. Nothing is written until [`Self::handle_connected`].
    ///
    /// `config` is a JS object with the same shape as [`Config`]. Only `nick` is required; every
    /// other field has a default.
    #[wasm_bindgen(constructor)]
    pub fn new(config: ConfigValue) -> Result<ObbyClient, JsError> {
        let config: Config = from_js(config.into())?;
        Ok(Self {
            inner: Client::new(config),
        })
    }

    /// Give the engine 32 bytes from `crypto.getRandomValues`, before every connection. A login
    /// with SCRAM needs them.
    #[wasm_bindgen(js_name = seedRandom)]
    pub fn seed_random(&mut self, seed: &[u8]) -> Result<(), JsError> {
        let seed = seed
            .try_into()
            .map_err(|_| JsError::new("the seed is 32 bytes long"))?;
        self.inner.seed_random(seed);
        Ok(())
    }

    /// Load the encryption keys the last run stored, before connecting.
    ///
    /// `saved` is what the last `keys_changed` event carried, or
    /// `{ version: 1, identity: null, peers: [] }` on a first run. Anything unreadable is reported as
    /// `keys_rejected`, and nothing private is sent until the user decides.
    #[wasm_bindgen(js_name = loadKeys)]
    pub fn load_keys(&mut self, saved: SavedKeysValue) {
        let saved = from_js(saved.into());
        self.inner
            .load_keys(saved.unwrap_or_else(|_| SavedKeys::malformed()));
    }

    /// The number others compare to be sure they encrypt with us, or `undefined` before the first
    /// encrypted chat.
    #[wasm_bindgen(js_name = safetyNumber)]
    pub fn safety_number(&self) -> Option<String> {
        self.inner.safety_number()
    }

    /// Encrypt a file with a key of its own, ready to upload. Throws for a file over 25 MiB, or
    /// before [`Self::seed_random`].
    #[wasm_bindgen(js_name = encryptFile)]
    pub fn encrypt_file(&mut self, file: &[u8]) -> Result<SealedFile, JsError> {
        let sealed = self.inner.encrypt_file(file).map_err(file_error)?;
        Ok(SealedFile {
            key: sealed.key.expose().to_owned(),
            nonce: sealed.nonce,
            upload: sealed.upload,
        })
    }

    /// Tell the engine the transport is up. `secure` is true for a `wss:` or a TLS connection.
    ///
    /// Every input takes two times, because the engine has no clock: `monotonicMs` from
    /// `performance.now()` drives every deadline, and `unixMs` from `Date.now()` stamps a message the
    /// server did not stamp itself.
    #[wasm_bindgen(js_name = handleConnected)]
    pub fn handle_connected(&mut self, secure: bool, monotonic_ms: f64, unix_ms: f64) {
        self.inner
            .handle_connected(secure, now(monotonic_ms, unix_ms));
    }

    /// Tell the engine its transport died. The model survives, so a reconnect can resume from it.
    #[wasm_bindgen(js_name = handleDisconnected)]
    pub fn handle_disconnected(&mut self) {
        self.inner.handle_disconnected();
    }

    /// Replace the settings. They apply from the next connection on.
    #[wasm_bindgen(js_name = updateConfig)]
    pub fn update_config(&mut self, config: ConfigValue) -> Result<(), JsError> {
        self.inner.update_config(from_js(config.into())?);
        Ok(())
    }

    /// Connect again without waiting. Sends `reconnect_after` with no delay, and `link_dead` first
    /// when a link is still open.
    #[wasm_bindgen(js_name = reconnectNow)]
    pub fn reconnect_now(&mut self) {
        self.inner.reconnect_now();
    }

    /// Ask the server for a sign of life now, and send `link_dead` within seconds if none comes.
    /// While a retry waits, ask for it now. Call it when the app resumes or the network changes.
    #[wasm_bindgen(js_name = checkLink)]
    pub fn check_link(&mut self, monotonic_ms: f64, unix_ms: f64) {
        self.inner.check_link(now(monotonic_ms, unix_ms));
    }

    /// Do whatever has fallen due. Call it when [`Self::poll_timeout`] says so. After the machine
    /// slept, read what the socket holds first, or call [`Self::check_link`].
    pub fn tick(&mut self, monotonic_ms: f64, unix_ms: f64) {
        self.inner.tick(now(monotonic_ms, unix_ms));
    }

    /// When [`Self::tick`] next has something to do, as a monotonic instant, or `undefined` when
    /// nothing is scheduled. A host can set one timer for exactly this instant instead of polling
    /// on an interval.
    #[wasm_bindgen(js_name = pollTimeout)]
    pub fn poll_timeout(&self) -> Option<f64> {
        self.inner.poll_timeout().map(as_js_number)
    }

    /// Hand a new client the chats the page stored, before it connects, with the `at_ms` of the last
    /// `caught_up` event it got, or 0 when it never got one.
    pub fn restore(&mut self, saved: SavedTargetsValue, caught_up_ms: f64) -> Result<(), JsError> {
        let caught_up_ms = as_u64(caught_up_ms);
        let caught_up_ms = (caught_up_ms > 0).then_some(caught_up_ms);
        self.inner.restore(from_js(saved.into())?, caught_up_ms);
        Ok(())
    }

    /// Do something on this connection.
    ///
    /// Anything the engine cannot read throws, rather than going quietly missing. A message ends in
    /// exactly one `send_confirmed` or `send_failed` event with its `id`.
    ///
    /// @example
    /// ```ts
    /// const agree = { type: "send", id: 1, target: "#obby", text: "agreed", reply_to: message.msgid };
    /// client.send(agree, performance.now(), Date.now());
    /// ```
    pub fn send(
        &mut self,
        command: CommandValue,
        monotonic_ms: f64,
        unix_ms: f64,
    ) -> Result<(), JsError> {
        let command: Command = from_js(command.into())?;
        self.inner.send(command, now(monotonic_ms, unix_ms));
        Ok(())
    }

    /// Feed whatever the transport read. Partial lines are held until the rest arrives.
    #[wasm_bindgen(js_name = handleBytes)]
    pub fn handle_bytes(&mut self, data: &[u8], monotonic_ms: f64, unix_ms: f64) {
        self.inner.handle_bytes(data, now(monotonic_ms, unix_ms));
    }

    /// Bytes the host should write to the transport, or `undefined` when there are none.
    ///
    /// One chunk per call, unlike [`Self::poll_events`]: a chunk is already the smallest unit a
    /// socket writes, so there is nothing to gain from batching it, and a growing [`Event`] never
    /// has to carry it.
    #[wasm_bindgen(js_name = pollTransmit)]
    pub fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        self.inner.poll_transmit()
    }

    /// Every event the engine has queued since the last call, as a JS array.
    ///
    /// Draining a batch instead of one event per call is what keeps this binding cheap on every
    /// target this core is bound into: a call across the WebAssembly boundary costs the same
    /// whether it carries one event or a hundred, so paying that cost once per drain rather than
    /// once per event is what actually saves work.
    ///
    /// @example
    /// ```ts
    /// for (const event of client.pollEvents()) {
    ///   switch (event.type) {
    ///     case "registered":
    ///       console.log(`registered as ${event.nick}`);
    ///       break;
    ///     case "model_changed":
    ///       if (event.change.type === "message_added") render(event.change.message);
    ///       break;
    ///     case "server_reply":
    ///       console.log(event.severity, event.code, event.text);
    ///       break;
    ///   }
    /// }
    /// ```
    #[wasm_bindgen(js_name = pollEvents)]
    pub fn poll_events(&mut self) -> Result<EventsValue, JsError> {
        Ok(to_js(&self.drain_events())?.unchecked_into())
    }

    /// The connection itself: phase, nick, capabilities, server settings, bots and calls.
    pub fn state(&self) -> Result<StateValue, JsError> {
        Ok(to_js(&self.inner.state())?.unchecked_into())
    }

    /// Every channel and private conversation, without members and messages.
    pub fn targets(&self) -> Result<TargetsValue, JsError> {
        Ok(to_js(&self.inner.targets())?.unchecked_into())
    }

    /// Everyone in a channel we are in.
    pub fn members(&self, channel: &str) -> Result<MembersValue, JsError> {
        Ok(to_js(&self.inner.members(channel))?.unchecked_into())
    }

    /// Up to `limit` messages, oldest first: the newest ones older than `before`, or the newest of
    /// all without it.
    ///
    /// @example
    /// ```ts
    /// const page = client.messages("#obby", null, 50);
    /// const older = client.messages("#obby", page[0].key, 50);
    /// ```
    pub fn messages(
        &self,
        target: &str,
        before: Option<MessageKeyValue>,
        limit: u32,
    ) -> Result<MessagesValue, JsError> {
        let before: Option<MessageKey> = match before {
            Some(key) => from_js(key.into())?,
            None => None,
        };
        let page = self.inner.messages(target, before, limit as usize);
        Ok(to_js(&page)?.unchecked_into())
    }

    /// Whether you may store what the user writes to this target. False when it is encrypted or
    /// withheld, for services such as `NickServ`, and for a target that no message can go to.
    ///
    /// Ask for each message. Before `loadKeys` only channels allow it.
    #[wasm_bindgen(js_name = mayKeep)]
    pub fn may_keep(&self, target: &str) -> bool {
        self.inner.may_keep(target)
    }

    /// What we know about someone, or `null` when we know nothing.
    pub fn person(&self, nick: &str) -> Result<PersonValue, JsError> {
        Ok(to_js(&self.inner.person(nick))?.unchecked_into())
    }

    /// Who somebody is in a channel, and what we may do with them there, or `null` when they are not
    /// there.
    ///
    /// It changes with their ranks and ours, so read it again after `member_changed`, `members_reset`,
    /// `our_modes_changed` and `isupport_token`.
    pub fn member(&self, channel: &str, nick: &str) -> Result<MemberDetailsValue, JsError> {
        Ok(to_js(&self.inner.member(channel, nick))?.unchecked_into())
    }

    /// A message you stored, with the `edit` of a `message_edited` change applied to it.
    ///
    /// `casemapping` is the server's `CASEMAPPING` token, which decides which reactions are by the
    /// same person.
    pub fn edited(
        message: MessageValue,
        edit: MessageEditValue,
        casemapping: Option<String>,
    ) -> Result<MessageValue, JsError> {
        let edited = Client::edited(
            from_js(message.into())?,
            &from_js(edit.into())?,
            Casemapping::parse(&casemapping.unwrap_or_default()),
        );
        Ok(to_js(&edited)?.unchecked_into())
    }

    /// Fold a nick or a channel name the way the server does, so two spellings of one name compare
    /// equal. `casemapping` is the server's `CASEMAPPING` token.
    pub fn fold(name: &str, casemapping: Option<String>) -> String {
        Casemapping::parse(&casemapping.unwrap_or_default())
            .fold(name)
            .into_string()
    }

    /// Whether a text has this word standing alone, whatever the case, which is how we find the nick of
    /// the user and the words of `set_highlights`. `casemapping` is the server's `CASEMAPPING` token.
    pub fn mentions(text: &str, word: &str, casemapping: Option<String>) -> bool {
        let casemapping = Casemapping::parse(&casemapping.unwrap_or_default());
        Client::mentions(text, word, casemapping)
    }

    /// Whether a mask of `set_ignored` is about this person. Without a username or a host, only a mask
    /// that takes any matches. `casemapping` is the server's `CASEMAPPING` token.
    #[wasm_bindgen(js_name = matchesMask)]
    pub fn matches_mask(
        mask: &str,
        nick: &str,
        username: Option<String>,
        host: Option<String>,
        casemapping: Option<String>,
    ) -> bool {
        let address = [username, host];
        let [username, host] = address.each_ref().map(Option::as_deref);
        let casemapping = Casemapping::parse(&casemapping.unwrap_or_default());
        Client::matches_mask(mask, nick, username, host, casemapping)
    }
}

impl ObbyClient {
    fn drain_events(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some(event) = self.inner.poll_event() {
            events.push(event);
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_client() -> ObbyClient {
        ObbyClient {
            inner: Client::new(Config::new("me")),
        }
    }

    // `JsValue` cannot be constructed off the wasm32 target: wasm-bindgen's externref shims panic
    // there by design, since there is no JS engine to hold the value. Everything below either
    // calls the exported methods directly with non-`JsValue` arguments, which is safe on any
    // target, or exercises the same serde contract `serde_wasm_bindgen` relies on through
    // `serde_json`. The `JsValue`-carrying methods (`new`, `send`, `pollEvents`) are
    // only exercised for real in a browser or through `wasm-pack test`.

    #[test]
    fn connected_queues_the_registration_burst() {
        let mut client = new_client();
        client.handle_connected(true, 0.0, 0.0);
        let first = client
            .poll_transmit()
            .expect("registration starts on connect");
        assert!(first.starts_with(b"CAP LS 302"));
    }

    #[test]
    fn poll_transmit_drains_one_chunk_at_a_time() {
        let mut client = new_client();
        client.handle_connected(true, 0.0, 0.0);
        assert!(client.poll_transmit().is_some(), "CAP LS");
        assert!(client.poll_transmit().is_some(), "NICK");
        assert!(client.poll_transmit().is_some(), "USER");
        assert!(client.poll_transmit().is_none());
    }

    #[test]
    fn handle_bytes_feeds_a_line_to_the_engine() {
        let mut client = new_client();
        client.handle_connected(true, 0.0, 0.0);
        while client.poll_transmit().is_some() {}
        client.handle_bytes(b"PING :abc\r\n", 0.0, 0.0);
        let reply = client.poll_transmit().expect("a PING gets a PONG");
        assert_eq!(reply, b"PONG abc\r\n");
    }

    #[test]
    fn tick_advances_the_clock_and_reports_the_next_deadline() {
        let mut client = new_client();
        client.handle_connected(true, 0.0, 0.0);
        while client.poll_transmit().is_some() {}
        let first_deadline = client
            .poll_timeout()
            .expect("keepalive is armed on connect");
        client.tick(first_deadline, 0.0);
        let next_deadline = client
            .poll_timeout()
            .expect("a fired deadline is replaced by the next one");
        assert!(
            next_deadline > first_deadline,
            "the dead-link timer now owns the next wake-up"
        );
    }

    #[test]
    fn drain_events_collects_every_pending_event_in_one_call() {
        let mut client = new_client();
        client.handle_bytes(b":s 001 me :Welcome\r\n", 0.0, 0.0);
        client.handle_bytes(b":s 005 me CASEMAPPING=ascii :are supported\r\n", 0.0, 0.0);
        let events = client.drain_events();
        assert_eq!(events.len(), 3, "one call drains everything queued so far");
        assert!(
            client.drain_events().is_empty(),
            "a second call finds nothing left"
        );
    }

    #[test]
    fn command_json_matches_the_shape_a_js_host_sends() {
        let command: Command =
            serde_json::from_str(r##"{"type":"join","channel":"#obby","key":null}"##)
                .expect("a command object with an explicit null key parses");
        assert_eq!(
            command,
            Command::Join {
                channel: "#obby".to_string(),
                key: None,
            }
        );
    }

    #[test]
    fn command_json_treats_a_missing_optional_field_as_none() {
        let command: Command = serde_json::from_str(r#"{"type":"quit"}"#)
            .expect("an omitted optional field defaults to None");
        assert_eq!(command, Command::Quit { reason: None });
    }

    #[test]
    fn a_host_that_leaves_out_what_the_reader_saw_hears_of_it() {
        let forget = r#"{"type":"forget_conversation","nick":"bob""#;
        let parse = |rest: &str| serde_json::from_str::<Command>(&format!("{forget}{rest}}}"));
        assert!(parse(r#","newest":null"#).is_ok());
        let refused = parse("").map_err(|error| error.to_string());
        assert_eq!(refused, Err("missing field `newest`".to_string()));
    }

    #[test]
    fn config_json_matches_the_shape_a_js_host_sends() {
        let config: Config = serde_json::from_str(
            r#"{"nick":"me","username":"me","realname":"me","password":null,"sasl":null,"retention":200,"alt_nicks":[]}"#,
        )
        .expect("every field Config declares is present");
        assert_eq!(config.nick, "me");
    }

    #[test]
    fn a_javascript_host_only_has_to_supply_the_nick() {
        let config: Config = serde_json::from_str(r#"{"nick":"me"}"#)
            .expect("Config carries serde defaults for everything but the nick");
        assert_eq!(config.nick, "me");
        assert_eq!(config.alt_nicks, [] as [std::string::String; 0]);
        assert!(config.sasl.is_none());
    }
}
