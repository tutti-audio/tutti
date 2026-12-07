//! [`KeyFilter`]: the filter on a detector's key.

/// The filter a compressor's or a gate's detector hears its key through: a setting a
/// running bank reads, switched in and out like a front-panel button.
///
/// The filter is on the **key only**. The detector measures the filtered key; the signal
/// the gain is applied to is never filtered. A high-pass keeps bass out of the detector (a
/// kick that would pump a mix compressor, a rumble that holds a gate open); a band-pass
/// makes a de-esser or a frequency-conscious ducker. Its cutoff and Q are controls of the
/// detector, which are kept while the filter is off.
///
/// A switch from [`Off`](Self::Off) to a response starts the filter from silence, at the
/// cutoff and Q the controls hold; a switch between the two responses keeps the filter's
/// state, which both read.
///
/// A stepped param ([`UnitParam::KeyFilter`](crate::UnitParam::KeyFilter)): its step is the
/// variant's position in declaration order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum KeyFilter {
    /// The detector hears the key as it is, and the filter is not run.
    #[default]
    Off,
    /// A 12 dB per octave high-pass: the key below the cutoff is attenuated.
    HighPass,
    /// A band-pass around the cutoff, the state-variable filter's constant-skirt-gain
    /// form: its peak gain at the cutoff is `Q`.
    BandPass,
}
