//! The C ABI for obby-client.
//!
//! # Thread safety
//!
//! A handle is not synchronised. Every function here takes exclusive use of it for the duration of
//! the call, so a caller must never use one handle from two threads at once, even for two calls
//! that only read. Doing so is undefined behaviour rather than a race that merely produces a wrong
//! answer, because two exclusive references to the same engine exist at the same moment.
//!
//! Handles are independent of each other. A caller wanting several connections in parallel gives
//! each thread its own handle; a caller wanting one connection shared between threads puts its own
//! lock around the handle, because this library has no way to.
//!
//! One opaque handle, [`ObbyClient`], created by [`obby_client_new`] and destroyed by
//! [`obby_client_free`]. Everything else mirrors the inputs and outputs of
//! [`obby_client::Client`]: bytes and time go in, bytes and events come out.
//!
//! Values cross as JSON, in the shape every binding shares: a [`Config`] and a [`Command`] go in,
//! events and the reads come out. So a new command or event needs no new function here.
//!
//! This crate is the one place `unsafe` lives in the workspace. Every function that takes a raw
//! pointer documents exactly what the caller must guarantee, and none of them panics: a null
//! pointer, a bad length, invalid UTF-8 or malformed JSON all return an error code or a null result
//! instead.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char};
use std::ptr;
use std::sync::OnceLock;

use obby_client::proto::Casemapping;
use obby_client::{Client, Command, Config, MessageKey, Now, SavedTarget, from_json};

#[cfg(feature = "e2ee")]
mod encryption;

/// One connection's engine state.
///
/// Created by [`obby_client_new`] and destroyed by [`obby_client_free`]. The caller only ever holds
/// a pointer to one; every operation on it goes through a function in this crate.
pub struct ObbyClient(Client);

/// An owned byte buffer handed out by [`obby_client_poll_transmit`].
///
/// Freed with [`obby_client_free_bytes`], the only legal way to release it. An empty buffer is
/// always the zeroed value: a null `ptr` and a zero `len`, which is safe to free as a no-op.
#[repr(C)]
pub struct ObbyBytes {
    /// The first byte, or null when `len` is zero.
    pub ptr: *mut u8,
    /// How many bytes `ptr` points to.
    pub len: usize,
}

impl ObbyBytes {
    const fn empty() -> Self {
        Self {
            ptr: ptr::null_mut(),
            len: 0,
        }
    }
}

/// Borrow the engine behind a handle, treating null as absent.
///
/// The reference is exclusive and its lifetime is unconstrained, which is why concurrent calls on
/// one handle are undefined behaviour, and why every exported function documents the rule.
///
/// # Safety
/// `client` must be null or a pointer returned by [`obby_client_new`] that has not since been passed
/// to [`obby_client_free`], and not in use on another thread.
unsafe fn as_client<'a>(client: *mut ObbyClient) -> Option<&'a mut Client> {
    if client.is_null() {
        return None;
    }
    Some(unsafe { &mut (*client).0 })
}

/// Read a NUL-terminated C string as UTF-8, treating null and invalid UTF-8 as absent.
///
/// # Safety
/// `ptr` must be null or point to a NUL-terminated byte sequence valid for reads for the duration
/// of the borrow.
unsafe fn str_from_ptr<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

thread_local! {
    static LAST_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Read JSON from the caller, and keep the reason when it does not read.
fn read<T: serde::de::DeserializeOwned>(json: &str) -> Option<T> {
    from_json(json)
        .map_err(|why| LAST_ERROR.set(Some(why.to_string())))
        .ok()
}

/// Why the last JSON that this thread handed over did not read, or null when all of it did. It names
/// the field and leaves out its value. Freed with [`obby_client_free_string`].
#[unsafe(no_mangle)]
pub extern "C" fn obby_client_last_error() -> *mut c_char {
    LAST_ERROR.take().map_or(ptr::null_mut(), string_out)
}

/// Build a byte buffer for the caller, freed with [`obby_client_free_bytes`].
///
/// Boxing the slice first guarantees the allocation's capacity equals its length, which is what
/// lets the free side reconstruct it from just a pointer and a length.
fn bytes_out(data: Vec<u8>) -> ObbyBytes {
    if data.is_empty() {
        return ObbyBytes::empty();
    }
    let boxed = data.into_boxed_slice();
    let len = boxed.len();
    let ptr = Box::into_raw(boxed).cast::<u8>();
    ObbyBytes { ptr, len }
}

/// Build a NUL-terminated string for the caller, freed with [`obby_client_free_string`].
///
/// Null stands for "could not be produced" rather than panicking; the only way this can happen here
/// is a value that embeds a raw NUL byte, which valid JSON output never does.
fn string_out(s: String) -> *mut c_char {
    CString::new(s).map_or(ptr::null_mut(), CString::into_raw)
}

/// Create a client from its settings, as JSON such as `{"nick":"mynick"}`. Only the nick is
/// required, and `Config` in the type definitions has the rest.
///
/// Returns null when `config_json` is null, is not valid UTF-8, or does not parse as a `Config`.
///
/// # Safety
/// `config_json` must be null or point to a NUL-terminated, valid UTF-8 C string, valid for reads
/// for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_new(config_json: *const c_char) -> *mut ObbyClient {
    let Some(json) = (unsafe { str_from_ptr(config_json) }) else {
        return ptr::null_mut();
    };
    let Some(config) = read::<Config>(json) else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(ObbyClient(Client::new(config))))
}

/// Destroy a client created by [`obby_client_new`].
///
/// # Safety
/// `client` must be null or a pointer returned by [`obby_client_new`] that has not already been
/// freed. It must not be used again after this call.
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_free(client: *mut ObbyClient) {
    if client.is_null() {
        return;
    }
    drop(unsafe { Box::from_raw(client) });
}

/// Tell the engine the transport is up. `secure` is true when it is encrypted to a server whose
/// certificate was checked.
///
/// Every input takes two times, because the engine has no clock: `monotonic_ms` drives every
/// deadline, and `unix_ms` stamps a message the server did not stamp itself.
///
/// # Safety
/// `client` must be null or a valid, non-freed pointer from [`obby_client_new`].
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_handle_connected(
    client: *mut ObbyClient,
    secure: bool,
    monotonic_ms: u64,
    unix_ms: u64,
) {
    if let Some(client) = unsafe { as_client(client) } {
        client.handle_connected(
            secure,
            Now {
                monotonic_ms,
                unix_ms,
            },
        );
    }
}

/// Give the engine 32 bytes from the platform's secure generator, before every connection. A login
/// with SCRAM needs them.
///
/// Returns false when `client` or `seed` is null, or when `len` is not 32.
///
/// # Safety
/// `client` must be null or valid. `seed` must be null or point to `len` readable bytes.
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_seed_random(
    client: *mut ObbyClient,
    seed: *const u8,
    len: usize,
) -> bool {
    let Some(client) = (unsafe { as_client(client) }) else {
        return false;
    };
    if seed.is_null() || len != 32 {
        return false;
    }
    client.seed_random(unsafe { *seed.cast::<[u8; 32]>() });
    true
}

/// Tell the engine its transport died, or never opened. The chats stay, and a `reconnect_after` event
/// says when to connect again.
///
/// # Safety
/// `client` must be null or a valid, non-freed pointer from [`obby_client_new`].
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_handle_disconnected(client: *mut ObbyClient) {
    if let Some(client) = unsafe { as_client(client) } {
        client.handle_disconnected();
    }
}

/// Replace the settings, from a JSON-encoded [`Config`]. They apply from the next connection on.
///
/// Returns `false` when a pointer is null or the text does not parse as a `Config`.
///
/// # Safety
/// `client` must be null or valid. `config_json` must be null or point to a NUL-terminated, valid
/// UTF-8 C string, valid for reads for the duration of this call.
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_update_config(
    client: *mut ObbyClient,
    config_json: *const c_char,
) -> bool {
    let (Some(client), Some(json)) = (unsafe { (as_client(client), str_from_ptr(config_json)) })
    else {
        return false;
    };
    let Some(config) = read::<Config>(json) else {
        return false;
    };
    client.update_config(config);
    true
}

/// Connect again without waiting. Sends `reconnect_after` with no delay, and `link_dead` first when a
/// link is still open.
///
/// # Safety
/// `client` must be null or a valid, non-freed pointer from [`obby_client_new`].
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_reconnect_now(client: *mut ObbyClient) {
    if let Some(client) = unsafe { as_client(client) } {
        client.reconnect_now();
    }
}

/// Ask the server for a sign of life now, and send `link_dead` within seconds if none comes. While a
/// retry waits, ask for it now. Call it when the app resumes or the network changes.
///
/// # Safety
/// `client` must be null or a valid, non-freed pointer from [`obby_client_new`].
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_check_link(
    client: *mut ObbyClient,
    monotonic_ms: u64,
    unix_ms: u64,
) {
    if let Some(client) = unsafe { as_client(client) } {
        client.check_link(Now {
            monotonic_ms,
            unix_ms,
        });
    }
}

/// Feed bytes read from the transport.
///
/// A null `data` is only valid when `len` is zero; any other null-with-nonzero-length call is
/// treated as if nothing were fed, rather than read out of bounds.
///
/// # Safety
/// `client` must be null or valid. When `len` is greater than zero, `data` must point to at least
/// `len` readable bytes, valid for the duration of this call.
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_handle_bytes(
    client: *mut ObbyClient,
    data: *const u8,
    len: usize,
    monotonic_ms: u64,
    unix_ms: u64,
) {
    let Some(client) = (unsafe { as_client(client) }) else {
        return;
    };
    let now = Now {
        monotonic_ms,
        unix_ms,
    };
    if len == 0 {
        client.handle_bytes(&[], now);
        return;
    }
    if data.is_null() {
        return;
    }
    client.handle_bytes(unsafe { std::slice::from_raw_parts(data, len) }, now);
}

/// Take the next bytes to write to the transport, or the empty [`ObbyBytes`] when there are none.
///
/// Call it until it is empty, after every other call.
///
/// # Safety
/// `client` must be null or a valid, non-freed pointer from [`obby_client_new`].
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_poll_transmit(client: *mut ObbyClient) -> ObbyBytes {
    unsafe { as_client(client) }
        .and_then(Client::poll_transmit)
        .map_or_else(ObbyBytes::empty, bytes_out)
}

/// Free a buffer returned by [`obby_client_poll_transmit`].
///
/// The only legal way to release one. Freeing the zeroed value (null `ptr`, zero `len`) is a no-op.
///
/// # Safety
/// `bytes` must be a value returned by [`obby_client_poll_transmit`] that has not already been
/// freed, or the zeroed value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_free_bytes(bytes: ObbyBytes) {
    if bytes.ptr.is_null() {
        return;
    }
    drop(unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(bytes.ptr, bytes.len)) });
}

/// Drain every pending event as one JSON array, `"[]"` when there are none.
///
/// Returns null only when `client` is null; a working client always produces valid JSON.
///
/// # Safety
/// `client` must be null or a valid, non-freed pointer from [`obby_client_new`].
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_poll_events_json(client: *mut ObbyClient) -> *mut c_char {
    let Some(client) = (unsafe { as_client(client) }) else {
        return ptr::null_mut();
    };
    let mut events = Vec::new();
    while let Some(event) = client.poll_event() {
        events.push(event);
    }
    json_out(serde_json::to_string(&events))
}

/// Free a string returned by [`obby_client_poll_events_json`] or any of the reads.
///
/// The only legal way to release one. Never pass the pointer returned by [`obby_client_version`]
/// here: that one is static and owned by the library, not by the caller.
///
/// # Safety
/// `s` must be null, or a pointer returned by [`obby_client_poll_events_json`] or one of the reads
/// that has not already been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_free_string(s: *mut c_char) {
    if s.is_null() {
        return;
    }
    drop(unsafe { CString::from_raw(s) });
}

/// Do whatever has fallen due. Call it when [`obby_client_poll_timeout`] says so. After the machine
/// slept, read what the socket holds first, or call [`obby_client_check_link`].
///
/// # Safety
/// `client` must be null or a valid, non-freed pointer from [`obby_client_new`].
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_tick(
    client: *mut ObbyClient,
    monotonic_ms: u64,
    unix_ms: u64,
) {
    if let Some(client) = unsafe { as_client(client) } {
        client.tick(Now {
            monotonic_ms,
            unix_ms,
        });
    }
}

/// When the engine next has something to do, if ever.
///
/// Returns `true` and writes the deadline to `*out_ms` when one is pending; returns `false`
/// otherwise, writing zero to `*out_ms` when it is non-null so the caller never reads uninitialised
/// memory either way.
///
/// # Safety
/// `client` must be null or valid. `out_ms` must be null or point to a writable `u64` valid for the
/// duration of this call.
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_poll_timeout(
    client: *mut ObbyClient,
    out_ms: *mut u64,
) -> bool {
    let timeout = unsafe { as_client(client) }.and_then(|client| client.poll_timeout());
    if let Some(out_ms) = unsafe { out_ms.as_mut() } {
        *out_ms = timeout.unwrap_or(0);
    }
    timeout.is_some()
}

/// Submit any command, as JSON such as `{"type":"join","channel":"#obby"}`.
///
/// A message has its options beside its text, as in
/// `{"type":"send","id":1,"target":"bob","text":"hi","encrypted_only":true}`, and one with a field
/// we do not have is refused.
///
/// Build it with a JSON writer when it holds text from a person, which can have a quote or a
/// backslash in it.
///
/// Returns `true` when it parsed and was submitted, `false` when `client` or `command_json` is
/// null, `command_json` is not valid UTF-8, or it does not parse as a `Command`.
///
/// # Safety
/// `client` must be null or valid. `command_json` must be null or point to a NUL-terminated, valid
/// UTF-8 C string, valid for reads for the duration of this call.
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_send(
    client: *mut ObbyClient,
    command_json: *const c_char,
    monotonic_ms: u64,
    unix_ms: u64,
) -> bool {
    let Some(client) = (unsafe { as_client(client) }) else {
        return false;
    };
    let Some(json) = (unsafe { str_from_ptr(command_json) }) else {
        return false;
    };
    let Some(command) = read::<Command>(json) else {
        return false;
    };
    client.send(
        command,
        Now {
            monotonic_ms,
            unix_ms,
        },
    );
    true
}

/// Hand a new client the chats the caller stored, before it connects.
///
/// `saved_json` is an array of `SavedTarget`. `caught_up_ms` is the `at_ms` of the last `caught_up`
/// event the caller got, or 0 when it never got one. Returns `false` when `client` or `saved_json` is null
/// or the JSON does not parse, and then nothing was restored.
///
/// # Safety
/// As [`obby_client_send`].
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_restore(
    client: *mut ObbyClient,
    saved_json: *const c_char,
    caught_up_ms: u64,
) -> bool {
    let Some(client) = (unsafe { as_client(client) }) else {
        return false;
    };
    let Some(json) = (unsafe { str_from_ptr(saved_json) }) else {
        return false;
    };
    let Some(saved) = read::<Vec<SavedTarget>>(json) else {
        return false;
    };
    client.restore(saved, (caught_up_ms > 0).then_some(caught_up_ms));
    true
}

/// Hand encoded JSON to the caller, freed with [`obby_client_free_string`].
fn json_out(json: serde_json::Result<String>) -> *mut c_char {
    json.map_or(ptr::null_mut(), string_out)
}

/// Where a message sits in its log: the `key` every message carries.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObbyMessageKey {
    /// Milliseconds since the epoch.
    pub time_ms: u64,
    /// Breaks a tie between messages of the same instant.
    pub seq: u64,
}

/// Read the connection itself as JSON: phase, nick, capabilities, server settings, bots and calls.
///
/// Returns null only when `client` is null. Freed with [`obby_client_free_string`].
///
/// # Safety
/// `client` must be null or a valid, non-freed pointer from [`obby_client_new`].
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_state_json(client: *mut ObbyClient) -> *mut c_char {
    unsafe { as_client(client) }.map_or(ptr::null_mut(), |client| {
        json_out(serde_json::to_string(&client.state()))
    })
}

/// Read every channel and private conversation as a JSON array, without members and messages.
///
/// Returns null only when `client` is null. Freed with [`obby_client_free_string`].
///
/// # Safety
/// As [`obby_client_state_json`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_targets_json(client: *mut ObbyClient) -> *mut c_char {
    unsafe { as_client(client) }.map_or(ptr::null_mut(), |client| {
        json_out(serde_json::to_string(&client.targets()))
    })
}

/// Read everyone in a channel as a JSON array, `"[]"` for a channel we are not in.
///
/// Returns null when `client` is null, or `channel` is null or not valid UTF-8. Freed with
/// [`obby_client_free_string`].
///
/// # Safety
/// As [`obby_client_send`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_members_json(
    client: *mut ObbyClient,
    channel: *const c_char,
) -> *mut c_char {
    let (Some(client), Some(channel)) = (unsafe { as_client(client) }, unsafe {
        str_from_ptr(channel)
    }) else {
        return ptr::null_mut();
    };
    json_out(serde_json::to_string(&client.members(channel)))
}

/// Read up to `limit` messages of a chat as a JSON array, oldest first.
///
/// They are the newest ones older than `before`, or the newest of all when `before` is null.
/// Returns null when `client` is null, or `target` is null or not valid UTF-8. Freed with
/// [`obby_client_free_string`].
///
/// # Safety
/// As [`obby_client_send`]. `before` must be null or point to a readable [`ObbyMessageKey`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_messages_json(
    client: *mut ObbyClient,
    target: *const c_char,
    before: *const ObbyMessageKey,
    limit: usize,
) -> *mut c_char {
    let (Some(client), Some(target)) = (unsafe { as_client(client) }, unsafe {
        str_from_ptr(target)
    }) else {
        return ptr::null_mut();
    };
    let before = unsafe { before.as_ref() }.map(|key| MessageKey {
        time_ms: key.time_ms,
        seq: key.seq,
    });
    json_out(serde_json::to_string(
        &client.messages(target, before, limit),
    ))
}

/// Whether the caller may store what the user writes to this target. False when it is encrypted or
/// withheld, for services such as `NickServ`, and for a target that no message can go to.
///
/// Ask for each message. Before `obby_client_load_keys` only channels allow it. Returns `false`
/// when a pointer is null or `target` is not valid UTF-8.
///
/// # Safety
/// As [`obby_client_send`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_may_keep(
    client: *mut ObbyClient,
    target: *const c_char,
) -> bool {
    let (client, target) = unsafe { (as_client(client), str_from_ptr(target)) };
    client
        .zip(target)
        .is_some_and(|(client, target)| client.may_keep(target))
}

/// Read what we know about someone as JSON.
///
/// Returns null when we know nothing about them, `client` is null, or `nick` is null or not valid
/// UTF-8. Freed with [`obby_client_free_string`].
///
/// # Safety
/// As [`obby_client_send`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_person_json(
    client: *mut ObbyClient,
    nick: *const c_char,
) -> *mut c_char {
    let (Some(client), Some(nick)) = (unsafe { as_client(client) }, unsafe { str_from_ptr(nick) })
    else {
        return ptr::null_mut();
    };
    client.person(nick).map_or(ptr::null_mut(), |person| {
        json_out(serde_json::to_string(person))
    })
}

/// Read who somebody is in a channel, and what we may do with them there, as JSON.
///
/// It changes with their ranks and ours, so read it again after `member_changed`, `members_reset`,
/// `our_modes_changed` and `isupport_token`.
///
/// Returns null when they are not in the channel, `client` is null, or `channel` or `nick` is null or
/// not valid UTF-8. Freed with [`obby_client_free_string`].
///
/// # Safety
/// As [`obby_client_send`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_member_json(
    client: *mut ObbyClient,
    channel: *const c_char,
    nick: *const c_char,
) -> *mut c_char {
    let member = || {
        let client = unsafe { as_client(client) }?;
        client.member(unsafe { str_from_ptr(channel) }?, unsafe {
            str_from_ptr(nick)
        }?)
    };
    member().map_or(ptr::null_mut(), |member| {
        json_out(serde_json::to_string(&member))
    })
}

/// Apply an edit to a message the caller stored, and return the edited message as JSON.
///
/// `message_json` is a message as this library wrote it, `edit_json` the `edit` of a
/// `message_edited` change, and `casemapping` the server's `CASEMAPPING` token, or null when it sent
/// none. Returns null when either one does not parse. Freed with [`obby_client_free_string`].
///
/// # Safety
/// Each string must be null or a NUL-terminated, valid UTF-8 C string, valid for reads for the
/// duration of this call. It takes no handle, so any thread may call it at any time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_edited_json(
    message_json: *const c_char,
    edit_json: *const c_char,
    casemapping: *const c_char,
) -> *mut c_char {
    let edited = || {
        let message = read(unsafe { str_from_ptr(message_json) }?)?;
        let edit = read(unsafe { str_from_ptr(edit_json) }?)?;
        let casemapping = unsafe { str_from_ptr(casemapping) }.unwrap_or_default();
        Some(Client::edited(
            message,
            &edit,
            Casemapping::parse(casemapping),
        ))
    };
    edited().map_or(ptr::null_mut(), |message| {
        json_out(serde_json::to_string(&message))
    })
}

/// Fold a nick or a channel name the way the server does, so two spellings of one name compare
/// equal.
///
/// `casemapping` is the server's `CASEMAPPING` token, or null when it sent none. Returns plain text,
/// or null when `name` is null. Freed with [`obby_client_free_string`].
///
/// # Safety
/// Each string must be null or a NUL-terminated, valid UTF-8 C string, valid for reads for the
/// duration of this call. It takes no handle, so any thread may call it at any time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_fold(
    name: *const c_char,
    casemapping: *const c_char,
) -> *mut c_char {
    let casemapping = Casemapping::parse(unsafe { str_from_ptr(casemapping) }.unwrap_or_default());
    unsafe { str_from_ptr(name) }.map_or(ptr::null_mut(), |name| {
        string_out(casemapping.fold(name).into_string())
    })
}

/// Whether a text has this word standing alone, whatever the case, which is how this library finds the
/// nick of the user and the words of the `set_highlights` command.
///
/// `casemapping` is the server's `CASEMAPPING` token, or null when it sent none. False when `text` or
/// `word` is null.
///
/// # Safety
/// As [`obby_client_fold`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_mentions(
    text: *const c_char,
    word: *const c_char,
    casemapping: *const c_char,
) -> bool {
    let casemapping = Casemapping::parse(unsafe { str_from_ptr(casemapping) }.unwrap_or_default());
    let (text, word) = unsafe { (str_from_ptr(text), str_from_ptr(word)) };
    text.zip(word)
        .is_some_and(|(text, word)| Client::mentions(text, word, casemapping))
}

/// Whether a mask of the `set_ignored` command is about this person.
///
/// `username` and `host` are null when you do not know them, and then only a mask that takes any
/// matches. `casemapping` is the server's `CASEMAPPING` token, or null when it sent none. False when
/// `mask` or `nick` is null.
///
/// # Safety
/// As [`obby_client_fold`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_matches_mask(
    mask: *const c_char,
    nick: *const c_char,
    username: *const c_char,
    host: *const c_char,
    casemapping: *const c_char,
) -> bool {
    let casemapping = Casemapping::parse(unsafe { str_from_ptr(casemapping) }.unwrap_or_default());
    let (mask, nick) = unsafe { (str_from_ptr(mask), str_from_ptr(nick)) };
    let (username, host) = unsafe { (str_from_ptr(username), str_from_ptr(host)) };
    mask.zip(nick)
        .is_some_and(|(mask, nick)| Client::matches_mask(mask, nick, username, host, casemapping))
}

/// The crate version, as a static, NUL-terminated string.
///
/// This pointer is owned by the library and lives for the process's lifetime: never pass it to
/// [`obby_client_free_string`].
#[unsafe(no_mangle)]
pub extern "C" fn obby_client_version() -> *const c_char {
    static VERSION: OnceLock<CString> = OnceLock::new();
    VERSION
        .get_or_init(|| CString::new(env!("CARGO_PKG_VERSION")).unwrap_or_default())
        .as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_json(nick: &str) -> CString {
        CString::new(format!(
            r#"{{"nick":"{nick}","username":"{nick}","realname":"{nick}","password":null,"sasl":null,"retention":200,"alt_nicks":[]}}"#
        ))
        .expect("no interior NUL in a config built from a plain nick")
    }

    /// Drain every pending outbound buffer into one string, freeing each as it goes.
    fn drain(client: *mut ObbyClient) -> String {
        let mut out = Vec::new();
        loop {
            let chunk = unsafe { obby_client_poll_transmit(client) };
            if chunk.ptr.is_null() {
                break;
            }
            out.extend_from_slice(unsafe { std::slice::from_raw_parts(chunk.ptr, chunk.len) });
            unsafe { obby_client_free_bytes(chunk) };
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Drain every pending event as parsed JSON, freeing the string that carried it.
    fn events(client: *mut ObbyClient) -> serde_json::Value {
        let raw = unsafe { obby_client_poll_events_json(client) };
        assert!(!raw.is_null(), "a live client always produces JSON");
        let text = unsafe { CStr::from_ptr(raw) }.to_str().unwrap().to_string();
        unsafe { obby_client_free_string(raw) };
        serde_json::from_str(&text).expect("poll_events always emits a JSON array")
    }

    #[test]
    fn drives_the_whole_surface_through_the_c_api() {
        let config = config_json("tester");
        let client = unsafe { obby_client_new(config.as_ptr()) };
        assert!(!client.is_null());

        unsafe { obby_client_handle_connected(client, true, 0, 0) };
        let sent = drain(client);
        assert!(sent.contains("CAP LS 302"));
        assert!(sent.contains("NICK tester"));
        assert!(sent.contains("USER tester 0 * tester"));

        let cap_ls = c":s CAP * LS :\r\n";
        unsafe {
            obby_client_handle_bytes(
                client,
                cap_ls.to_bytes().as_ptr(),
                cap_ls.to_bytes().len(),
                0,
                0,
            );
        }
        assert_eq!(drain(client), "CAP END\r\n");

        let welcome = c":s 001 tester :Welcome\r\n";
        unsafe {
            obby_client_handle_bytes(
                client,
                welcome.to_bytes().as_ptr(),
                welcome.to_bytes().len(),
                0,
                0,
            );
        }
        assert_eq!(drain(client), "PING obby-caught-up-1\r\n");

        let mut timeout = 0u64;
        assert!(unsafe { obby_client_poll_timeout(client, &raw mut timeout) });

        let seen = events(client);
        assert!(
            seen.as_array()
                .expect("poll_events always emits an array")
                .iter()
                .any(|event| event["type"] == "registered"),
            "registration must reach the host as an event: {seen}"
        );

        let join = CString::new(r##"{"type":"join","channel":"#test","key":null}"##).unwrap();
        assert!(unsafe { obby_client_send(client, join.as_ptr(), 0, 0) });
        assert_eq!(drain(client), "JOIN #test\r\n");

        let state = unsafe { json(obby_client_state_json(client)) };
        assert_eq!(state["me"]["nick"], "tester");

        unsafe { obby_client_handle_disconnected(client) };
        unsafe { obby_client_free(client) };
    }

    #[test]
    fn version_is_a_static_nul_terminated_string() {
        let version = obby_client_version();
        assert!(!version.is_null());
        let text = unsafe { CStr::from_ptr(version) }.to_str().unwrap();
        assert_eq!(text, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn every_function_survives_a_null_client() {
        unsafe {
            obby_client_free(ptr::null_mut());
            obby_client_handle_connected(ptr::null_mut(), true, 0, 0);
            obby_client_handle_disconnected(ptr::null_mut());
            obby_client_handle_bytes(ptr::null_mut(), ptr::null(), 0, 0, 0);
            obby_client_handle_bytes(ptr::null_mut(), b"x".as_ptr(), 1, 0, 0);
            obby_client_tick(ptr::null_mut(), 0, 0);

            let bytes = obby_client_poll_transmit(ptr::null_mut());
            assert!(bytes.ptr.is_null());
            assert_eq!(bytes.len, 0);

            assert!(obby_client_poll_events_json(ptr::null_mut()).is_null());

            let mut out_ms = 42u64;
            assert!(!obby_client_poll_timeout(ptr::null_mut(), &raw mut out_ms));
            assert_eq!(
                out_ms, 0,
                "false is paired with a defined value, never garbage"
            );

            let ok = CString::new(r#"{"type":"quit","reason":null}"#).unwrap();
            assert!(!obby_client_send(ptr::null_mut(), ok.as_ptr(), 0, 0));

            assert!(obby_client_state_json(ptr::null_mut()).is_null());
            assert!(obby_client_targets_json(ptr::null_mut()).is_null());
            assert!(obby_client_members_json(ptr::null_mut(), c"#a".as_ptr()).is_null());
            assert!(
                obby_client_messages_json(ptr::null_mut(), c"#a".as_ptr(), ptr::null(), 1)
                    .is_null()
            );
            assert!(obby_client_person_json(ptr::null_mut(), c"a".as_ptr()).is_null());
            let nobody = obby_client_member_json(ptr::null_mut(), c"#c".as_ptr(), c"a".as_ptr());
            assert!(nobody.is_null());
            assert!(!obby_client_may_keep(ptr::null_mut(), c"#a".as_ptr()));
        }
    }

    #[test]
    fn a_stored_message_takes_an_edit_without_a_client() {
        let stored: serde_json::Value = serde_json::from_str(include_str!(
            "../../../crates/obby-client/tests/stored/messages.json"
        ))
        .unwrap();
        let message = CString::new(stored[0].to_string()).unwrap();
        let edit = cr#"{"type":"unreact","by":"BOB","emoji":"👍"}"#;
        unsafe {
            let edited = json(obby_client_edited_json(
                message.as_ptr(),
                edit.as_ptr(),
                c"ascii".as_ptr(),
            ));
            assert_eq!(edited["reactions"], serde_json::json!({}));
            assert_eq!(edited["text"], "hello");
            assert!(
                obby_client_edited_json(message.as_ptr(), c"{}".as_ptr(), ptr::null()).is_null()
            );
            assert!(obby_client_edited_json(ptr::null(), edit.as_ptr(), ptr::null()).is_null());
        }
    }

    #[test]
    fn a_name_folds_without_a_client() {
        unsafe {
            let by_default = obby_client_fold(c"[Bob]".as_ptr(), ptr::null());
            assert_eq!(text(by_default), "{bob}");
            let ascii = obby_client_fold(c"[Bob]".as_ptr(), c"ascii".as_ptr());
            assert_eq!(text(ascii), "[bob]");
            assert!(obby_client_fold(ptr::null(), ptr::null()).is_null());

            let mentions =
                |text: &CStr| obby_client_mentions(text.as_ptr(), c"rust".as_ptr(), ptr::null());
            assert!(mentions(c"Rust!") && !mentions(c"trust"));
            assert!(!obby_client_mentions(ptr::null(), ptr::null(), ptr::null()));
            let is_ignored = |host| {
                let (mask, nick) = (c"*!*@spam.example".as_ptr(), c"bob".as_ptr());
                obby_client_matches_mask(mask, nick, ptr::null(), host, ptr::null())
            };
            assert!(is_ignored(c"spam.example".as_ptr()) && !is_ignored(ptr::null()));
        }
    }

    /// Take a string the ABI returned, freeing it.
    fn text(raw: *mut c_char) -> String {
        assert!(!raw.is_null());
        let text = unsafe { CStr::from_ptr(raw) }.to_str().unwrap().to_string();
        unsafe { obby_client_free_string(raw) };
        text
    }

    fn json(raw: *mut c_char) -> serde_json::Value {
        serde_json::from_str(&text(raw)).expect("every read is JSON")
    }

    #[test]
    fn a_c_caller_reads_one_part_at_a_time() {
        let client = unsafe { obby_client_new(config_json("me").as_ptr()) };
        let lines = c":s 001 me :Welcome\r\n:me!u@h JOIN #c\r\n:s 353 me = #c :me @bob\r\n:s 366 me #c :End\r\n:bob!u@h PRIVMSG #c :one\r\n:bob!u@h PRIVMSG #c :two\r\n";
        unsafe {
            obby_client_handle_bytes(
                client,
                lines.to_bytes().as_ptr(),
                lines.to_bytes().len(),
                0,
                0,
            );
        }

        let state = json(unsafe { obby_client_state_json(client) });
        assert_eq!(state["me"]["nick"], "me");
        let targets = json(unsafe { obby_client_targets_json(client) });
        assert_eq!(targets[0]["name"], "#c");
        let members = json(unsafe { obby_client_members_json(client, c"#c".as_ptr()) });
        assert_eq!(members.as_array().map(Vec::len), Some(2));

        let newest =
            json(unsafe { obby_client_messages_json(client, c"#c".as_ptr(), ptr::null(), 1) });
        assert_eq!(newest[0]["text"], "two");
        let key = ObbyMessageKey {
            time_ms: newest[0]["key"]["time_ms"].as_u64().unwrap(),
            seq: newest[0]["key"]["seq"].as_u64().unwrap(),
        };
        let older =
            json(unsafe { obby_client_messages_json(client, c"#c".as_ptr(), &raw const key, 1) });
        assert_eq!(older[0]["text"], "one");

        assert_eq!(
            json(unsafe { obby_client_person_json(client, c"BOB".as_ptr()) })["nick"],
            "bob"
        );
        assert!(unsafe { obby_client_person_json(client, c"nobody".as_ptr()) }.is_null());
        let member =
            |nick: &CStr| unsafe { obby_client_member_json(client, c"#c".as_ptr(), nick.as_ptr()) };
        assert_eq!(json(member(c"BOB"))["may_kick"], "no");
        assert!(member(c"nobody").is_null());
        assert!(unsafe { obby_client_may_keep(client, c"#c".as_ptr()) });
        assert!(!unsafe { obby_client_may_keep(client, c"NickServ".as_ptr()) });
        assert!(!unsafe { obby_client_may_keep(client, ptr::null()) });
        unsafe { obby_client_free(client) };
    }

    #[test]
    fn a_null_data_pointer_with_a_nonzero_length_is_ignored_not_dereferenced() {
        let config = config_json("nully");
        let client = unsafe { obby_client_new(config.as_ptr()) };
        unsafe {
            obby_client_handle_bytes(client, ptr::null(), 10, 0, 0);
            obby_client_handle_bytes(client, ptr::null(), 0, 0, 0);
            obby_client_free(client);
        }
    }

    #[test]
    fn a_null_out_ms_is_never_written_through() {
        let client = unsafe { obby_client_new(config_json("nully").as_ptr()) };
        unsafe {
            assert!(!obby_client_poll_timeout(client, ptr::null_mut()));
            obby_client_free(client);
        }
    }

    #[test]
    fn a_command_with_a_missing_string_is_refused_rather_than_sent() {
        let client = unsafe { obby_client_new(config_json("me").as_ptr()) };
        for command in [ptr::null(), cr#"{"type":"join"}"#.as_ptr()] {
            assert!(!unsafe { obby_client_send(client, command, 0, 0) });
        }
        assert_eq!(drain(client), "");
        unsafe { obby_client_free(client) };
    }

    #[test]
    fn a_null_config_pointer_fails_to_construct_a_client() {
        assert!(unsafe { obby_client_new(ptr::null()) }.is_null());
    }

    #[test]
    fn invalid_utf8_never_reaches_the_json_parser() {
        let bad = CString::new(vec![0xFF, 0xFE, b'{']).unwrap();
        assert!(unsafe { obby_client_new(bad.as_ptr()) }.is_null());

        let client = unsafe { obby_client_new(config_json("badutf8").as_ptr()) };
        assert!(!unsafe { obby_client_send(client, bad.as_ptr(), 0, 0) });
        unsafe { obby_client_free(client) };
    }

    #[test]
    fn malformed_json_is_rejected_not_panicked_on() {
        let not_json = CString::new("not json at all").unwrap();
        assert!(unsafe { obby_client_new(not_json.as_ptr()) }.is_null());

        let wrong_shape = CString::new(r#"{"nick":123}"#).unwrap();
        assert!(unsafe { obby_client_new(wrong_shape.as_ptr()) }.is_null());

        let client = unsafe { obby_client_new(config_json("badjson").as_ptr()) };
        assert!(!unsafe { obby_client_send(client, not_json.as_ptr(), 0, 0) });

        let unknown_command = CString::new(r#"{"type":"not-a-real-command"}"#).unwrap();
        assert!(!unsafe { obby_client_send(client, unknown_command.as_ptr(), 0, 0) });
        let why = text(obby_client_last_error());
        assert_eq!(why, "the field `type` holds a value we cannot read");
        assert!(obby_client_last_error().is_null());

        unsafe { obby_client_free(client) };
    }

    #[test]
    fn freeing_the_empty_buffer_and_a_null_string_is_a_no_op() {
        unsafe {
            obby_client_free_bytes(ObbyBytes::empty());
            obby_client_free_string(ptr::null_mut());
        }
    }
}
