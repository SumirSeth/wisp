//! Plugin secrets at rest: DPAPI ciphertext, for the current Windows user.
//!
//! The config only ever holds `dpapi:<hex>`. Wisp decrypts a secret just
//! before sending it to its plugin over the private pipe.

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptProtectData, CryptUnprotectData};
use windows::core::PCWSTR;

/// Marks a config value as DPAPI ciphertext rather than plain text.
pub(crate) const MARKER: &str = "dpapi:";
/// Stored ciphertext is hex, so it is longer than the plaintext wire limit.
pub(crate) const MAX_STORED: usize = 2048;

/// Whether `text` is DPAPI ciphertext this build wrote, as the config holds it.
pub(crate) fn stored(text: &str) -> bool {
    text.len() <= MAX_STORED
        && text
            .strip_prefix(MARKER)
            .is_some_and(|hex| hex.len().is_multiple_of(2) && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    }
}

fn take(output: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    let bytes = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
    }
    bytes
}

/// Encrypts `plain` for the current user. The result goes in config.toml.
pub(crate) fn protect(plain: &str) -> Result<String, String> {
    if plain.len() > wisp_plugin_api::MAX_SETTING_TEXT {
        return Err("The secret is too long.".into());
    }
    let input = blob(plain.as_bytes());
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptProtectData(&input, PCWSTR::null(), None, None, None, 0, &mut output) }
        .map_err(|error| error.message())?;
    Ok(format!("{MARKER}{}", hex(&take(output))))
}

/// Decrypts a stored value. `None` means it is not DPAPI text or the current
/// user cannot read it, so the setting falls back to its default.
pub(crate) fn unprotect(stored: &str) -> Option<String> {
    let cipher = unhex(stored.strip_prefix(MARKER)?)?;
    let input = blob(&cipher);
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptUnprotectData(&input, None, None, None, None, 0, &mut output) }.ok()?;
    String::from_utf8(take(output)).ok()
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(DIGITS[usize::from(byte >> 4)] as char);
        text.push(DIGITS[usize::from(byte & 0xf)] as char);
    }
    text
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_round_trip_through_dpapi_and_stay_marked() {
        let stored = protect("hunter2").unwrap();
        assert!(stored.starts_with(MARKER));
        assert!(!stored.contains("hunter2"));
        assert_eq!(unprotect(&stored).as_deref(), Some("hunter2"));
        assert_eq!(unprotect("hunter2"), None);
        assert_eq!(unprotect("dpapi:not-hex"), None);
        assert!(protect("").unwrap().starts_with(MARKER));
        assert_eq!(unprotect(&protect("").unwrap()).as_deref(), Some(""));
    }

    #[test]
    fn every_byte_round_trips_through_the_hex_codec() {
        let bytes: Vec<u8> = (0..=255).collect();
        assert_eq!(unhex(&hex(&bytes)).unwrap(), bytes);
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("zz"), None);
    }
}
