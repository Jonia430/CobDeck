//! Encrypted storage for secrets that have to survive a restart.
//!
//! On Windows this uses DPAPI with user scope, so the blob can only be
//! decrypted by the same Windows account on the same machine. Callers persist
//! the [`Ciphertext`] returned by [`protect`], never the plaintext.
//!
//! Other platforms currently report [`SecretError::Unsupported`] instead of
//! falling back to a key stored next to the data (which would only obfuscate
//! the secret, not protect it). Callers should keep the non-secret parts of a
//! profile usable and ask for the password again.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Marks the encoding version. A future scheme can be added without guessing
/// what an old blob means.
const PREFIX: &str = "dpapi:v1:";

/// Extra entropy binds the blob to this app's SSH storage. Another program
/// running as the same user cannot simply move a DPAPI blob into this file.
///
/// The label is built by [`cob_brand`] so the product slug has a single
/// authority.
#[cfg(windows)]
fn entropy() -> &'static [u8] {
    use std::sync::LazyLock;

    static ENTROPY: LazyLock<Vec<u8>> = LazyLock::new(cob_brand::secret_entropy);
    ENTROPY.as_slice()
}

/// Blobs written before the rename were bound to the old product slug.
/// Decryption falls back to it so migrated profiles keep working; new blobs
/// always use [`entropy`].
#[cfg(windows)]
fn legacy_entropy() -> Vec<u8> {
    cob_brand::legacy_secret_entropy()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretError {
    /// Secure secret storage is not available on this platform.
    Unsupported,
    /// The encoded value was not produced by [`protect`].
    InvalidFormat,
    /// DPAPI refused to encrypt the value.
    Protect(String),
    /// DPAPI refused to decrypt the value (for example after a Windows
    /// account change or after copying the file to another machine).
    Unprotect(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => {
                f.write_str("secure secret storage is unavailable on this platform")
            }
            Self::InvalidFormat => f.write_str("the saved secret has an unknown format"),
            Self::Protect(error) => write!(f, "could not encrypt the secret: {error}"),
            Self::Unprotect(error) => write!(f, "could not decrypt the saved secret: {error}"),
        }
    }
}

impl std::error::Error for SecretError {}

/// An encrypted secret produced by [`protect`].
///
/// The inner string is the printable ciphertext. Keeping it in its own type
/// means plaintext and ciphertext cannot be mixed up: the only ways to build
/// one are [`protect`] and deserializing a value that was previously stored.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Ciphertext(String);

impl fmt::Debug for Ciphertext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ciphertext(***)")
    }
}

/// A plaintext secret that is wiped when dropped.
///
/// Session configuration outlives the authentication exchange (a remote
/// window keeps it to open new tabs), so a plain `String` would keep the
/// password readable in memory for the whole window lifetime. This wrapper
/// overwrites its buffer on drop; it offers no other protection.
#[derive(Clone)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl std::ops::Deref for SecretString {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString(***)")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        // Volatile writes keep the zeroing from being optimised away as a
        // dead store to memory that is about to be freed.
        //
        // SAFETY: the buffer holds valid UTF-8; zero bytes are valid UTF-8
        // and the length is left unchanged, so the string stays well-formed
        // until its own drop frees the allocation.
        let bytes = unsafe { self.0.as_mut_vec() };
        for byte in bytes.iter_mut() {
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
    }
}

/// Whether [`protect`] can store a secret on this platform.
pub fn is_available() -> bool {
    cfg!(windows)
}

/// Encrypt `plaintext` and return a self-describing, printable value.
pub fn protect(plaintext: &str) -> Result<Ciphertext, SecretError> {
    #[cfg(windows)]
    {
        let blob = windows_dpapi::protect(plaintext.as_bytes())?;
        Ok(Ciphertext(format!("{PREFIX}{}", hex_encode(&blob))))
    }
    #[cfg(not(windows))]
    {
        let _ = plaintext;
        Err(SecretError::Unsupported)
    }
}

/// Decrypt a value produced by [`protect`].
pub fn unprotect(encoded: &Ciphertext) -> Result<String, SecretError> {
    let hex = encoded
        .0
        .strip_prefix(PREFIX)
        .ok_or(SecretError::InvalidFormat)?;
    let blob = hex_decode(hex).ok_or(SecretError::InvalidFormat)?;
    #[cfg(windows)]
    {
        let plain = windows_dpapi::unprotect(&blob)?;
        String::from_utf8(plain).map_err(|error| SecretError::Unprotect(error.to_string()))
    }
    #[cfg(not(windows))]
    {
        let _ = blob;
        Err(SecretError::Unsupported)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(DIGITS[(byte >> 4) as usize] as char);
        text.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    text
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().chunks_exact(2) {
        let high = hex_digit(pair[0])?;
        let low = hex_digit(pair[1])?;
        bytes.push((high << 4) | low);
    }
    Some(bytes)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(windows)]
mod windows_dpapi {
    use std::ffi::c_void;
    use std::io;
    use std::ptr;

    use super::{SecretError, entropy, legacy_entropy};

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    impl DataBlob {
        fn from_bytes(bytes: &[u8]) -> Self {
            Self {
                cb_data: bytes.len() as u32,
                pb_data: bytes.as_ptr().cast_mut(),
            }
        }

        fn empty() -> Self {
            Self {
                cb_data: 0,
                pb_data: ptr::null_mut(),
            }
        }

        fn as_slice(&self) -> &[u8] {
            if self.pb_data.is_null() || self.cb_data == 0 {
                &[]
            } else {
                // SAFETY: DPAPI allocated `cb_data` readable bytes and the
                // pointer stays valid until `LocalFree` below.
                unsafe { std::slice::from_raw_parts(self.pb_data, self.cb_data as usize) }
            }
        }
    }

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            data_descr: *const u16,
            optional_entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt_struct: *const c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;

        fn CryptUnprotectData(
            data_in: *const DataBlob,
            data_descr: *mut *mut u16,
            optional_entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt_struct: *const c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    /// Wipe a DPAPI-owned buffer before returning it to the allocator.
    ///
    /// `CryptUnprotectData`'s output is our plaintext; letting `LocalFree`
    /// release it untouched leaves the password readable in freed heap pages.
    fn wipe_and_free(blob: DataBlob) {
        if blob.pb_data.is_null() || blob.cb_data == 0 {
            return;
        }
        // SAFETY: the buffer was allocated by DPAPI with `LocalAlloc` and is
        // valid for `cb_data` bytes; it is not used after this call.
        unsafe {
            ptr::write_bytes(blob.pb_data, 0, blob.cb_data as usize);
            LocalFree(blob.pb_data.cast());
        }
    }

    pub fn protect(plaintext: &[u8]) -> Result<Vec<u8>, SecretError> {
        protect_with(plaintext, entropy())
    }

    fn protect_with(plaintext: &[u8], key: &[u8]) -> Result<Vec<u8>, SecretError> {
        let input = DataBlob::from_bytes(plaintext);
        let entropy = DataBlob::from_bytes(key);
        let mut output = DataBlob::empty();
        // SAFETY: all pointers refer to live local values for the duration of
        // the call; `output` is initialized by DPAPI.
        let ok = unsafe {
            CryptProtectData(
                &input,
                ptr::null(),
                &entropy,
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(SecretError::Protect(io::Error::last_os_error().to_string()));
        }
        let bytes = output.as_slice().to_vec();
        wipe_and_free(output);
        Ok(bytes)
    }

    /// Decrypt with the current product entropy, then with the pre-rename
    /// entropy so migrated profiles keep working.
    ///
    /// If both attempts fail, the error returned is the *primary* (current
    /// key) failure with the legacy failure appended as context. Reporting
    /// only the legacy error made a genuine DPAPI failure look like a stale
    /// migration problem.
    pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>, SecretError> {
        match unprotect_with(blob, entropy()) {
            Ok(plaintext) => Ok(plaintext),
            Err(primary) => match unprotect_with(blob, &legacy_entropy()) {
                Ok(plaintext) => Ok(plaintext),
                Err(legacy) => Err(SecretError::Unprotect(format!(
                    "{} (the pre-rename product key also failed: {})",
                    unprotect_detail(&primary),
                    unprotect_detail(&legacy)
                ))),
            },
        }
    }

    /// The raw platform error text, without the public message wrapper, so a
    /// combined error does not repeat "could not decrypt the saved secret".
    fn unprotect_detail(error: &SecretError) -> String {
        match error {
            SecretError::Unprotect(detail) => detail.clone(),
            other => other.to_string(),
        }
    }

    fn unprotect_with(blob: &[u8], key: &[u8]) -> Result<Vec<u8>, SecretError> {
        let input = DataBlob::from_bytes(blob);
        let entropy = DataBlob::from_bytes(key);
        let mut output = DataBlob::empty();
        // SAFETY: see `protect`; no description pointer is requested.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                &entropy,
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(SecretError::Unprotect(
                io::Error::last_os_error().to_string(),
            ));
        }
        let bytes = output.as_slice().to_vec();
        wipe_and_free(output);
        Ok(bytes)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn legacy_entropy_blobs_still_decrypt() {
            let legacy = protect_with(b"legacy secret", &legacy_entropy()).unwrap();
            assert_eq!(unprotect(&legacy).unwrap().as_slice(), b"legacy secret");

            let current = protect(b"current secret").unwrap();
            assert_eq!(unprotect(&current).unwrap().as_slice(), b"current secret");
        }

        #[test]
        fn a_primary_and_legacy_failure_reports_the_primary_error() {
            // A blob bound to neither key must surface the current-key failure
            // (which is the actionable one) and mention the legacy attempt.
            let foreign = protect_with(b"foreign", b"some-other-app").unwrap();
            let error = unprotect(&foreign).unwrap_err().to_string();
            assert!(
                error.contains("pre-rename product key also failed"),
                "unexpected error: {error}"
            );
            assert!(
                !error.contains("could not decrypt the saved secret: could not decrypt"),
                "the message must not repeat its own wrapper: {error}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let bytes = [0u8, 1, 15, 16, 127, 128, 255];
        assert_eq!(hex_decode(&hex_encode(&bytes)).unwrap(), bytes);
        assert_eq!(hex_decode("abc"), None);
        assert_eq!(hex_decode("zz"), None);
    }

    #[test]
    fn unknown_prefix_is_rejected() {
        assert_eq!(
            unprotect(&Ciphertext("not-a-secret".into())),
            Err(SecretError::InvalidFormat)
        );
        assert_eq!(
            unprotect(&Ciphertext("dpapi:v1:xyz".into())),
            Err(SecretError::InvalidFormat)
        );
    }

    #[test]
    fn secret_string_derefs_to_the_plaintext_but_redacts_in_debug() {
        let secret = SecretString::new("hunter2");
        assert_eq!(secret.as_str(), "hunter2");
        assert_eq!(&*secret, "hunter2");
        assert!(!secret.is_empty());
        assert_eq!(format!("{secret:?}"), "SecretString(***)");
        let cloned = secret.clone();
        drop(secret);
        assert_eq!(cloned.as_str(), "hunter2");
    }

    #[test]
    fn ciphertext_debug_redacts_the_blob() {
        let ciphertext = Ciphertext("dpapi:v1:deadbeef".into());
        assert_eq!(format!("{ciphertext:?}"), "Ciphertext(***)");
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_round_trip_and_tampering() {
        assert!(is_available());
        let encoded = protect("correct horse battery staple").unwrap();
        assert!(encoded.0.starts_with(PREFIX));
        assert!(!encoded.0.contains("correct horse"));
        assert_eq!(unprotect(&encoded).unwrap(), "correct horse battery staple");

        let mut tampered = encoded.0.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == '0' { '1' } else { '0' });
        assert!(matches!(
            unprotect(&Ciphertext(tampered)),
            Err(SecretError::Unprotect(_))
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn unsupported_platform_does_not_produce_plaintext() {
        assert!(!is_available());
        assert_eq!(protect("secret"), Err(SecretError::Unsupported));
    }
}
