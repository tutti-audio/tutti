//! What the `extern "C"` host callbacks share: the abort guard of the thread
//! pool's `request_exec`, the plugin's C strings, and the `ctx` pointers. The
//! panic guard every other callback runs in is
//! [`ffi_guard`](tutti_plugin_types::ffi_guard).

use std::ffi::{CStr, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use tutti_graph::TEXT_CAPACITY;

/// Run `f`; if it panics, abort the process.
///
/// For `clap.thread-pool`'s `request_exec`: a `false` answer tells the plugin
/// to run all its tasks itself, but a panic can come after some already ran
/// (or while a pool participant is still inside the job), which would run a
/// task twice or leave one racing. Nothing before the pool runs can panic;
/// a panic after it is not recoverable, so it aborts. It prints nothing: the
/// panic hook has already written the panic's message to stderr.
pub(crate) fn or_abort<R>(f: impl FnOnce() -> R) -> R {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(payload) => {
            std::mem::forget(payload);
            std::process::abort()
        }
    }
}

/// A nul-terminated string a plugin passed, copied lossily; empty for null.
///
/// # Safety
/// `ptr` is null or points to a nul-terminated string readable for the call.
pub(crate) unsafe fn lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        // SAFETY: the caller's contract.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

/// The first bytes of a plugin's log line, on the stack: at most
/// [`TEXT_CAPACITY`] bytes and the three after them, which is enough to end on
/// a character boundary whatever the cut falls in.
pub(crate) struct Bounded {
    bytes: [u8; TEXT_CAPACITY + 3],
    len: usize,
}

impl Bounded {
    /// The longest valid UTF-8 prefix: a line cut inside a character, or with an
    /// invalid byte, ends before it. Nothing is allocated.
    pub(crate) fn as_str(&self) -> &str {
        let head = &self.bytes[..self.len];
        match std::str::from_utf8(head) {
            Ok(text) => text,
            Err(e) => std::str::from_utf8(&head[..e.valid_up_to()]).unwrap_or(""),
        }
    }
}

/// The first bytes of a nul-terminated string a plugin passed ([`Bounded`]),
/// without reading past its nul or past the bound, and without allocating.
///
/// # Safety
/// `ptr` points to a nul-terminated string readable for the call.
pub(crate) unsafe fn bounded(ptr: *const c_char) -> Bounded {
    let mut out = Bounded {
        bytes: [0; TEXT_CAPACITY + 3],
        len: 0,
    };
    while out.len < out.bytes.len() {
        // SAFETY: the caller's contract; the read stops at the nul.
        let byte = unsafe { ptr.add(out.len).read() } as u8;
        if byte == 0 {
            break;
        }
        out.bytes[out.len] = byte;
        out.len += 1;
    }
    out
}

/// The `T` a callback's `ctx` names, shared.
///
/// # Safety
/// `ctx` is the pointer to a live `T` that the call which built the C object
/// stored (`with_input`, `with_raw`, ...), and nothing mutates the `T` while
/// the plugin runs inside that call.
pub(crate) unsafe fn ctx_ref<'a, T>(ctx: *mut c_void) -> &'a T {
    // SAFETY: the contract.
    unsafe { &*ctx.cast::<T>() }
}

/// The `T` a callback's `ctx` names, exclusively.
///
/// # Safety
/// As [`ctx_ref`], and no other reference to the `T` is live meanwhile.
pub(crate) unsafe fn ctx_mut<'a, T>(ctx: *mut c_void) -> &'a mut T {
    // SAFETY: the contract.
    unsafe { &mut *ctx.cast::<T>() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(bytes: &[u8]) -> String {
        let mut owned = bytes.to_vec();
        owned.push(0);
        // SAFETY: `owned` is nul-terminated and outlives the call.
        unsafe { bounded(owned.as_ptr().cast()) }
            .as_str()
            .to_owned()
    }

    /// **A line is read to its nul and no further, and to the bound and no
    /// further**: a short line is whole, a long one is cut at the bound, and a
    /// plugin's string with no nul within it is never read past it.
    #[test]
    fn a_line_is_read_to_its_nul_or_the_bound() {
        assert_eq!(text_of(b"short"), "short");
        assert_eq!(text_of(b""), "");
        let long = "a".repeat(TEXT_CAPACITY + 50);
        assert_eq!(text_of(long.as_bytes()).len(), TEXT_CAPACITY + 3);
    }

    /// **The text handed on is valid UTF-8 whatever the plugin sent**: a
    /// character the bound cuts is left out whole, and an invalid byte ends the
    /// line before it.
    #[test]
    fn the_text_is_valid_utf8_cut_before_a_broken_character() {
        // Two-byte characters straddling the bound: the cut falls inside one.
        let wide = "é".repeat(TEXT_CAPACITY);
        let got = text_of(wide.as_bytes());
        assert!(got.len() >= TEXT_CAPACITY && got.chars().all(|c| c == 'é'));
        assert_eq!(text_of(b"ok\xFFnot"), "ok");
        assert_eq!(text_of("é".as_bytes().split_at(1).0), "");
    }
}
