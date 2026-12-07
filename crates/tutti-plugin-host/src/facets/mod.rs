//! Abilities beyond the neutral surface: what one format's plugin can do that
//! the others cannot, taken by the app as a facet.
//!
//! [`PluginHandle::facet`] asks a handle for an [`Ability`]. A plugin that
//! cannot give it answers [`Absent`], saying whether its format has no such
//! thing, whether the ability has its one taker already, or whether the hosting
//! built nothing to carry it. The facet is the taker's end: dropping it gives
//! the ability back.

mod clap_transport_control;

pub use clap_transport_control::{ClapTransportControl, ClapTransportFacet};

use crate::PluginHandle;
use tutti_plugin_types::{AbilityId, Absent};
use tutti_rt::BellsHandle;

/// One thing a plugin can be asked to do, named by its type: what
/// [`PluginHandle::facet`] takes.
pub trait Ability {
    /// The name an [`Absent`] answer carries.
    const ID: AbilityId;

    /// The taker's end of the ability: alive until dropped, which gives the
    /// ability back.
    type Facet: Send;

    /// Takes the ability from `handle`, with a bell of `bells` that its events
    /// ring.
    ///
    /// # Errors
    ///
    /// [`Absent`] when the handle's plugin gives no facet of it.
    fn take(handle: &PluginHandle, bells: &BellsHandle) -> Result<Self::Facet, Absent>;
}

impl PluginHandle {
    /// The plugin's `A` ability, for the app to take: `bells` makes the bell
    /// the facet waits on.
    ///
    /// # Errors
    ///
    /// [`Absent::NotExpressible`] when the plugin's format has no `A`,
    /// [`Absent::Taken`] while a facet of `A` of this plugin lives, and
    /// [`Absent::Unbuilt`] when the hosting built nothing to carry it.
    pub fn facet<A: Ability>(&self, bells: &BellsHandle) -> Result<A::Facet, Absent> {
        A::take(self, bells)
    }
}

#[cfg(test)]
mod tests;
