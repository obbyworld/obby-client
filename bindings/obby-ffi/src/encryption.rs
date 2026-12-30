//! Encrypted private chats, as C sees them.

use std::ffi::c_char;
use std::ptr;

use obby_client::{Event, SavedKeys};

use crate::{
    ObbyBytes, ObbyClient, ObbyEvent, ObbyEventField, ObbyEventKind, as_client, bytes_out,
    str_from_ptr, string_out,
};

/// Read a buffer the caller owns. Null is an empty buffer when `len` says so, and absent otherwise.
///
/// # Safety
/// `ptr` must be null or point to at least `len` bytes valid for reads for the duration of the
/// borrow.
unsafe fn slice_from_ptr<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    match (ptr.is_null(), len) {
        (_, 0) => Some(&[]),
        (true, _) => None,
        (false, _) => Some(unsafe { std::slice::from_raw_parts(ptr, len) }),
    }
}

/// Flatten what encryption reported onto the event.
pub(crate) fn event_out(out: &mut ObbyEvent, event: &Event) {
    match event {
        Event::EncryptionChanged {
            nick,
            state,
            safety_number,
        } => {
            out.kind = ObbyEventKind::EncryptionChanged;
            out.text(ObbyEventField::Nick, nick);
            let state = serde_json::to_value(state).unwrap_or_default();
            out.member(ObbyEventField::State, &state, "type");
            out.member(ObbyEventField::Reason, &state, "reason");
            if let Some(safety_number) = safety_number {
                out.text(ObbyEventField::SafetyNumber, safety_number);
            }
        }
        Event::KeysChanged { .. } => out.kind = ObbyEventKind::KeysChanged,
        Event::KeysRejected { reason } => {
            out.kind = ObbyEventKind::KeysRejected;
            let reason = serde_json::to_value(reason).unwrap_or_default();
            out.text(ObbyEventField::Reason, reason.as_str().unwrap_or_default());
        }
        Event::MessageWithheld { nick, text, reason } => {
            out.kind = ObbyEventKind::MessageWithheld;
            out.text(ObbyEventField::Nick, nick);
            out.text(ObbyEventField::Text, text.expose());
            let reason = serde_json::to_value(reason).unwrap_or_default();
            out.text(ObbyEventField::Reason, reason.as_str().unwrap_or_default());
        }
        _ => {}
    }
}

/// Load the encryption keys the last run stored, before connecting.
///
/// `saved_json` is the `saved` value of the last [`ObbyEventKind::KeysChanged`] event, or
/// `{"version":1,"peers":[]}` on a first run. Anything unreadable, null included, is reported as
/// [`ObbyEventKind::KeysRejected`], and nothing private is sent until the user decides.
///
/// Returns whether `saved_json` could be read.
///
/// # Safety
/// `client` must be null or valid. `saved_json` must be null or point to a NUL-terminated, valid
/// UTF-8 C string, valid for reads for the duration of this call.
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_load_keys(
    client: *mut ObbyClient,
    saved_json: *const c_char,
) -> bool {
    let Some(client) = (unsafe { as_client(client) }) else {
        return false;
    };
    let saved =
        unsafe { str_from_ptr(saved_json) }.and_then(|json| serde_json::from_str(json).ok());
    let is_readable = saved.is_some();
    client.load_keys(saved.unwrap_or_else(SavedKeys::malformed));
    is_readable
}

/// The number others compare to be sure they encrypt with us, or null before the first encrypted
/// chat. Free it with [`obby_client_free_string`](crate::obby_client_free_string).
///
/// # Safety
/// `client` must be null or valid.
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_safety_number(client: *mut ObbyClient) -> *mut c_char {
    unsafe { as_client(client) }
        .and_then(|client| client.safety_number())
        .map_or(ptr::null_mut(), string_out)
}

/// Encrypt a file with a key of its own, ready to upload.
///
/// On success this writes the bytes to upload to `*out_upload` and what opens them to
/// `*out_opener_json`, as `{"key":…,"nonce":…}`. Free them with
/// [`obby_client_free_bytes`](crate::obby_client_free_bytes) and
/// [`obby_client_free_string`](crate::obby_client_free_string). It fails for a file over 25 MiB, or
/// before [`obby_client_seed_random`](crate::obby_client_seed_random), and then writes the empty
/// buffer and null.
///
/// # Safety
/// `client` must be null or valid. `data` must be null or point to at least `len` readable bytes.
/// `out_upload` and `out_opener_json` must each be null or writable. All must stay valid for the
/// duration of this call.
///
/// The handle must not be in use on another thread while this call runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_encrypt_file(
    client: *mut ObbyClient,
    data: *const u8,
    len: usize,
    out_upload: *mut ObbyBytes,
    out_opener_json: *mut *mut c_char,
) -> bool {
    if out_upload.is_null() || out_opener_json.is_null() {
        return false;
    }
    let sealed = unsafe { as_client(client) }
        .zip(unsafe { slice_from_ptr(data, len) })
        .and_then(|(client, data)| client.encrypt_file(data).ok());
    let is_sealed = sealed.is_some();
    let (upload, opener) = sealed.map_or((ObbyBytes::empty(), ptr::null_mut()), |sealed| {
        let opener = serde_json::json!({ "key": sealed.key, "nonce": sealed.nonce });
        (bytes_out(sealed.upload), string_out(opener.to_string()))
    });
    unsafe {
        out_upload.write(upload);
        out_opener_json.write(opener);
    }
    is_sealed
}

/// Open the bytes of an encrypted file after downloading them, with the `key` and `nonce` its
/// message carried.
///
/// Returns false, and writes the empty buffer, when the key is wrong or a single byte changed.
/// Free the buffer with [`obby_client_free_bytes`](crate::obby_client_free_bytes).
///
/// # Safety
/// `data` must be null or point to at least `len` readable bytes. `key` and `nonce` must each be
/// null or a NUL-terminated, valid UTF-8 C string. `out` must be null or writable. All must stay
/// valid for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_decrypt_file(
    data: *const u8,
    len: usize,
    key: *const c_char,
    nonce: *const c_char,
    out: *mut ObbyBytes,
) -> bool {
    if out.is_null() {
        return false;
    }
    let opened_with = unsafe { str_from_ptr(key).zip(str_from_ptr(nonce)) };
    let file = unsafe { slice_from_ptr(data, len) }
        .zip(opened_with)
        .and_then(|(data, (key, nonce))| obby_client::decrypt_file(data, key, nonce).ok());
    let is_open = file.is_some();
    unsafe { out.write(file.map_or(ObbyBytes::empty(), bytes_out)) };
    is_open
}
