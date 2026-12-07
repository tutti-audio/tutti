//! Virtual endpoints below alsa-lib 1.2.13, which has no call to record a UMP
//! Endpoint for the client: a port published without its record would be read as a
//! legacy port, so none is published.

use crate::InputProducerHandle;
use crate::error::{MidiHardwareError, Result};
use crate::virtual_endpoint::{EndpointBackend, VirtualProtocol, VirtualSpec};
use tutti_platform::Executor;

/// Why no virtual endpoint is published here.
const REASON: &str =
    "no virtual MIDI endpoints with this alsa-lib: publishing a UMP Endpoint needs alsa-lib 1.2.13";

/// Refuses: there is no endpoint to publish.
pub(crate) fn open(
    _executor: &Executor,
    _spec: &VirtualSpec,
    _producer: InputProducerHandle,
) -> Result<(Box<dyn EndpointBackend>, VirtualProtocol)> {
    Err(MidiHardwareError::Unsupported(REASON))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A virtual endpoint is refused with the error that names alsa-lib 1.2.13,
    /// and nothing is published.
    #[test]
    fn an_endpoint_is_refused_naming_the_alsa_lib_that_publishes() {
        let spec = VirtualSpec::new(
            tutti_ump::EndpointName::new("tutti-refused").unwrap(),
            tutti_fixtures::midi::device_identity(),
            None,
        );
        let inlets = tutti_midi_runtime::InputInlets::new(
            tutti_graph::EventCapacity::of(8),
            std::time::Duration::ZERO,
        );
        let ports = crate::HardwareMidiInputs::new(inlets);
        let producer = ports.open_input_port("virtual").0;
        let refused = open(&Executor::new(), &spec, producer);
        assert!(matches!(
            refused,
            Err(MidiHardwareError::Unsupported(reason)) if reason.contains("1.2.13")
        ));
    }
}
