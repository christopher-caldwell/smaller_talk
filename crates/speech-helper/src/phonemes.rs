//! English phonemes for Kokoro, produced by loqui-g2p (MIT, no eSpeak).
//!
//! Swift prepares the text (Markdown, numbers, custom pronunciations) and calls
//! `st_g2p_phonemize` on the serial inference worker. Keep only the active dialect's
//! dictionaries and neural model in memory, and release them when Kokoro unloads.
use loqui_g2p::{Dialect, G2p, OovFallback};
use std::{
    ffi::{CStr, CString, c_char},
    panic::catch_unwind,
    sync::Mutex,
};

static LOADED: Mutex<Option<G2p>> = Mutex::new(None);

fn dialect(speaker: i32) -> Dialect {
    // Emma is the only British voice offered by the pinned Kokoro model list.
    if speaker == 21 {
        Dialect::British
    } else {
        Dialect::American
    }
}

fn phonemize(speaker: i32, text: &str) -> Option<String> {
    let dialect = dialect(speaker);
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if loaded.as_ref().is_none_or(|g| g.dialect() != dialect) {
        *loaded = Some(G2p::new(dialect, OovFallback::Neural).ok()?);
    }
    Some(loaded.as_ref()?.phonemize(text))
}

/// Returns phonemes as a string to release with `st_g2p_release`, or null on failure.
///
/// # Safety
/// `text` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn st_g2p_phonemize(speaker: i32, text: *const c_char) -> *mut c_char {
    if text.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the caller passes a valid NUL-terminated string.
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    catch_unwind(|| phonemize(speaker, &text))
        .ok()
        .flatten()
        .and_then(|phonemes| CString::new(phonemes).ok())
        .map_or(std::ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `text` must be null or a pointer returned by `st_g2p_phonemize`, released once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn st_g2p_release(text: *mut c_char) {
    if !text.is_null() {
        // SAFETY: it came from `CString::into_raw` in `st_g2p_phonemize`.
        drop(unsafe { CString::from_raw(text) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn st_g2p_unload() {
    *LOADED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emma_is_british_and_the_other_voices_american() {
        assert_eq!(dialect(21), Dialect::British);
        for speaker in [3, 2, 6, 16] {
            assert_eq!(dialect(speaker), Dialect::American);
        }
    }

    #[test]
    fn unknown_words_still_get_phonemes_and_nothing_is_dropped() {
        let phonemes = phonemize(3, "Kubernetes and zorbulate").unwrap();
        assert_eq!(phonemes.split_whitespace().count(), 3, "{phonemes}");
        st_g2p_unload();
    }

    #[test]
    fn ffi_round_trip_and_null_are_safe() {
        let text = CString::new("Hello there").unwrap();
        // SAFETY: valid string; the result is released once.
        unsafe {
            let raw = st_g2p_phonemize(21, text.as_ptr());
            assert!(!raw.is_null());
            assert!(!CStr::from_ptr(raw).to_bytes().is_empty());
            st_g2p_release(raw);
            assert!(st_g2p_phonemize(3, std::ptr::null()).is_null());
            st_g2p_release(std::ptr::null_mut());
        }
        st_g2p_unload();
    }
}
