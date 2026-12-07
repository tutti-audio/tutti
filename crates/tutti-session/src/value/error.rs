//! [`ValueError`], the one error of every value call.

use thiserror::Error;

use super::AnyTarget;

/// Why a value call (`set`, `get`) did not go through; nothing landed.
///
/// `at` is the position of the failing item in the call's argument, flattened
/// in order with an `Option`'s `None` counted, and the first failing item's
/// when several fail. It is 0 for [`ValueErrorKind::Closed`] and
/// [`ValueErrorKind::Reentrant`], which are the whole call's. `target` names
/// the item's key and kind when the call had one to name.
///
/// `K` is the session's key type: [`Values<K>`](crate::Values) and
/// [`Session<K>`](crate::Session) answer a `ValueError<K>`.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("value {at}: {kind}")]
pub struct ValueError<K> {
    /// The failing item's position in the call's argument.
    pub at: usize,
    /// The failing item's target.
    pub target: Option<AnyTarget<K>>,
    /// What went wrong.
    pub kind: ValueErrorKind,
}

/// What went wrong in a value call ([`ValueError::kind`]).
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ValueErrorKind {
    /// The target's node is not in the session's graph, or does not have the
    /// param.
    #[error("no such target")]
    NoSuchTarget,
    /// The session is gone: every owner of its value state has dropped.
    #[error("the session is gone")]
    Closed,
    /// The call was made from inside a `modify` closure, which holds the
    /// value lock.
    #[error("called from inside a modify")]
    Reentrant,
    /// A gesture's `Vec` of values is not one value per target.
    #[error("{values} values for {targets} targets")]
    Mismatched {
        /// How many targets the gesture was opened over at this position.
        targets: usize,
        /// How many values the call gave.
        values: usize,
    },
    /// The target refused the value.
    #[error(transparent)]
    Refused(#[from] SetRefusal),
}

/// Why a target refused a value ([`ValueErrorKind::Refused`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SetRefusal {
    /// A float target was given a NaN or an infinity.
    #[error("the value is not a finite number")]
    NotFinite,
    /// A finite value outside the range the target takes.
    #[error("the value is outside the target's range")]
    OutOfRange,
    /// A node's mode or mix needs a pass, and the node has none: its buses do
    /// not say where its input goes when it does not run, so a bypass or a
    /// blend would be a guess.
    #[error(transparent)]
    Unplaced(#[from] tutti_graph::PassError),
    /// The call names one target in two value types (a plugin parameter as a
    /// position and in a unit), so its writes have no one value to land.
    #[error("the call names one target in two value types")]
    MixedValueTypes,
    /// A plugin's parameter refused the write.
    #[cfg(feature = "plugin")]
    #[error(transparent)]
    Plugin(#[from] PluginParamRefusal),
    /// A strip's cell is addressed past the device's width.
    #[error("output {output:?} is past the {device:?} device")]
    OutputPast {
        /// The refused output.
        output: tutti_buffers::ChannelIndex,
        /// The device's width.
        device: tutti_buffers::ChannelLayout,
    },
    /// The output policy has no place on the main output and the device.
    #[error(transparent)]
    OutputPolicy(#[from] crate::OutputPolicyError),
    /// The MIDI policy has no place on the session's MIDI layer.
    #[cfg(feature = "midi-hardware")]
    #[error(transparent)]
    MidiPolicy(#[from] crate::MidiPolicyError),
}

/// Why a plugin's parameter refused a call ([`SetRefusal::Plugin`], and the
/// lookups of [`PluginParams`](crate::PluginParams)).
#[cfg(feature = "plugin")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum PluginParamRefusal {
    /// The plugin's parameters have not been read yet (the read at load was
    /// not answered yet). The session asks for the read
    /// again and applies its answer in a later update.
    #[error("the plugin's parameters have not been read yet")]
    NotRead,
    /// The plugin declares no parameter with this id, or stopped declaring it
    /// (a rescan landed).
    #[error("the plugin declares no parameter {0}")]
    UnknownParam(tutti_units::ParamId),
    /// The parameter is declared read-only.
    #[error("parameter {0} is read-only")]
    ReadOnly(tutti_units::ParamId),
    /// The plugin is lost (crashed or gone), so the write to this parameter
    /// was not stored.
    #[error("the plugin is lost: parameter {0} was not written")]
    Lost(tutti_units::ParamId),
    /// A served plugin's parameter list changed and the new one is not read
    /// yet, so the write to this parameter was not stored: ask again.
    #[error("the plugin's parameter list is being read again: parameter {0} was not written")]
    Unanswered(tutti_units::ParamId),
    /// The parameter's declaration no longer reads as the target's unit.
    #[error(transparent)]
    Unit(#[from] UnitError),
    /// A MIDI map names one channel and source twice.
    #[error("the MIDI map names channel {channel:?} and {message:?} twice")]
    DuplicateMidiEntry {
        /// The channel both entries name; `None` is any channel.
        channel: Option<tutti_ump::MidiChannel>,
        /// The message both entries name.
        message: tutti_plugin_types::MidiSource,
    },
}

/// Why a plugin parameter is not a target in a tutti unit
/// ([`PluginParam::unit`](crate::PluginParam::unit)), or no longer is: the
/// plugin's declaration is read at every write, so a rescan can end it.
#[cfg(feature = "plugin")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum UnitError {
    /// The parameter has no map from position to plain value the host can
    /// compute (the plugin defines it, as every VST3 parameter does), or
    /// declares no unit.
    #[error("parameter {0} declares no unit or no map to its plain value")]
    NoUnit(tutti_units::ParamId),
    /// The parameter's declared unit is not one the asked type reads.
    #[error("parameter {id} measures {declared:?}, which {wanted} does not read")]
    UnitMismatch {
        /// The parameter.
        id: tutti_units::ParamId,
        /// The unit it declares.
        declared: tutti_plugin_types::ParamUnit,
        /// The type asked for.
        wanted: &'static str,
    },
    /// The parameter's declared range holds values the asked type cannot
    /// (a bipolar percentage as a `Mix`), so its read would not be total.
    #[error("the range parameter {id} declares in {declared:?} holds values {wanted} cannot")]
    RangeUnfit {
        /// The parameter.
        id: tutti_units::ParamId,
        /// The unit it declares.
        declared: tutti_plugin_types::ParamUnit,
        /// The type asked for.
        wanted: &'static str,
    },
}
