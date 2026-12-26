// The example of the README needs both features, and is a test.
#![cfg_attr(all(feature = "cpal", feature = "nodes"), doc = include_str!("../README.md"))]
#![cfg_attr(
    not(all(feature = "cpal", feature = "nodes")),
    doc = "An audio engine for apps that play and mix sound, here without some of its default features."
)]
#![forbid(unsafe_code)]

/// Views of audio in memory: samples, channels and blocks.
#[doc(inline)]
pub use tutti_buffers as buffers;
/// The graph: nodes, wires, and the renderer that runs them on the audio thread.
#[doc(inline)]
pub use tutti_graph as graph;
/// The nodes that make and change sound, for [`node`].
///
/// They are connected by wires that carry sound. Nodes for notes, clips, meters and plugins are not
/// here yet.
///
/// # Examples
///
/// A tone at half of full volume, rendered without a sound card:
///
/// ```
/// use tutti::graph::Samples;
/// use tutti::nodes::gain::{Gain, GainControls};
/// use tutti::nodes::oscillator::{Oscillator, OscillatorControls, OscillatorWave};
/// use tutti::units::{Amplitude, Db, Hz};
/// use tutti::{Key, Session, Speakers, buffers::ChannelMap, node, wire};
///
/// const TONE: Key<OscillatorControls> = Key::new(1);
/// const VOLUME: Key<GainControls> = Key::new(2);
///
/// let (session, mut offline) = Session::builder().offline()?;
/// session.patch((
///     node(TONE, OscillatorWave::Sine, |wave| {
///         Oscillator::new(*wave, Hz::new(440.0), Amplitude::UNITY)
///     }),
///     node(VOLUME, ChannelMap::MONO, |channels| Gain::new(*channels, Db::new(-6.0))),
///     wire(TONE, VOLUME),
///     wire(VOLUME, Speakers),
/// ))?;
/// let mut peak = 0.0_f32;
/// offline.render(Samples::new(4_800), |block| {
///     peak = block.plane(0).iter().fold(peak, |peak, value| peak.max(value.abs()));
/// });
/// assert!((peak - 0.5).abs() < 0.01);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[cfg(feature = "nodes")]
pub mod nodes {
    /// Playing a sound through a recorded room, cabinet or filter.
    #[doc(inline)]
    pub use tutti_nodes_convolution as convolution;
    /// Delays, chorus, flanger, vibrato and phaser.
    #[doc(inline)]
    pub use tutti_nodes_delay as delay;
    /// Waveshapers, tubes and bit crushers.
    #[doc(inline)]
    pub use tutti_nodes_distortion as distortion;
    /// Compressors, limiters and gates.
    #[doc(inline)]
    pub use tutti_nodes_dynamics as dynamics;
    /// Filters and equalizers.
    #[doc(inline)]
    pub use tutti_nodes_filter as filter;
    /// Gains, mixes and fades.
    #[doc(inline)]
    pub use tutti_nodes_gain as gain;
    /// A click on each beat.
    #[doc(inline)]
    pub use tutti_nodes_metronome as metronome;
    /// What moves the parameters of other nodes: slow waves, envelopes and automation.
    #[doc(inline)]
    pub use tutti_nodes_modulation as modulation;
    /// Effects with a moving wave in them: tremolo, auto-pan, ring modulator and frequency shifter.
    #[doc(inline)]
    pub use tutti_nodes_modulator as modulator;
    /// Oscillators, noise and wavetables.
    #[doc(inline)]
    pub use tutti_nodes_oscillator as oscillator;
    /// Modal and formant resonators.
    #[doc(inline)]
    pub use tutti_nodes_resonator as resonator;
    /// Reverbs.
    #[doc(inline)]
    pub use tutti_nodes_reverb as reverb;
    /// Pan, width, surround, and the conversion between channels.
    #[doc(inline)]
    pub use tutti_nodes_spatial as spatial;
    /// Denoiser, and effects on the spectrum.
    #[doc(inline)]
    pub use tutti_nodes_spectral as spectral;
    /// Sources that build a sound from parts: FM, additive, formants and grains.
    #[doc(inline)]
    pub use tutti_nodes_synthesis as synthesis;
}
/// The parameters of a node, and the list of them that a session saves.
///
/// `#[derive(Controls)]`, for the parameters of a node of your own, writes the name `tutti_param`.
/// It needs that crate in your `Cargo.toml`.
#[doc(inline)]
pub use tutti_param as param;
/// The session: an app says what should be heard, and the running graph follows.
#[doc(inline)]
pub use tutti_session as session;
/// The transport: play, stop, seek and loop on exact frames.
#[doc(inline)]
pub use tutti_timeline as timeline;
/// Quantities with a type of their own: hertz, decibels, beats, frames.
#[doc(inline)]
pub use tutti_units as units;

#[doc(inline)]
pub use tutti_session::{
    Applied, IntoPatch, Key, NoControls, NodeControls, Patch, Session, SessionBuilder, Speakers,
    Uncompared, Values, node, wire,
};
