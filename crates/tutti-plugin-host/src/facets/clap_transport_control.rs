//! A CLAP instance's transport requests (`clap.transport-control`).

use super::{Ability, Door};
use crate::control_handle::TransportLine;
use tutti_derive::OpaqueDebug;
use tutti_plugin_types::{
    AbilityId, Absent, Attached, BellSlot, PluginClass, PluginFormat, TransportCells,
    TransportRequest,
};
use tutti_rt::{Listener, Tally};
use tutti_units::Losses;

/// The ability to take a CLAP plugin's requests of the host's transport: the
/// operations of its [`Facet`](super::Facet).
///
/// The requests wait in one ordered queue of [`TransportCells::CAPACITY`], and
/// are the facet's items, oldest first, in the order the plugin made them: none
/// is merged. The newest past the capacity is refused and counted
/// ([`overflow`](Self::overflow)). The app decides what each request does, and
/// may do nothing.
#[derive(OpaqueDebug)]
pub struct ClapTransportControl {
    cells: TransportCells,
    /// The slot the facet's bell is in, detached at the drop.
    slot: BellSlot,
    listener: Listener,
    /// The requests the plugin's server refused, when it runs in another
    /// process. It keeps no connection to the server.
    served_refused: Option<Tally<u64>>,
}

/// Whether the plugin's format has the extension: CLAP only. VST3, VST2 and AU
/// define no plugin-to-host transport request, and a plugin that could not be
/// classified has no format to say.
fn offered(class: &PluginClass) -> Result<(), Absent> {
    let ability = ClapTransportControl::ID;
    match class.format() {
        Some(PluginFormat::Clap) => Ok(()),
        Some(format) => Err(Absent::NotExpressible { ability, format }),
        None => Err(Absent::Unclassified(ability)),
    }
}

impl Ability for ClapTransportControl {
    const ID: AbilityId = AbilityId::ClapTransportControl;

    fn take(door: Door<'_>) -> Result<Self, Absent> {
        offered(door.class)?;
        let (bell, listener) = door.bells.bell();
        let TransportLine {
            cells,
            slot,
            served_refused,
        } = door
            .hosting
            .attach_transport(bell)
            .ok_or(Absent::Unbuilt(Self::ID))?
            .map_err(|Attached| Absent::Taken(Self::ID))?;
        Ok(Self {
            cells,
            slot,
            listener,
            served_refused,
        })
    }
}

/// Dropping the operations detaches the bell, which gives the ability back.
impl Drop for ClapTransportControl {
    fn drop(&mut self) {
        self.slot.detach();
    }
}

impl Iterator for ClapTransportControl {
    type Item = TransportRequest;

    fn next(&mut self) -> Option<TransportRequest> {
        self.cells.pop()
    }
}

impl ClapTransportControl {
    /// Resolves when a request waits to be taken (the next item of the iterator): at
    /// once if one waits already, otherwise when the plugin makes one.
    pub async fn changed(&mut self) {
        while self.cells.is_empty() {
            self.listener.rung().await;
        }
    }

    /// The requests refused at a full queue, cumulative: the client's queue and,
    /// for a plugin in another process, the server's.
    #[must_use]
    pub fn overflow(&self) -> Losses {
        let served = self
            .served_refused
            .as_ref()
            .map_or(Losses::NONE, |told| Losses::refused(told.get()));
        self.cells.refused() + served
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_plugin_types::{AuComponentType, Vst2Category, Vst3SubCategories};

    /// **The facet is present on CLAP and absent as not expressible on every other
    /// class**, each naming its format, and an unclassified plugin answers `Unclassified`.
    /// Spec: tutti.ext-clap-transport-control.model#1
    #[test]
    fn only_a_clap_plugin_offers_transport_requests() {
        assert_eq!(
            offered(&PluginClass::Clap {
                features: Vec::new()
            }),
            Ok(())
        );
        let absent = |class: PluginClass, format| {
            assert_eq!(
                offered(&class),
                Err(Absent::NotExpressible {
                    ability: AbilityId::ClapTransportControl,
                    format,
                })
            );
        };
        absent(
            PluginClass::Vst3 {
                category: Vst3SubCategories::parse("Fx"),
            },
            PluginFormat::Vst3,
        );
        absent(
            PluginClass::Vst2 {
                category: Vst2Category::default(),
            },
            PluginFormat::Vst2,
        );
        absent(
            PluginClass::Au {
                component_type: AuComponentType::Effect,
            },
            PluginFormat::AudioUnit,
        );
        assert_eq!(
            offered(&PluginClass::Unknown),
            Err(Absent::Unclassified(AbilityId::ClapTransportControl))
        );
    }
}
