//! [`Out`] and [`In`], the out- and in-parameters a COM method writes and reads
//! through. The panic guard the methods run their bodies in is their object's
//! [`PanicTally`](tutti_rt::PanicTally).

/// An out-parameter a plugin passed to a COM method: null (the plugin wants no
/// answer) or valid for one write for the length of the call.
///
/// It is the one place the host writes through a plugin's out-pointer, so the
/// null check and the SAFETY argument are made once. Build it before the
/// object's [`PanicTally`](tutti_rt::PanicTally) and set it to the "nothing" answer
/// first, so a panic in the body leaves the plugin a defined value.
pub(crate) struct Out<T>(*mut T);

impl<T> Out<T> {
    /// # Safety
    ///
    /// `ptr` is null, or valid for a write of `T` for as long as this `Out`
    /// lives (the COM ABI gives that for the duration of the method call the
    /// `Out` is built in).
    pub(crate) unsafe fn new(ptr: *mut T) -> Self {
        Self(ptr)
    }

    /// Whether the plugin passed no pointer.
    pub(crate) fn is_null(&self) -> bool {
        self.0.is_null()
    }

    /// Writes `value` if the plugin passed a pointer.
    pub(crate) fn set(&self, value: T) {
        if !self.0.is_null() {
            // SAFETY: non-null, and valid for a write by the contract of `Out::new`.
            unsafe { self.0.write(value) };
        }
    }
}

/// An in-parameter a plugin passed to a COM method: null or valid for one read
/// for the length of the call.
///
/// It is the one place the host reads through a plugin's single-value
/// in-pointer, so the null check and the SAFETY argument are made once.
pub(crate) struct In<T>(*const T);

impl<T> In<T> {
    /// # Safety
    ///
    /// `ptr` is null, or valid for one read of `T` for as long as this `In`
    /// lives (the COM ABI gives that for the duration of the method call the
    /// `In` is built in).
    pub(crate) unsafe fn new(ptr: *const T) -> Self {
        Self(ptr)
    }

    /// The value the plugin passed, or `None` if it passed no pointer.
    pub(crate) fn read(self) -> Option<T>
    where
        T: Copy,
    {
        if self.0.is_null() {
            return None;
        }
        // SAFETY: non-null, and valid for a read by the contract of `In::new`.
        Some(unsafe { self.0.read() })
    }
}

#[cfg(test)]
mod tests {
    use super::{In, Out};

    #[test]
    fn an_in_reads_through_a_pointer_and_answers_none_for_a_null_one() {
        let slot = 7;
        // SAFETY: `slot` outlives `input`.
        assert_eq!(unsafe { In::new(&slot) }.read(), Some(7));
        // SAFETY: null is allowed.
        assert_eq!(unsafe { In::<i32>::new(std::ptr::null()) }.read(), None);
    }

    #[test]
    fn an_out_writes_through_a_pointer_and_skips_a_null_one() {
        let mut slot = 0;
        // SAFETY: `slot` outlives `out`.
        let out = unsafe { Out::new(&mut slot) };
        out.set(7);
        assert_eq!(slot, 7);
        // SAFETY: null is allowed.
        unsafe { Out::<i32>::new(std::ptr::null_mut()) }.set(9);
    }
}
