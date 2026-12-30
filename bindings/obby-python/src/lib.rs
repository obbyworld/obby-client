//! Python bindings for `obby-client`, packaged with maturin.
//!
//! [`Client`] wraps [`obby_client::Client`] and mirrors its poll/drain shape, the same one
//! `bindings/obby-wasm` binds into JavaScript: a command goes in, every pending event comes out at
//! once as a batch, and bytes come out separately from events, matching `poll_transmit` versus
//! `poll_event` in the wrapped API.
//!
//! `pythonize` is not part of this build. A command and the config both cross as JSON text rather
//! than a native `dict`: without `pythonize`, the only other way to turn an arbitrary Python
//! object into a `serde_json::Value` is a hand-written recursive walk of it, which is exactly the
//! class of code `pythonize` exists to replace, and which is expensive to get right under the
//! "never panic" rule (nested containers, non-string keys, an int that does not fit an `i64`). A
//! JSON string sidesteps all of that: `serde_json::from_str` either parses or turns into a
//! `ValueError`, and it is also what lets the parser be exercised by `cargo test` with no
//! interpreter attached. Building one in Python is one `json.dumps(...)` call away.
//!
//! Events and the model cross the other direction, from an owned Rust value out to Python, where
//! the natural shape is a real `dict`/`list` rather than a string the caller has to parse again.
//! The standard library's `json.loads` builds that from the JSON text `serde_json` already
//! produces, which is far less code than a hand-written `serde_json::Value` to `PyObject` walker
//! and just as correct.

use ::obby_client::proto::Casemapping;
use ::obby_client::{Client as CoreClient, Command, Config, MessageKey, Now, SendOptions, Typing};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyType;

mod convert;

/// One connection, wrapped for Python.
///
/// No method here can panic: a bad argument becomes a `ValueError` with a message, because a panic
/// that unwinds into CPython aborts the interpreter instead of raising an exception.
///
/// ```python
/// import socket, time
/// from obby_client import Client
///
/// sock = socket.create_connection(("irc.example.org", 6667))
/// started = time.monotonic()
/// client = Client("mynick")
/// client.handle_connected(secure=True)
///
/// while True:
///     while (out := client.poll_transmit()) is not None:
///         sock.sendall(out)
///
///     client.handle_bytes(sock.recv(4096))
///     client.tick(int((time.monotonic() - started) * 1000), int(time.time() * 1000))
///
///     for event in client.poll_events():
///         if event["type"] == "registered":
///             client.join("#obby")
///             client.send_message("#obby", "hello")
/// ```
#[pyclass(module = "obby_client")]
pub struct Client {
    inner: CoreClient,
}

#[pymethods]
impl Client {
    /// Build an engine that has not connected yet. Nothing is written until [`Self::handle_connected`].
    ///
    /// Only `nick` is required; every other setting keeps the core's default when it is omitted.
    /// `sasl` is the one argument that is not a scalar, so it crosses as a dict, or as JSON text,
    /// in the shape `obby_client::Credentials` serialises to: a `mechanism` of `"plain"`,
    /// `"external"` or `"scram"`, alongside that mechanism's own fields.
    ///
    /// ```python
    /// client = Client("mynick", retention=200)
    /// client = Client("mynick", sasl={"mechanism": "plain", "username": "me", "password": "pw"})
    /// ```
    #[new]
    #[pyo3(signature = (nick, *, username=None, realname=None, password=None, sasl=None, retention=None, alt_nicks=None))]
    fn new(
        nick: String,
        username: Option<String>,
        realname: Option<String>,
        password: Option<String>,
        sasl: Option<&Bound<'_, PyAny>>,
        retention: Option<usize>,
        alt_nicks: Option<Vec<String>>,
    ) -> PyResult<Self> {
        let mut config = Config::new(nick);
        if let Some(username) = username {
            config.username = username;
        }
        if let Some(realname) = realname {
            config.realname = realname;
        }
        config.password = password.map(Into::into);
        if let Some(sasl) = sasl {
            let sasl = convert::credentials_from_json(&python_to_json(sasl)?)
                .map_err(|err| PyValueError::new_err(format!("invalid sasl: {err}")))?;
            config.sasl = Some(sasl);
        }
        if let Some(retention) = retention {
            config.retention = retention;
        }
        if let Some(alt_nicks) = alt_nicks {
            config.alt_nicks = alt_nicks;
        }
        Ok(Self {
            inner: CoreClient::new(config),
        })
    }

    /// Build an engine from a whole config at once, for a host that already holds one as a dict or
    /// as JSON text, rather than as separate arguments.
    ///
    /// `config` has the same shape as `obby_client::Config`. Only `nick` is required.
    #[classmethod]
    #[pyo3(text_signature = "(config)")]
    fn from_config(_cls: &Bound<'_, PyType>, config: &Bound<'_, PyAny>) -> PyResult<Self> {
        let config = python_to_json(config)?;
        let config = convert::config_from_json(&config)
            .map_err(|err| PyValueError::new_err(format!("invalid config: {err}")))?;
        Ok(Self {
            inner: CoreClient::new(config),
        })
    }

    /// Give the engine 32 bytes from `os.urandom`, before every connection. A login with SCRAM
    /// needs them.
    fn seed_random(&mut self, seed: [u8; 32]) {
        self.inner.seed_random(seed);
    }

    /// Tell the engine the transport is up. `secure` is true when it is encrypted to a server whose
    /// certificate was checked.
    fn handle_connected(&mut self, py: Python<'_>, secure: bool) {
        let inner = &mut self.inner;
        py.detach(move || inner.handle_connected(secure));
    }

    /// Tell the engine its transport died. The model survives, so a reconnect can resume from it.
    fn handle_disconnected(&mut self, py: Python<'_>) {
        let inner = &mut self.inner;
        py.detach(move || inner.handle_disconnected());
    }

    /// Replace the settings, from a dict or JSON text in the shape of `obby_client::Config`. They
    /// apply from the next connection on.
    #[pyo3(text_signature = "(config)")]
    fn update_config(&mut self, config: &Bound<'_, PyAny>) -> PyResult<()> {
        let config = python_to_json(config)?;
        let config = convert::config_from_json(&config)
            .map_err(|err| PyValueError::new_err(format!("invalid config: {err}")))?;
        self.inner.update_config(config);
        Ok(())
    }

    /// Connect again without waiting. Sends `reconnect_after` with no delay, and `link_dead` first
    /// when a link is still open.
    fn reconnect_now(&mut self) {
        self.inner.reconnect_now();
    }

    /// Ask the server for a sign of life now, and send `link_dead` within seconds if none comes.
    /// Call it when the app resumes or the network changes.
    #[pyo3(text_signature = "(monotonic_ms, unix_ms)")]
    fn check_link(&mut self, monotonic_ms: u64, unix_ms: u64) {
        self.inner.check_link(Now {
            monotonic_ms,
            unix_ms,
        });
    }

    /// Advance the clock. `monotonic_ms` drives every deadline; `unix_ms` only stamps a message
    /// the server did not stamp itself with `server-time`.
    #[pyo3(text_signature = "(monotonic_ms, unix_ms)")]
    fn tick(&mut self, py: Python<'_>, monotonic_ms: u64, unix_ms: u64) {
        let inner = &mut self.inner;
        py.detach(move || {
            inner.tick(Now {
                monotonic_ms,
                unix_ms,
            });
        });
    }

    /// When [`Self::tick`] next has something to do, as a monotonic instant, or `None` when
    /// nothing is scheduled. A host can set one timer for exactly this instant instead of polling
    /// on an interval.
    fn poll_timeout(&self) -> Option<u64> {
        self.inner.poll_timeout()
    }

    /// Do something on this connection. `command` is JSON text with the same shape as
    /// `obby_client::Command`.
    #[pyo3(text_signature = "(command)")]
    fn command(&mut self, command: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = command.py();
        let command = python_to_json(command)?;
        let command = convert::command_from_json(&command)
            .map_err(|err| PyValueError::new_err(format!("invalid command: {err}")))?;
        let inner = &mut self.inner;
        py.detach(move || inner.command(command));
        Ok(())
    }

    /// Join a channel.
    ///
    /// ```python
    /// client.join("#obby")
    /// client.join("#staff", key="hunter2")
    /// ```
    #[pyo3(signature = (channel, key=None))]
    fn join(&mut self, channel: String, key: Option<String>) {
        self.inner.command(Command::Join { channel, key });
    }

    /// Leave a channel.
    #[pyo3(signature = (channel, reason=None))]
    fn part(&mut self, channel: String, reason: Option<String>) {
        self.inner.command(Command::Part { channel, reason });
    }

    /// Say something to a channel or a person.
    ///
    /// ```python
    /// client.send_message("#obby", "hello there")
    /// client.send_message("alice", "a private word")
    /// ```
    fn send_message(&mut self, target: String, text: String) {
        self.inner.command(Command::SendMessage { target, text });
    }

    /// Say something under an id of the host's own, and hear how it ended.
    ///
    /// It ends in exactly one `send_confirmed` or `send_failed` event with that id, whatever the
    /// server supports and even when the connection drops. `options` holds any of `kind`,
    /// `reply_to`, `context` and `tags`.
    ///
    /// ```python
    /// client.send(1, "#obby", "agreed", {"reply_to": message["msgid"]})
    /// ```
    #[pyo3(signature = (id, target, text, options=None))]
    fn send(
        &mut self,
        id: u64,
        target: String,
        text: String,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let options = match options {
            Some(options) => convert::send_options_from_json(&python_to_json(options)?)
                .map_err(|err| PyValueError::new_err(format!("invalid options: {err}")))?,
            None => SendOptions::default(),
        };
        self.inner.send(id, target, text, options);
        Ok(())
    }

    /// Send a notice, which by convention must never be auto-replied to.
    fn send_notice(&mut self, target: String, text: String) {
        self.inner.command(Command::SendNotice { target, text });
    }

    /// Send a `CTCP ACTION`, the third-person form.
    fn send_action(&mut self, target: String, text: String) {
        self.inner.command(Command::SendAction { target, text });
    }

    /// Change our nick.
    fn set_nick(&mut self, nick: String) {
        self.inner.command(Command::SetNick { nick });
    }

    /// Set or clear a channel topic.
    #[pyo3(signature = (channel, topic=None))]
    fn set_topic(&mut self, channel: String, topic: Option<String>) {
        self.inner.command(Command::SetTopic { channel, topic });
    }

    /// Mark ourselves away, or come back.
    #[pyo3(signature = (message=None))]
    fn set_away(&mut self, message: Option<String>) {
        self.inner.command(Command::SetAway { message });
    }

    /// Say we are typing, so others can show it. `state` is one of `"active"`, `"paused"`,
    /// `"done"`.
    fn set_typing(&mut self, target: String, state: &str) -> PyResult<()> {
        let state = match state {
            "active" => Typing::Active,
            "paused" => Typing::Paused,
            "done" => Typing::Done,
            other => {
                return Err(PyValueError::new_err(format!(
                    "invalid typing state: {other:?}, expected active, paused or done"
                )));
            }
        };
        self.inner.command(Command::SetTyping { target, state });
        Ok(())
    }

    /// React to a message with an emoji.
    fn add_reaction(&mut self, target: String, msgid: String, emoji: String) {
        self.inner.command(Command::AddReaction {
            target,
            msgid,
            emoji,
        });
    }

    /// Take a reaction back.
    fn remove_reaction(&mut self, target: String, msgid: String, emoji: String) {
        self.inner.command(Command::RemoveReaction {
            target,
            msgid,
            emoji,
        });
    }

    /// Ask the server to delete a message.
    #[pyo3(signature = (target, msgid, reason=None))]
    fn redact_message(&mut self, target: String, msgid: String, reason: Option<String>) {
        self.inner.command(Command::RedactMessage {
            target,
            msgid,
            reason,
        });
    }

    /// Tell the server how far we have read, in milliseconds since the Unix epoch.
    fn mark_read(&mut self, target: String, at_ms: u64) {
        self.inner.command(Command::MarkRead { target, at_ms });
    }

    /// Ask for older messages than the ones we hold. With no `before_msgid`, this asks for the
    /// most recent, which is what a fresh window wants.
    #[pyo3(signature = (target, before_msgid=None, limit=50))]
    fn fetch_history(&mut self, target: String, before_msgid: Option<String>, limit: u16) {
        self.inner.command(Command::FetchHistory {
            target,
            before_msgid,
            limit,
        });
    }

    /// Set one of our own metadata keys, or clear it.
    #[pyo3(signature = (key, value=None))]
    fn set_metadata(&mut self, key: String, value: Option<String>) {
        self.inner.command(Command::SetMetadata { key, value });
    }

    /// Ask to be told when these metadata keys change on anyone we can see.
    fn subscribe_metadata(&mut self, keys: Vec<String>) {
        self.inner.command(Command::SubscribeMetadata { keys });
    }

    /// Ask the server everything it will say about someone. The record lands in the model under
    /// the folded nick and arrives as one `whois_received` change when the reply finishes.
    fn whois(&mut self, nick: String) {
        self.inner.command(Command::Whois { nick });
    }

    /// Rename a channel, keeping everyone in it and everything said in it.
    #[pyo3(signature = (channel, new_name, reason=None))]
    fn rename_channel(&mut self, channel: String, new_name: String, reason: Option<String>) {
        self.inner.command(Command::RenameChannel {
            channel,
            new_name,
            reason,
        });
    }

    /// Make an invitation link to a channel, or to the network when no channel is named.
    #[pyo3(signature = (channel=None, description=None))]
    fn create_invite_link(&mut self, channel: Option<String>, description: Option<String>) {
        self.inner.command(Command::CreateInviteLink {
            channel,
            description,
        });
    }

    /// Ask for the invitation links we have made.
    fn list_invite_links(&mut self) {
        self.inner.command(Command::ListInviteLinks);
    }

    /// Withdraw an invitation link.
    fn delete_invite_link(&mut self, share_id: String) {
        self.inner.command(Command::DeleteInviteLink { share_id });
    }

    /// Redeem an invitation code. Only before registering, which is the point of it.
    fn redeem_invite_code(&mut self, code: String) {
        self.inner.command(Command::RedeemInviteCode { code });
    }

    /// Mint a bearer token for one of the network's services, such as its file host.
    fn generate_token(&mut self, service: String) {
        self.inner.command(Command::GenerateToken { service });
    }

    /// Ask the server to push to this address what we miss. The keys of the subscription are in
    /// base64url.
    fn register_push(&mut self, endpoint: String, p256dh: String, auth: String) {
        self.inner.command(Command::RegisterPush {
            endpoint,
            p256dh,
            auth,
        });
    }

    /// Ask the server to push nothing more to this address.
    fn unregister_push(&mut self, endpoint: String) {
        self.inner.command(Command::UnregisterPush { endpoint });
    }

    /// Watch these nicks, so the server says when they come and go.
    fn watch_nicks(&mut self, nicks: Vec<String>) {
        self.inner.command(Command::WatchNicks { nicks });
    }

    /// Stop watching these nicks.
    fn unwatch_nicks(&mut self, nicks: Vec<String>) {
        self.inner.command(Command::UnwatchNicks { nicks });
    }

    /// Send a voice signalling frame. A `join` starts a call and a `leave` ends it. The frame is
    /// the host's to build: everything in it comes from the media stack the core deliberately knows
    /// nothing about.
    fn send_voice_signal(&mut self, channel: String, signal: &Bound<'_, PyAny>) -> PyResult<()> {
        let signal = convert::signal_from_json(&python_to_json(signal)?)
            .map_err(|err| PyValueError::new_err(format!("invalid voice signal: {err}")))?;
        self.inner
            .command(Command::SendVoiceSignal { channel, signal });
        Ok(())
    }

    /// Answer what a login asked for, such as a one-time code.
    fn answer_login(&mut self, answer: &Bound<'_, PyAny>) -> PyResult<()> {
        let answer = convert::login_answer_from_json(&python_to_json(answer)?)
            .map_err(|err| PyValueError::new_err(format!("invalid login answer: {err}")))?;
        self.inner.command(Command::AnswerLogin { answer });
        Ok(())
    }

    /// Ask for a new offer once the call can take one, because our tracks changed.
    fn request_call_offer(&mut self, channel: String) {
        self.inner.command(Command::RequestCallOffer { channel });
    }

    /// The call we are in and everyone in it, or `None` when we are in none.
    fn call(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let json = serde_json::to_string(&self.inner.call())
            .map_err(|err| PyValueError::new_err(format!("could not encode the call: {err}")))?;
        json_to_python(py, &json)
    }

    /// Register an account, named after our nick when `account` is missing.
    #[pyo3(signature = (password, account=None, email=None))]
    fn register(&mut self, password: String, account: Option<String>, email: Option<String>) {
        self.inner.command(Command::Register {
            account,
            email,
            password: password.into(),
        });
    }

    /// Give the server the code it sent for a new account.
    fn verify(&mut self, account: String, code: String) {
        self.inner.command(Command::Verify {
            account,
            code: code.into(),
        });
    }

    /// Ask the server to send a recovery code to the account's address.
    fn request_recovery(&mut self, account: String) {
        self.inner.command(Command::RequestRecovery { account });
    }

    /// Give the server the recovery code, after which `set_password` works.
    fn confirm_recovery(&mut self, account: String, code: String) {
        self.inner.command(Command::ConfirmRecovery {
            account,
            code: code.into(),
        });
    }

    /// Change the password of the account we are logged in to, or have just recovered.
    fn set_password(&mut self, password: String) {
        self.inner.command(Command::SetPassword {
            password: password.into(),
        });
    }

    /// Look at or change the account's second factors, with a dict or JSON text.
    fn manage_two_factor(&mut self, request: &Bound<'_, PyAny>) -> PyResult<()> {
        let request = convert::two_factor_request_from_json(&python_to_json(request)?)
            .map_err(|err| PyValueError::new_err(format!("invalid two-factor request: {err}")))?;
        self.inner.command(Command::ManageTwoFactor { request });
        Ok(())
    }

    /// Choose whether the server keeps us online while no client is connected: `on`, `off` or
    /// `server_default`.
    fn set_persistence(&mut self, setting: &str) -> PyResult<()> {
        let setting = convert::persistence_from_text(setting)
            .map_err(|err| PyValueError::new_err(format!("invalid setting: {err}")))?;
        self.inner.command(Command::SetPersistence { setting });
        Ok(())
    }

    /// Look at or change the networks of a bouncer, with a dict or JSON text.
    fn manage_bouncer(&mut self, request: &Bound<'_, PyAny>) -> PyResult<()> {
        let request = convert::bouncer_request_from_json(&python_to_json(request)?)
            .map_err(|err| PyValueError::new_err(format!("invalid bouncer request: {err}")))?;
        self.inner.command(Command::ManageBouncer { request });
        Ok(())
    }

    /// Leave the network.
    #[pyo3(signature = (reason=None))]
    fn quit(&mut self, reason: Option<String>) {
        self.inner.command(Command::Quit { reason });
    }

    /// Send a line we do not model. The escape hatch, so a host is never stuck waiting for us.
    fn send_raw_line(&mut self, line: String) {
        self.inner.command(Command::SendRawLine { line });
    }

    /// Feed whatever the transport read. Partial lines are held until the rest arrives.
    #[pyo3(text_signature = "(data)")]
    fn handle_bytes(&mut self, py: Python<'_>, data: Vec<u8>) {
        let inner = &mut self.inner;
        py.detach(move || inner.handle_bytes(&data));
    }

    /// Bytes the host should write to the transport, or `None` when there are none.
    ///
    /// One chunk per call, unlike [`Self::poll_events`]: a chunk is already the smallest unit a
    /// socket writes, so there is nothing to gain from batching it.
    fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        self.inner.poll_transmit()
    }

    /// Every event the engine has queued since the last call, as a Python list.
    ///
    /// Draining a batch instead of one event per call is what keeps this binding cheap: a call
    /// across the GIL costs the same whether it carries one event or a hundred, so paying that
    /// cost once per drain rather than once per event is what actually saves work.
    ///
    /// An event's `type` names it, in `snake_case`, and the rest of the dict is that event's
    /// fields.
    ///
    /// ```python
    /// for event in client.poll_events():
    ///     if event["type"] == "registered":
    ///         print("registered as", event["nick"])
    ///     elif event["type"] == "model_changed":
    ///         print(event["change"])
    ///     elif event["type"] == "server_reply":
    ///         print(event["severity"], event["code"], event["text"])
    /// ```
    fn poll_events(&mut self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let inner = &mut self.inner;
        let json = py
            .detach(move || convert::events_to_json(&convert::drain_events(inner)))
            .map_err(|err| PyValueError::new_err(format!("could not encode events: {err}")))?;
        json_to_python(py, &json)
    }

    /// Everything the connection knows: channels, members, conversations and messages. For a host
    /// that only wants the model, not a diff of what changed.
    ///
    /// A call rather than a property, because it serialises the whole model, and an attribute
    /// would hide that cost from a caller reading two fields in a row.
    fn model(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.read(py, |inner| serde_json::to_string(inner.model()))
    }

    /// The connection itself: phase, nick, capabilities, server settings, bots and calls.
    fn state(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.read(py, |inner| serde_json::to_string(&inner.state()))
    }

    /// Every channel and private conversation, without members and messages.
    fn targets(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.read(py, |inner| serde_json::to_string(&inner.targets()))
    }

    /// Everyone in a channel we are in.
    fn members(&self, py: Python<'_>, channel: &str) -> PyResult<Py<PyAny>> {
        self.read(py, |inner| serde_json::to_string(&inner.members(channel)))
    }

    /// Up to `limit` messages, oldest first: the newest ones older than `before`, or the newest
    /// of all without it. `before` is the `(time_ms, seq)` of a message's `key`.
    ///
    /// ```python
    /// page = client.messages("#obby")
    /// key = page[0]["key"]
    /// older = client.messages("#obby", before=(key["time_ms"], key["seq"]))
    /// ```
    #[pyo3(signature = (target, before=None, limit=50))]
    fn messages(
        &self,
        py: Python<'_>,
        target: &str,
        before: Option<(u64, u64)>,
        limit: usize,
    ) -> PyResult<Py<PyAny>> {
        let before = before.map(|(time_ms, seq)| MessageKey { time_ms, seq });
        self.read(py, |inner| {
            serde_json::to_string(&inner.messages(target, before, limit))
        })
    }

    /// What we know about someone, or `None` when we know nothing.
    fn person(&self, py: Python<'_>, nick: &str) -> PyResult<Py<PyAny>> {
        self.read(py, |inner| serde_json::to_string(&inner.person(nick)))
    }

    /// A message you stored, with the `edit` of a `message_edited` change applied to it.
    ///
    /// `casemapping` is the server's `CASEMAPPING` token, which decides which reactions are by the
    /// same person.
    #[staticmethod]
    #[pyo3(signature = (message, edit, casemapping=""))]
    fn edited(
        message: &Bound<'_, PyAny>,
        edit: &Bound<'_, PyAny>,
        casemapping: &str,
    ) -> PyResult<Py<PyAny>> {
        let edited = convert::edited_json(
            &python_to_json(message)?,
            &python_to_json(edit)?,
            casemapping,
        )
        .map_err(|err| PyValueError::new_err(format!("invalid message or edit: {err}")))?;
        json_to_python(message.py(), &edited)
    }

    /// Fold a nick or a channel name the way the server does, so two spellings of one name compare
    /// equal. `casemapping` is the server's `CASEMAPPING` token.
    #[staticmethod]
    #[pyo3(signature = (name, casemapping=""))]
    fn fold(name: &str, casemapping: &str) -> String {
        Casemapping::parse(casemapping).fold(name).into_string()
    }
}

impl Client {
    /// Encode one part of the engine without the GIL, and build the Python value from it.
    fn read(
        &self,
        py: Python<'_>,
        encode: impl FnOnce(&CoreClient) -> serde_json::Result<String> + Send,
    ) -> PyResult<Py<PyAny>> {
        let inner = &self.inner;
        let json = py
            .detach(move || encode(inner))
            .map_err(|err| PyValueError::new_err(format!("could not encode the reply: {err}")))?;
        json_to_python(py, &json)
    }
}

/// Parse JSON text into a native Python object, through the standard library's own decoder.
///
/// Going through `json.loads` here keeps this file free of a hand-written `serde_json::Value` to
/// `PyObject` walker: CPython's decoder already exists, is implemented in C, and agrees with
/// `serde_json` on what JSON is.
fn json_to_python(py: Python<'_>, json: &str) -> PyResult<Py<PyAny>> {
    PyModule::import(py, "json")?
        .call_method1("loads", (json,))
        .map(Bound::unbind)
}

/// Turn a Python value into JSON text.
///
/// A string is taken as JSON already, so a caller may pass either a dict or the encoded form.
/// Anything else goes through `json.dumps`, for the same reason the decoder does: CPython's is in C
/// and already agrees with `serde_json` on what JSON is.
fn python_to_json(value: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Ok(text) = value.extract::<String>() {
        return Ok(text);
    }
    PyModule::import(value.py(), "json")?
        .call_method1("dumps", (value,))?
        .extract()
}

/// The extension module Python imports as `obby_client`.
#[pymodule]
fn obby_client(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Client>()?;
    Ok(())
}
