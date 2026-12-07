//! Where the mix lands: the format the main output is heard in and the main output's channels
//! to the device's.
//!
//! The routing is composed into the one fold per `(MainOutputId, device)` pair the
//! callback applies ([`Routing::fold`]); the output gains are the stage after
//! it, whose changes ramp over the declick length
//! ([`declick_frames`](tutti_graph_node::declick_frames)) instead of swapping folds.

use tutti_buffers::{ChannelLayout, ChannelSet, ChannelTopology, MAX_CHANNELS};
use tutti_buffers::{Float, Fold, FoldError, FoldLevels};

/// The device channel each channel of what is heard goes to.
///
/// [`identity`](Self::identity), the default, sets no map: the main output reaches the
/// device by speaker, into the device's topology (the identity wherever the two
/// match). A [`channels`](Self::channels) map is by index: heard channel `c`
/// is device output `to[c]`, and an output nothing is sent to is silent. Two
/// channels may not share an output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutputMap(Option<Box<[usize]>>);

/// Why an [`OutputMap`] was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum OutputMapError {
    /// A map of no channels.
    #[error("an output map needs at least one channel")]
    Empty,
    /// Two heard channels sent to one output.
    #[error("heard channels {first} and {second} are both sent to output {output}")]
    Shared {
        /// The output both are sent to.
        output: usize,
        /// The lower channel.
        first: usize,
        /// The higher channel.
        second: usize,
    },
    /// An output the engine has no channel for.
    #[error("output {output} is past the {MAX_CHANNELS} channels the engine renders")]
    Past {
        /// The refused output.
        output: usize,
    },
}

impl OutputMap {
    /// No map: the main output reaches the device by speaker.
    #[must_use]
    pub fn identity() -> Self {
        Self(None)
    }

    /// Heard channel `c` goes to output `to[c]`.
    ///
    /// # Errors
    ///
    /// [`OutputMapError`] for no channels, an output shared by two channels,
    /// or an output past the engine's width.
    pub fn channels(to: impl IntoIterator<Item = usize>) -> Result<Self, OutputMapError> {
        let to: Box<[usize]> = to.into_iter().collect();
        if to.is_empty() {
            return Err(OutputMapError::Empty);
        }
        for (second, &output) in to.iter().enumerate() {
            if output >= MAX_CHANNELS {
                return Err(OutputMapError::Past { output });
            }
            if let Some(first) = to[..second].iter().position(|&o| o == output) {
                return Err(OutputMapError::Shared {
                    output,
                    first,
                    second,
                });
            }
        }
        Ok(Self(Some(to)))
    }

    /// The output each heard channel goes to, or `None` for the identity (by
    /// speaker).
    #[must_use]
    pub fn targets(&self) -> Option<&[usize]> {
        self.0.as_deref()
    }
}

/// Why a routing has no fold on a pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RoutingError {
    /// The main output cannot be folded into the monitor format, or what is heard into
    /// the device.
    #[error(transparent)]
    Fold(#[from] FoldError),
    /// The map names a channel count other than what is heard.
    #[error("the map names {map} channels and {heard:?} are heard")]
    MapWidth {
        /// The channels the map names.
        map: usize,
        /// The width of what is heard (the monitor format, or the main output).
        heard: ChannelLayout,
    },
    /// The map sends a channel to an output the device does not have.
    #[error("the map sends a channel to output {output} of a {device:?} device")]
    MapPast {
        /// The refused output.
        output: usize,
        /// The device's width.
        device: ChannelLayout,
    },
}

/// The main output's way to the device: the format it is heard in, the map, and the
/// levels the monitor fold takes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Routing {
    /// The format the main output is heard in; `None` is the main output's own.
    pub monitor: Option<ChannelTopology>,
    /// The device channel each heard channel goes to.
    pub map: OutputMap,
    /// The downmix levels of the fold into `monitor`.
    pub levels: FoldLevels,
}

impl Routing {
    /// The one fold from `main_output` into the `device`: main output to
    /// monitor, then the map's routing or else the fold by speaker into the
    /// device's topology (a device wider than a topology holds has none:
    /// unassigned channels, taken by index), composed as one matrix
    /// ([`Fold::then`]).
    ///
    /// # Errors
    ///
    /// [`RoutingError`] naming what has no place: the monitor fold, the map's
    /// width or outputs, or the fold into the device.
    pub fn fold<F: Float>(
        &self,
        main_output: &ChannelTopology,
        device: &ChannelSet,
    ) -> Result<Fold<F>, RoutingError> {
        let device_width = device.width();
        let heard = self.monitor.as_ref().unwrap_or(main_output);
        let to_heard = match &self.monitor {
            Some(monitor) => Some(
                Fold::to_channels(&ChannelSet::from(*main_output), &ChannelSet::from(*monitor))
                    .levels(self.levels)
                    .build()?,
            ),
            None => None,
        };
        let to_device = match self.map.targets() {
            None => Fold::to_channels(&ChannelSet::from(*heard), device).build()?,
            Some(to) => {
                if to.len() != usize::from(heard.width().count()) {
                    return Err(RoutingError::MapWidth {
                        map: to.len(),
                        heard: heard.width(),
                    });
                }
                if let Some(&output) = to.iter().find(|&&o| o >= usize::from(device_width.count()))
                {
                    return Err(RoutingError::MapPast {
                        output,
                        device: device_width,
                    });
                }
                Fold::route(heard.width(), device_width, to)?
            }
        };
        match to_heard {
            Some(first) => first
                .then(&to_device)
                .map_err(|e| RoutingError::Fold(FoldError::Buffer(e))),
            None => Ok(to_device),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_buffers::Bed;

    /// A map is a list of distinct outputs.
    #[test]
    fn a_map_names_distinct_outputs() {
        assert_eq!(OutputMap::channels([]), Err(OutputMapError::Empty));
        assert_eq!(
            OutputMap::channels([3, 1, 3]),
            Err(OutputMapError::Shared {
                output: 3,
                first: 0,
                second: 2
            })
        );
        assert_eq!(
            OutputMap::channels([MAX_CHANNELS]),
            Err(OutputMapError::Past {
                output: MAX_CHANNELS
            })
        );
        assert_eq!(
            OutputMap::channels([2, 5]).unwrap().targets(),
            Some(&[2, 5][..])
        );
        assert_eq!(OutputMap::identity().targets(), None);
    }

    /// A routing names what it broke on: the map's width against what is heard,
    /// the map's outputs against the device.
    #[test]
    fn a_routing_names_the_map_it_breaks_on() {
        let five_one = Bed::Surround51.topology();
        let stereo = Bed::Stereo.topology();
        let (five_set, stereo_set) = (ChannelSet::from(five_one), ChannelSet::from(stereo));
        let routing = Routing {
            monitor: Some(stereo),
            map: OutputMap::channels([2, 3]).unwrap(),
            ..Routing::default()
        };
        // Two heard channels on a six-output device: fine.
        assert!(routing.fold::<f32>(&five_one, &five_set).is_ok());
        // On a stereo device output 3 does not exist.
        assert_eq!(
            routing.fold::<f32>(&five_one, &stereo_set).map(|_| ()),
            Err(RoutingError::MapPast {
                output: 2,
                device: ChannelLayout::STEREO
            })
        );
        // A map of three channels against a stereo monitor.
        let wide = Routing {
            map: OutputMap::channels([0, 1, 2]).unwrap(),
            ..routing
        };
        assert_eq!(
            wide.fold::<f32>(&five_one, &five_set).map(|_| ()),
            Err(RoutingError::MapWidth {
                map: 3,
                heard: ChannelLayout::STEREO
            })
        );
    }
}
