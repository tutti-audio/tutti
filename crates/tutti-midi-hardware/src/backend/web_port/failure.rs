//! What a failed call is, from the DOMException name it rejects or throws with: the
//! `requestMIDIAccess` promise ([`from_dom_exception`]) and `MIDIOutput.send` ([`SendFailure`]).
//!
//! The W3C Web MIDI API's `requestMIDIAccess()` steps name the failure: NotAllowedError
//! when the user or their security settings denied the options requested or the document
//! may not use the feature, AbortError when the page is going away, InvalidStateError
//! when the underlying system raised an error, and NotSupportedError otherwise. The
//! Permissions API's SecurityError (a context that may not ask) is a denial too.

use tutti_units::Losses;

use crate::error::MidiHardwareError;

/// The error a request that failed with the DOMException named `name` is.
pub(in crate::backend) fn from_dom_exception(name: &str) -> MidiHardwareError {
    match name {
        "NotAllowedError" | "SecurityError" => MidiHardwareError::WebMidiDenied,
        "NotSupportedError" => MidiHardwareError::WebMidiUnavailable,
        other => MidiHardwareError::WebMidiFailed {
            name: other.to_owned(),
        },
    }
}

/// Why the browser did not send a message: the DOMException `send` threw, by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend) enum SendFailure {
    /// TypeError (the data is not a complete MIDI message) or InvalidAccessError (SysEx
    /// without the permission): the message cannot go on this port.
    Invalid,
    /// InvalidStateError: the port is disconnected, and stays so.
    Disconnected,
    /// Any other exception, and a send the page could not make (off the page's thread).
    Other,
}

impl SendFailure {
    /// The failure the DOMException named `name` is, per the W3C Web MIDI API's `send()`.
    pub(in crate::backend) fn from_dom_exception(name: &str) -> Self {
        match name {
            "TypeError" | "InvalidAccessError" => Self::Invalid,
            "InvalidStateError" => Self::Disconnected,
            _ => Self::Other,
        }
    }

    /// What the message that failed is counted as: a message the port cannot carry is
    /// [refused](Losses::refused), a send the browser did not make is [lost](Losses::lost).
    pub(in crate::backend) fn losses(self) -> Losses {
        match self {
            Self::Invalid => Losses::refused(1),
            Self::Disconnected | Self::Other => Losses::lost(1),
        }
    }

    /// Whether the output can send no more.
    pub(in crate::backend) fn ends_output(self) -> bool {
        self == Self::Disconnected
    }
}
