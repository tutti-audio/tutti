//! What a plugin offers beyond the neutral surface, and why it may not.
//!
//! An ability is one thing a format's plugin can do that the others cannot
//! (CLAP's transport requests). The app asks a loaded plugin for it as a
//! facet, and a plugin that cannot give it answers [`Absent`], saying which
//! of four reasons it is: its format cannot express the ability, its format is
//! not known, the ability has its one taker already, or the hosting built
//! nothing to carry it.

use crate::PluginFormat;
use std::sync::Arc;
use tutti_rt::{Bell, Mutex};

/// An ability a plugin may offer: the name an [`Absent`] answer carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum AbilityId {
    /// A CLAP instance's transport requests (`clap.transport-control`).
    #[error("clap.transport-control")]
    ClapTransportControl,
}

/// Why a plugin gave no facet of an ability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Absent {
    /// The plugin's format has no such thing: the extension is not
    /// expressible in it.
    #[error("{ability} is not expressible in the {format} format")]
    NotExpressible {
        /// What was asked.
        ability: AbilityId,
        /// The plugin's format.
        format: PluginFormat,
    },
    /// The plugin was never classified into a format, so whether its format
    /// has the ability is not known.
    #[error("the plugin has no known format, so {0} cannot be offered")]
    Unclassified(AbilityId),
    /// A facet of the ability is alive: it has one taker, and the taker has
    /// not dropped it.
    #[error("{0} has a facet alive already")]
    Taken(AbilityId),
    /// The plugin's format has the ability, and the hosting that loaded the
    /// plugin built nothing to carry it.
    #[error("the hosting built no {0}")]
    Unbuilt(AbilityId),
}

/// A bell was attached to a [`BellSlot`] already.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a bell is attached already")]
pub struct Attached;

/// The one bell a facet's taker listens on, which the host rings when what the
/// facet takes has grown.
///
/// A clone is another handle to the same slot. The ringers are the control
/// side's: the pump of an in-process plugin and the bridge's listener of a
/// served one. The audio thread never reaches it, so it holds a lock.
#[derive(Debug, Clone, Default)]
pub struct BellSlot(Arc<Mutex<Option<Bell>>>);

impl BellSlot {
    /// Makes `bell` the one [`ring`](Self::ring) rings.
    ///
    /// # Errors
    ///
    /// [`Attached`] while a bell is attached: a slot has one taker, until
    /// [`detach`](Self::detach).
    pub fn attach(&self, bell: Bell) -> Result<(), Attached> {
        let mut slot = self.0.lock();
        if slot.is_some() {
            return Err(Attached);
        }
        *slot = Some(bell);
        Ok(())
    }

    /// Ends the taker's attachment. Drops the bell: control side.
    pub fn detach(&self) {
        let bell = self.0.lock().take();
        drop(bell);
    }

    /// Rings the attached bell, if any.
    pub fn ring(&self) {
        if let Some(bell) = &*self.0.lock() {
            bell.ring();
        }
    }
}
