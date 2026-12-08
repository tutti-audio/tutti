//! Abilities beyond the neutral surface: what one format's plugin can do that
//! the others cannot, taken by the app as a facet.
//!
//! [`PluginHandle::facet`] asks a handle for an [`Ability`]. A plugin that
//! cannot give it answers [`Absent`], saying whether its format has no such
//! thing, whether its format is not known, whether the ability has its one taker already, or whether the hosting
//! built nothing to carry it. The facet is the taker's end: dropping it gives
//! the ability back.

mod clap_transport_control;

pub use clap_transport_control::ClapTransportControl;

use crate::PluginHandle;
use crate::control_handle::Hosting;
use std::ops::{Deref, DerefMut};
use tutti_plugin_types::{AbilityId, Absent, PluginClass};
use tutti_rt::BellsHandle;

/// The plugin an [`Ability`] is taken from: what its class and its hosting
/// give, and the bells its facet waits on.
#[derive(Debug, Clone, Copy)]
pub struct Door<'a> {
    pub(crate) class: &'a PluginClass,
    pub(crate) hosting: &'a Hosting,
    pub(crate) bells: &'a BellsHandle,
}

/// One thing a plugin can be asked to do: the operations a [`Facet`] carries,
/// named by its type.
pub trait Ability: Send + Sized {
    /// The name an [`Absent`] answer carries.
    const ID: AbilityId;

    /// Takes the ability from the plugin at `door`, with a bell of its bells
    /// that the ability's events ring.
    ///
    /// # Errors
    ///
    /// [`Absent`] when the handle's plugin gives no facet of it.
    fn take(door: Door<'_>) -> Result<Self, Absent>;
}

/// The taker's end of an [`Ability`] of a plugin: its operations (through
/// `Deref`), alive until dropped. Dropping the operations gives the ability
/// back, so the next [`take`](Ability::take) may succeed.
#[derive(Debug)]
pub struct Facet<A> {
    ops: A,
}

impl<A> Deref for Facet<A> {
    type Target = A;

    fn deref(&self) -> &A {
        &self.ops
    }
}

impl<A> DerefMut for Facet<A> {
    fn deref_mut(&mut self) -> &mut A {
        &mut self.ops
    }
}

/// A facet of an ability that is a stream of items is the stream.
impl<A: Iterator> Iterator for Facet<A> {
    type Item = A::Item;

    fn next(&mut self) -> Option<A::Item> {
        self.ops.next()
    }
}

impl PluginHandle {
    /// The plugin's `A` ability, for the app to take: `bells` makes the bell
    /// the facet waits on.
    ///
    /// # Errors
    ///
    /// [`Absent::NotExpressible`] when the plugin's format has no `A`,
    /// [`Absent::Unclassified`] when the plugin has no known format,
    /// [`Absent::Taken`] while a facet of `A` of this plugin lives, and
    /// [`Absent::Unbuilt`] when the hosting built nothing to carry it.
    pub fn facet<A: Ability>(&self, bells: &BellsHandle) -> Result<Facet<A>, Absent> {
        A::take(Door {
            class: &self.descriptor().class,
            hosting: self.hosting(),
            bells,
        })
        .map(|ops| Facet { ops })
    }
}

#[cfg(test)]
mod tests;
