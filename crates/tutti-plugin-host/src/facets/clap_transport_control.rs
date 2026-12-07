//! A CLAP instance's transport requests (`clap.transport-control`).

use super::Ability;
use crate::PluginHandle;
use tutti_derive::OpaqueDebug;
use tutti_plugin_ipc::IpcController;
use tutti_plugin_types::{
    AbilityId, Absent, Attached, PluginClass, TransportCells, TransportRequest,
};
use tutti_rt::{BellsHandle, Listener};
use tutti_units::Losses;

/// The ability to take a CLAP plugin's requests of the host's transport.
///
/// The requests wait in one ordered queue of [`TransportCells::CAPACITY`]; the
/// newest past it is refused and counted ([`ClapTransportFacet::overflow`]). The
/// app decides what each request does, and may do nothing.
#[derive(Debug, Clone, Copy)]
pub struct ClapTransportControl;

/// The taker's end of a CLAP plugin's transport requests: the queue, the bell
/// attached to it, and where the server counts what it refused. Dropping it
/// gives the ability back.
#[derive(OpaqueDebug)]
pub struct ClapTransportFacet {
    cells: TransportCells,
    listener: Listener,
    /// The plugin's server, when it runs in another process.
    served: Option<IpcController>,
}

impl Drop for ClapTransportFacet {
    fn drop(&mut self) {
        self.cells.detach();
    }
}

/// Whether the plugin's format has the extension: CLAP only. VST3, VST2 and AU
/// define no plugin-to-host transport request, and a plugin that could not be
/// classified offers none.
fn offered(class: &PluginClass) -> Result<(), Absent> {
    match class {
        PluginClass::Clap { .. } => Ok(()),
        PluginClass::Unknown
        | PluginClass::Vst2 { .. }
        | PluginClass::Vst3 { .. }
        | PluginClass::Au { .. } => Err(Absent::NotExpressible {
            ability: ClapTransportControl::ID,
            format: class.format_name(),
        }),
    }
}

impl Ability for ClapTransportControl {
    const ID: AbilityId = AbilityId::ClapTransportControl;
    type Facet = ClapTransportFacet;

    fn take(handle: &PluginHandle, bells: &BellsHandle) -> Result<ClapTransportFacet, Absent> {
        offered(&handle.descriptor().class)?;
        let (bell, listener) = bells.bell();
        let (cells, served) = handle
            .attach_transport(bell)
            .ok_or(Absent::Unbuilt(Self::ID))?
            .map_err(|Attached| Absent::Taken(Self::ID))?;
        Ok(ClapTransportFacet {
            cells,
            listener,
            served,
        })
    }
}

/// The requests that wait, oldest first, in the order the plugin made them:
/// none is merged. An iterator that ended yields again once the plugin makes
/// another request.
impl Iterator for ClapTransportFacet {
    type Item = TransportRequest;

    fn next(&mut self) -> Option<TransportRequest> {
        self.cells.pop()
    }
}

impl ClapTransportFacet {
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
            .served
            .as_ref()
            .map_or(Losses::NONE, IpcController::transport_refused);
        self.cells.refused() + served
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_plugin_types::{AuComponentType, Vst2Category, Vst3SubCategories};

    /// **The facet is present on CLAP and absent as not expressible on every other
    /// class**, each naming its format.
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
            "vst3",
        );
        absent(
            PluginClass::Vst2 {
                category: Vst2Category::default(),
            },
            "vst2",
        );
        absent(
            PluginClass::Au {
                component_type: AuComponentType::Effect,
            },
            "au",
        );
        absent(PluginClass::Unknown, "unknown");
    }
}
