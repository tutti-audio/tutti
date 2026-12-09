//! [`Handled`]: the sampler nodes whose controls `Session::handle` reaches.

#[cfg(feature = "sampler")]
use tutti_buffers::Float;
#[cfg(feature = "sampler")]
use tutti_graph_node::IntoNode;

/// The sampler nodes whose controls are a handle with commands:
/// `Session::handle` reaches it by key. Sealed to the
/// two nodes (`VoiceNode`, whatever its drive, and `DiskVoice`) whose commands are not yet targets.
/// A `VoicePool` is not one: its table is a target, and its readings are
/// `Session::stream_hold`,
/// `Session::pool_drops` and
/// `Session::pool_spares`, which hand out no controls (they
/// would be a second writer of the table).
#[cfg(feature = "sampler")]
pub trait Handled<F: Float = f32>:
    IntoNode<F, Controls: Send + 'static> + Send + 'static + sealed::Sealed
{
}

#[cfg(feature = "sampler")]
mod sealed {
    use tutti_sampler::{DiskVoice, SamplerFloat, VoiceDrive, VoiceNode};

    pub trait Sealed {}
    impl<F: SamplerFloat, D: VoiceDrive> Sealed for VoiceNode<F, D> {}
    impl<F: SamplerFloat> Sealed for DiskVoice<F> {}
}

#[cfg(feature = "sampler")]
impl<F: tutti_sampler::SamplerFloat, D: tutti_sampler::VoiceDrive> Handled<F>
    for tutti_sampler::VoiceNode<F, D>
{
}
#[cfg(feature = "sampler")]
impl<F: tutti_sampler::SamplerFloat> Handled<F> for tutti_sampler::DiskVoice<F> {}
