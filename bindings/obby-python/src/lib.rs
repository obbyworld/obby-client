//! Python bindings for `obby-client`, packaged with maturin.
//!
//! [`Client`] wraps [`obby_client::Client`] and mirrors its poll/drain shape: a command goes in,
//! every pending event comes out at once as a list, and bytes come out on their own.
//!
//! Values cross as JSON text, through the standard library's `json` on the Python side. It is
//! written in C, it agrees with `serde_json` on what JSON is, and it saves us a walk over arbitrary
//! Python objects that must never panic.

use ::obby_client::proto::Casemapping;
use ::obby_client::{Client as CoreClient, MessageKey, Now, SavedKeys, from_json};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};
use serde::de::DeserializeOwned;

/// One connection, wrapped for Python.
///
/// No method here can panic: a bad argument becomes a `ValueError` with a message, because a panic
/// that unwinds into CPython aborts the interpreter instead of raising an exception.
///
/// Call `handle_connected` when your socket opened and `handle_bytes` with what it read. After every
/// call, write out what `poll_transmit` returns until it returns `None`, read `poll_events`, and
/// call `tick` when the time of `poll_timeout` has come. Close the socket on a `link_dead` event,
/// call `handle_disconnected` whenever it closed, and connect again when a `reconnect_after` event
/// says so. The README has the whole program.
#[pyclass(module = "obby_client")]
pub struct Client {
    inner: CoreClient,
}

#[pymethods]
impl Client {
    /// Build an engine that has not connected yet. Only the `nick` in `config` is required.
    ///
    /// ```python
    /// client = Client({"nick": "mynick"})
    /// ```
    #[new]
    fn new(config: &Bound<'_, PyDict>) -> PyResult<Self> {
        Ok(Self {
            inner: CoreClient::new(from_python(config)?),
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
        let saved = from_python(saved);
        self.inner
            .load_keys(saved.unwrap_or_else(|_| SavedKeys::malformed()));
    }

    /// The number others compare to be sure they encrypt with us, or `None` before the first
    /// encrypted chat.
    fn safety_number(&self) -> Option<String> {
        self.inner.safety_number()
    }

    /// Encrypt a file with a key of its own. Returns a dict with the `key`, the `nonce` and the
    /// bytes to `upload`.
    fn encrypt_file<'py>(
        &mut self,
        py: Python<'py>,
        file: Vec<u8>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let inner = &mut self.inner;
        let sealed = py
            .detach(move || inner.encrypt_file(&file))
            .map_err(|err| PyValueError::new_err(format!("could not encrypt the file: {err:?}")))?;
        let file = PyDict::new(py);
        file.set_item("key", sealed.key.expose())?;
        file.set_item("nonce", sealed.nonce)?;
        file.set_item("upload", PyBytes::new(py, &sealed.upload))?;
        Ok(file)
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

    /// Replace the settings. They apply from the next connection on.
    fn update_config(&mut self, config: &Bound<'_, PyDict>) -> PyResult<()> {
        self.inner.update_config(from_python(config)?);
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
        let command = from_python(command)?;
        let inner = &mut self.inner;
        let now = Now {
            monotonic_ms,
            unix_ms,
        };
        py.detach(move || inner.send(command, now));
        Ok(())
    }

    /// Hand a new client the chats the host stored, before it connects, with the `at_ms` of the last
    /// `caught_up` event it got.
    fn restore(&mut self, saved: &Bound<'_, PyAny>, caught_up_ms: Option<u64>) -> PyResult<()> {
        self.inner.restore(from_python(saved)?, caught_up_ms);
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
            .detach(move || {
                let events: Vec<_> = std::iter::from_fn(|| inner.poll_event()).collect();
                serde_json::to_string(&events)
            })
            .map_err(|err| PyValueError::new_err(format!("could not encode events: {err}")))?;
        json_to_python(py, &json)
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
    /// of all without it. `before` is the `key` of a message.
    ///
    /// ```python
    /// page = client.messages("#obby")
    /// older = client.messages("#obby", before=page[0]["key"])
    /// ```
    #[pyo3(signature = (target, before=None, limit=50))]
    fn messages(
        &self,
        py: Python<'_>,
        target: &str,
        before: Option<&Bound<'_, PyDict>>,
        limit: usize,
    ) -> PyResult<Py<PyAny>> {
        let before: Option<MessageKey> = before.map(|key| from_python(key)).transpose()?;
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

    /// Who somebody is in a channel, and what we may do with them there, or `None` when they are not
    /// there.
    ///
    /// It changes with their ranks and ours, so read it again after `member_changed`, `members_reset`,
    /// `our_modes_changed` and `isupport_token`.
    fn member(&self, py: Python<'_>, channel: &str, nick: &str) -> PyResult<Py<PyAny>> {
        self.read(py, |inner| {
            serde_json::to_string(&inner.member(channel, nick))
        })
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
        let edited = CoreClient::edited(
            from_python(message)?,
            &from_python(edit)?,
            Casemapping::parse(casemapping),
        );
        json_to_python(
            message.py(),
            &serde_json::to_string(&edited).unwrap_or_default(),
        )
    }

    /// Fold a nick or a channel name the way the server does, so two spellings of one name compare
    /// equal. `casemapping` is the server's `CASEMAPPING` token.
    #[staticmethod]
    #[pyo3(signature = (name, casemapping=""))]
    fn fold(name: &str, casemapping: &str) -> String {
        Casemapping::parse(casemapping).fold(name).into_string()
    }

    /// Whether a text has this word standing alone, whatever the case, which is how we find the nick of
    /// the user and the words of `set_highlights`. `casemapping` is the server's `CASEMAPPING` token.
    #[staticmethod]
    #[pyo3(signature = (text, word, casemapping=""))]
    fn mentions(text: &str, word: &str, casemapping: &str) -> bool {
        CoreClient::mentions(text, word, Casemapping::parse(casemapping))
    }

    /// Whether a mask of `set_ignored` is about this person. Without a username or a host, only a mask
    /// that takes any matches. `casemapping` is the server's `CASEMAPPING` token.
    #[staticmethod]
    #[pyo3(signature = (mask, nick, username=None, host=None, casemapping=""))]
    fn matches_mask(
        mask: &str,
        nick: &str,
        username: Option<&str>,
        host: Option<&str>,
        casemapping: &str,
    ) -> bool {
        CoreClient::matches_mask(mask, nick, username, host, Casemapping::parse(casemapping))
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

fn json_to_python(py: Python<'_>, json: &str) -> PyResult<Py<PyAny>> {
    PyModule::import(py, "json")?
        .call_method1("loads", (json,))
        .map(Bound::unbind)
}

/// Read a Python value as one of the engine's types. The error names the field and leaves out its
/// value.
fn from_python<T: DeserializeOwned>(value: &Bound<'_, PyAny>) -> PyResult<T> {
    let json: String = PyModule::import(value.py(), "json")?
        .call_method1("dumps", (value,))?
        .extract()?;
    from_json(&json).map_err(|why| PyValueError::new_err(why.to_string()))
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
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
