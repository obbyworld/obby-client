//! Attachments: the file is sealed with a key of its own and the upload is unreadable without it.
//!
//! The key travels inside an encrypted message, so the host of the file never sees it.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use chacha20poly1305::aead::Aead;
use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use super::chats::{MAX_FILE_TEXT_BYTES, MAX_TEXT_BYTES};
use super::{RandomSource, base64_array, base64_encode};
use crate::json::{Json, Object, field_string};
use crate::secret::Secret;

/// What an upload starts with. A file host uses it to tell an encrypted attachment from a blob.
const MAGIC: &[u8] = b"OBBYE2EE\x01";

/// The largest file every client agrees to open.
pub const MAX_FILE_BYTES: usize = 25 * 1024 * 1024;

const TAG_BYTES: usize = 16;

const MAX_NAME_CHARS: usize = 120;

/// A file ready to upload, and what opens it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedFile {
    /// The key that opens it, as base64. It goes into the message and never to the file host.
    pub key: Secret,
    /// The nonce, as base64.
    pub nonce: String,
    /// The bytes to upload, under any name that ends in `.obb`.
    pub upload: Vec<u8>,
}

/// Why a file did not seal or open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum FileError {
    /// It is larger than [`MAX_FILE_BYTES`].
    TooLarge,
    /// We have no randomness to make a key from. The host gives it with `Client::seed_random`.
    NoRandomness,
    /// The key or nonce is not one.
    BadKey,
    /// The bytes are not the ones that were uploaded.
    Altered,
}

/// An encrypted file as a message carries it: where it is, what opens it, what it claims to be.
///
/// Printing one shows its size alone.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct EncryptedFile {
    /// Where the sealed bytes are.
    pub url: String,
    /// The key, as base64.
    pub key: Secret,
    /// The nonce, as base64.
    pub nonce: String,
    /// The content type the sender gave it. A host renders only the types it trusts.
    pub mime: String,
    /// The file name, with path separators and invisible characters taken out.
    pub name: String,
    /// The size the sender gave it, in bytes.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
}

impl fmt::Debug for EncryptedFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncryptedFile")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

pub(crate) fn seal(file: &[u8], random: &mut impl RandomSource) -> Result<SealedFile, FileError> {
    if file.len() > MAX_FILE_BYTES {
        return Err(FileError::TooLarge);
    }
    let mut key = Zeroizing::new([0u8; 32]);
    let mut nonce = [0u8; 24];
    random.fill_bytes(key.as_mut_slice());
    random.fill_bytes(&mut nonce);
    let sealed = XChaCha20Poly1305::new(Key::from_slice(key.as_slice()))
        .encrypt(XNonce::from_slice(&nonce), file)
        .map_err(|_| FileError::TooLarge)?;
    Ok(SealedFile {
        key: Secret::from(base64_encode(key.as_slice())),
        nonce: base64_encode(nonce),
        upload: [MAGIC, &sealed].concat(),
    })
}

/// Open the bytes of an [`EncryptedFile`] after downloading them.
///
/// Every byte is authenticated, so a host that changed the file gets [`FileError::Altered`].
pub fn decrypt_file(download: &[u8], key: &str, nonce: &str) -> Result<Vec<u8>, FileError> {
    if download.len() > MAX_FILE_BYTES + MAGIC.len() + TAG_BYTES {
        return Err(FileError::TooLarge);
    }
    let sealed = download.strip_prefix(MAGIC).ok_or(FileError::Altered)?;
    let key: Zeroizing<[u8; 32]> = Zeroizing::new(base64_array(key).ok_or(FileError::BadKey)?);
    let nonce: [u8; 24] = base64_array(nonce).ok_or(FileError::BadKey)?;
    XChaCha20Poly1305::new(Key::from_slice(key.as_slice()))
        .decrypt(XNonce::from_slice(&nonce), sealed)
        .map_err(|_| FileError::Altered)
}

/// The text a file frame encrypts, in the key order the web client writes.
pub(super) fn descriptor(file: &EncryptedFile, caption: Option<&str>) -> String {
    let object = Object::new()
        .text("url", &file.url)
        .text("k", file.key.expose())
        .text("n", &file.nonce)
        .text("mime", &file.mime)
        .text("name", &file.name)
        .number("size", file.size);
    match caption.filter(|caption| !caption.is_empty()) {
        Some(caption) => object.text("caption", caption),
        None => object,
    }
    .close()
}

/// Whether the file has to go without its caption: together they are longer than a text may be, and
/// the file alone still fits.
pub(crate) fn caption_needs_its_own_message(file: &EncryptedFile, caption: &str) -> bool {
    descriptor(file, Some(caption)).len() > MAX_TEXT_BYTES
        && descriptor(file, None).len() <= MAX_FILE_TEXT_BYTES
}

/// Read a descriptor somebody else wrote. The caption comes back beside the file.
pub(super) fn parse_descriptor(text: &str) -> Option<(EncryptedFile, String)> {
    let json = Json::parse(text)?;
    let url = field_string(&json, "url")?;
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    let Some(Json::Num(size)) = json.field("size") else {
        return None;
    };
    let file = EncryptedFile {
        url,
        key: Secret::from(field_string(&json, "k")?),
        nonce: field_string(&json, "n")?,
        mime: safe_mime(field_string(&json, "mime")?),
        name: safe_name(&field_string(&json, "name")?),
        size: u64::try_from(*size).ok()?,
    };
    Some((file, field_string(&json, "caption").unwrap_or_default()))
}

fn safe_mime(mime: String) -> String {
    if mime.len() <= 127 && mime.contains('/') && mime.chars().all(|c| c.is_ascii_graphic()) {
        mime
    } else {
        "application/octet-stream".to_string()
    }
}

/// The sender picks the name and the reader saves the file under it.
fn safe_name(name: &str) -> String {
    let visible: String = name.chars().filter(|c| !is_unsafe_in_a_name(*c)).collect();
    let name: String = visible.trim().chars().take(MAX_NAME_CHARS).collect();
    if name.chars().all(|c| c == '.') {
        "attachment".to_string()
    } else {
        name
    }
}

/// True for what would move the file, or change its name without showing.
fn is_unsafe_in_a_name(c: char) -> bool {
    matches!(
        c,
        '/' | '\\'
            | '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    ) || c.is_control()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::random::Random;

    #[test]
    fn a_sealed_file_opens_with_its_own_key_and_no_other() {
        let mut random = Random::seeded([4; 32]);
        let sealed = seal(b"a photo", &mut random).expect("small enough");
        assert_eq!(
            decrypt_file(&sealed.upload, sealed.key.expose(), &sealed.nonce),
            Ok(b"a photo".to_vec())
        );
        let other = seal(b"a photo", &mut random).expect("small enough");
        assert_ne!(sealed.upload, other.upload);
        assert_eq!(
            decrypt_file(&sealed.upload, other.key.expose(), &sealed.nonce),
            Err(FileError::Altered)
        );
    }

    #[test]
    fn a_file_the_host_changed_does_not_open() {
        let sealed = seal(b"a photo", &mut Random::seeded([4; 32])).expect("small enough");
        let open = |bytes: &[u8]| decrypt_file(bytes, sealed.key.expose(), &sealed.nonce);
        for index in 0..sealed.upload.len() {
            let mut changed = sealed.upload.clone();
            changed[index] ^= 1;
            assert_eq!(open(&changed), Err(FileError::Altered), "byte {index}");
        }
        assert_eq!(open(&sealed.upload[..12]), Err(FileError::Altered));
        assert_eq!(open(b""), Err(FileError::Altered));
        assert_eq!(
            decrypt_file(&sealed.upload, "short", &sealed.nonce),
            Err(FileError::BadKey)
        );
    }

    #[test]
    fn a_file_every_client_can_open_is_the_largest_we_seal() {
        let mut random = Random::seeded([4; 32]);
        let largest = seal(&alloc::vec![0; MAX_FILE_BYTES], &mut random).expect("at the limit");
        assert!(decrypt_file(&largest.upload, largest.key.expose(), &largest.nonce).is_ok());
        assert_eq!(
            seal(&alloc::vec![0; MAX_FILE_BYTES + 1], &mut random),
            Err(FileError::TooLarge)
        );
        assert_eq!(
            decrypt_file(
                &alloc::vec![0; MAX_FILE_BYTES + 100],
                largest.key.expose(),
                &largest.nonce
            ),
            Err(FileError::TooLarge)
        );
    }

    #[test]
    fn a_name_from_a_stranger_cannot_hide_or_leave_its_folder() {
        for (given, kept) in [
            ("photo.png", "photo.png"),
            ("../../etc/passwd", "....etcpasswd"),
            ("a\u{202e}gnp.exe", "agnp.exe"),
            ("a\u{200b}\u{feff}\u{ad}\u{2060}.png", "a.png"),
            ("\u{3164}\u{e0041}\u{fe0f}", "attachment"),
            ("  \n ", "attachment"),
            ("..", "attachment"),
            ("", "attachment"),
        ] {
            assert_eq!(safe_name(given), kept);
        }
        assert_eq!(safe_name(&"x".repeat(500)).len(), MAX_NAME_CHARS);
    }

    #[test]
    fn a_broken_descriptor_is_refused_whole() {
        for text in [
            "",
            "{}",
            "[]",
            r#"{"url":"javascript:alert(1)","k":"","n":"","mime":"a/b","name":"a","size":1}"#,
            r#"{"url":"https://h/a","k":"","n":"","mime":"a/b","name":"a","size":-1}"#,
            r#"{"url":"https://h/a","k":"","n":"","mime":"a/b","name":"a","size":"1"}"#,
            r#"{"url":"https://h/a","n":"","mime":"a/b","name":"a","size":1}"#,
        ] {
            assert_eq!(parse_descriptor(text), None, "{text}");
        }
    }
}
