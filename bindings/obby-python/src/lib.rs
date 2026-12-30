//! Python bindings for `obby-client`, packaged with maturin.
//!
//! [`Client`] wraps [`obby_client::Client`] and mirrors its poll/drain shape, the same one
//! `bindings/obby-wasm` binds into JavaScript: a command goes in, every pending event comes out at
//! once as a batch, and bytes come out separately from events, matching `poll_transmit` versus
//! `poll_event` in the wrapped API.
//!
//! `pythonize` is not part of this build. We turn a command and the config into JSON text with the
//! standard library's `json.dumps`: without `pythonize`, the only other way to turn an arbitrary
//! Python object into a `serde_json::Value` is a hand-written recursive walk of it, which is exactly
//! the class of code `pythonize` exists to replace, and which is expensive to get right under the
//! "never panic" rule (nested containers, non-string keys, an int that does not fit an `i64`). A
//! JSON string sidesteps all of that: `serde_json::from_str` either parses or turns into a
//! `ValueError`, and it is also what lets the parser be exercised by `cargo test` with no
//! interpreter attached.
//!
//! Events and the model cross the other direction, from an owned Rust value out to Python, where
//! the natural shape is a real `dict`/`list` rather than a string the caller has to parse again.
//! The standard library's `json.loads` builds that from the JSON text `serde_json` already
//! produces, which is far less code than a hand-written `serde_json::Value` to `PyObject` walker
//! and just as correct.

use ::obby_client::proto::Casemapping;
use ::obby_client::{Client as CoreClient, Config, MessageKey, Now};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyType};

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
///
/// def now():
///     return int(time.monotonic() * 1000), int(time.time() * 1000)
///
/// client = Client("mynick")
/// client.handle_connected(False, *now())
///
/// while True:
///     while (out := client.poll_transmit()) is not None:
///         sock.sendall(out)
///
///     client.handle_bytes(sock.recv(4096), *now())
///     client.tick(*now())
///
///     for event in client.poll_events():
///         if event["type"] == "registered":
///             client.send({"type": "join", "channel": "#obby", "key": None}, *now())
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
    /// in the shape `obby_client::Credentials` serialises to: a `mechanism` of `"password"`,
    /// `"external"` or `"scram"`, alongside that mechanism's own fields.
    ///
    /// ```python
    /// client = Client("mynick", retention=200)
    /// client = Client("mynick", sasl={"mechanism": "password", "username": "me", "password": "pw"})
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
            let sasl = convert::credentials_from_json(&python_to_json(sasl)?).map_err(|_| {
                PyValueError::new_err("sasl does not match the type SaslCredentials")
            })?;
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
            .map_err(|_| PyValueError::new_err("config does not match the type Config"))?;
        Ok(Self {
            inner: CoreClient::new(config),
        })
    }

    /// Give the engine 32 bytes from `os.urandom`, before every connection. A login with SCRAM
    /// needs them.
    fn seed_random(&mut self, seed: [u8; 32]) {
        self.inner.seed_random(seed);
    }

    /// Load the encryption keys the last run stored, before connecting.
    ///
    /// `saved` is what the last `keys_changed` event carried, or
    /// `{"version": 1, "identity": None, "peers": []}` on a first run. Anything unreadable is
    /// reported as `keys_rejected`, and nothing private is sent until the user decides.
    fn load_keys(&mut self, saved: &Bound<'_, PyAny>) {
        // a value json cannot write reads as damaged keys, the same as text that is no JSON
        let json = python_to_json(saved).unwrap_or_default();
        self.inner.load_keys(convert::saved_keys_from_json(&json));
    }

    /// The number others compare to be sure they encrypt with us, or `None` before the first
    /// encrypted chat.
    fn safety_number(&self) -> Option<String> {
        self.inner.safety_number()
    }

    /// Encrypt a file with a key of its own. Returns the key, the nonce and the bytes to upload.
    fn encrypt_file(
        &mut self,
        py: Python<'_>,
        file: Vec<u8>,
    ) -> PyResult<(String, String, Py<PyBytes>)> {
        let inner = &mut self.inner;
        let sealed = py
            .detach(move || inner.encrypt_file(&file))
            .map_err(|err| PyValueError::new_err(format!("could not encrypt the file: {err:?}")))?;
        let upload = PyBytes::new(py, &sealed.upload).unbind();
        Ok((sealed.key.expose().to_owned(), sealed.nonce, upload))
    }

    /// Tell the engine the transport is up. `secure` is true when it is encrypted to a server whose
    /// certificate was checked.
    ///
    /// Every input takes two times, because the engine has no clock: `monotonic_ms` drives every
    /// deadline, and `unix_ms` stamps a message the server did not stamp itself.
    #[pyo3(text_signature = "(secure, monotonic_ms, unix_ms)")]
    fn handle_connected(&mut self, py: Python<'_>, secure: bool, monotonic_ms: u64, unix_ms: u64) {
        let inner = &mut self.inner;
        let now = Now {
            monotonic_ms,
            unix_ms,
        };
        py.detach(move || inner.handle_connected(secure, now));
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
            .map_err(|_| PyValueError::new_err("config does not match the type Config"))?;
        self.inner.update_config(config);
        Ok(())
    }

    /// Connect again without waiting. Sends `reconnect_after` with no delay, and `link_dead` first
    /// when a link is still open.
    fn reconnect_now(&mut self) {
        self.inner.reconnect_now();
    }

    /// Ask the server for a sign of life now, and send `link_dead` within seconds if none comes.
    /// While a retry waits, ask for it now. Call it when the app resumes or the network changes.
    #[pyo3(text_signature = "(monotonic_ms, unix_ms)")]
    fn check_link(&mut self, monotonic_ms: u64, unix_ms: u64) {
        self.inner.check_link(Now {
            monotonic_ms,
            unix_ms,
        });
    }

    /// Do whatever has fallen due. Call it when [`Self::poll_timeout`] says so. After the machine
    /// slept, read what the socket holds first, or call [`Self::check_link`].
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

    /// Do something on this connection. `command` has the shape of the type `Command`.
    ///
    /// A message ends in exactly one `send_confirmed` or `send_failed` event with its `id`.
    ///
    /// ```python
    /// hello = {"type": "send", "id": 1, "target": "#obby", "text": "hello"}
    /// client.send(hello, monotonic_ms, unix_ms)
    /// ```
    #[pyo3(text_signature = "(command, monotonic_ms, unix_ms)")]
    fn send(
        &mut self,
        command: &Bound<'_, PyDict>,
        monotonic_ms: u64,
        unix_ms: u64,
    ) -> PyResult<()> {
        let py = command.py();
        let command = convert::command_from_json(&python_to_json(command)?)
            .map_err(|_| PyValueError::new_err("command does not match the type Command"))?;
        let inner = &mut self.inner;
        let now = Now {
            monotonic_ms,
            unix_ms,
        };
        py.detach(move || inner.command(command, now));
        Ok(())
    }

    /// Hand a new client the chats the host stored, before it connects.
    fn restore(&mut self, saved: &Bound<'_, PyAny>) -> PyResult<()> {
        let saved = convert::saved_from_json(&python_to_json(saved)?)
            .map_err(|err| PyValueError::new_err(format!("invalid saved chats: {err}")))?;
        self.inner.restore(saved);
        Ok(())
    }

    /// Feed whatever the transport read. Partial lines are held until the rest arrives.
    #[pyo3(text_signature = "(data, monotonic_ms, unix_ms)")]
    fn handle_bytes(&mut self, py: Python<'_>, data: Vec<u8>, monotonic_ms: u64, unix_ms: u64) {
        let inner = &mut self.inner;
        let now = Now {
            monotonic_ms,
            unix_ms,
        };
        py.detach(move || inner.handle_bytes(&data, now));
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

    /// Whether you may store what the user writes to this target. False when it is encrypted or
    /// withheld, for services such as `NickServ`, and for a target that no message can go to.
    ///
    /// Ask for each message. Before `load_keys` only channels allow it.
    fn may_keep(&self, target: &str) -> bool {
        self.inner.may_keep(target)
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

/// Open the bytes of an encrypted file after downloading them, with the key and nonce its message
/// carried. Raises `ValueError` when the key is wrong or a single byte changed.
#[pyfunction]
fn decrypt_file(
    py: Python<'_>,
    download: Vec<u8>,
    key: String,
    nonce: String,
) -> PyResult<Bound<'_, PyBytes>> {
    py.detach(move || ::obby_client::decrypt_file(&download, &key, &nonce))
        .map(|file| PyBytes::new(py, &file))
        .map_err(|err| PyValueError::new_err(format!("could not open the file: {err:?}")))
}

/// The extension module Python imports as `obby_client`.
#[pymodule]
fn obby_client(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Client>()?;
    m.add_function(wrap_pyfunction!(decrypt_file, m)?)?;
    Ok(())
}
