//! The plugin arm of a patch: a [`PluginDecl`](crate::PluginDecl) is a node over
//! a loaded plugin, which a patch checks before anything changes, and installs,
//! swaps or leaves as the plugin's identity says.
//!
//! The plan builds nothing: the plugin's node is bound over an instance that is
//! taken once, at the commit, through the one entry a plugin has
//! (`Session::install_plugin`). A refused patch leaves the install in its slot.

use std::collections::BTreeMap;

use thiserror::Error;
use tutti_graph::{NodeKey, Shape};
use tutti_plugin_types::{ParamAccess, ParameterInfo, PluginRole};
use tutti_units::{Normalized, ParamId};

use super::section::Kind;
use super::{Fate, Kept, PatchError, Patched, PlannedNode, Stored};
use crate::apply::Cut;
use crate::format::Sealed;
use crate::patch::{
    Body, Declaration, Declarations, HoldsPlugin, IntoPatch, ModDecls, PluginHeld,
    Sealed as PatchSealed,
};
use crate::{AnyAssign, AnyPlugin, AppKey, Clock, Graph, Key, KeyError, Session};

/// Why a [`PluginDecl`](crate::PluginDecl) refuses a patch. Nothing is changed,
/// and the plugin is not taken: it is declared again by a patch that is clean.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum PluginPatchError<K> {
    /// One loaded plugin is declared under two keys in one patch.
    #[error("one plugin is declared under both {first:?} and {second:?}")]
    DeclaredTwice {
        /// The key declared first.
        first: K,
        /// The key declared again with the same plugin.
        second: K,
    },
    /// A node took the plugin already, or its node was removed: a plugin is in
    /// one node for as long as it is open.
    #[error(
        "the plugin declared under {key:?} is spent, or its node is gone; load the plugin again"
    )]
    Spent {
        /// The key the plugin is declared under.
        key: K,
    },
    /// The plugin is lost: its server died before it had a node.
    #[error("the plugin declared under {key:?} is lost")]
    Lost {
        /// The key the plugin is declared under.
        key: K,
    },
    /// Another session loaded the plugin.
    #[error("the plugin declared under {key:?} was loaded by another session")]
    Stale {
        /// The key the plugin is declared under.
        key: K,
    },
    /// The plugin lists no parameter of this id.
    #[error("the plugin declared under {key:?} lists no parameter {id:?}")]
    NoSuchParam {
        /// The key the plugin is declared under.
        key: K,
        /// The declared parameter.
        id: ParamId,
    },
    /// The plugin lists the parameter read-only.
    #[error("the plugin declared under {key:?} lists parameter {id:?} read-only")]
    ParamReadOnly {
        /// The key the plugin is declared under.
        key: K,
        /// The declared parameter.
        id: ParamId,
    },
    /// The plugin is declared an instrument and its format says it is something
    /// else.
    #[error(
        "the plugin declared under {key:?} is played as an instrument but declares itself {role:?}"
    )]
    NotInstrument {
        /// The key the plugin is declared under.
        key: K,
        /// What the plugin's format says it is.
        role: PluginRole,
    },
    /// The plugin is declared an instrument and has no main output bus of two
    /// channels for a strip to read.
    #[error(
        "the plugin declared under {key:?} is played as an instrument but has no main output bus of two channels"
    )]
    NoMainPair {
        /// The key the plugin is declared under.
        key: K,
    },
    /// The plugin has a live input, whose keys play it beside an instrument's
    /// queue: the app drops the live input, then declares the plugin played.
    #[error(
        "the plugin declared under {key:?} has a live input and cannot be played as an instrument"
    )]
    LiveInput {
        /// The key the plugin is declared under.
        key: K,
    },
}

/// A declared plugin is part of a patch over an `f32` graph: a plugin format is
/// `f32` at its FFI.
impl<K> IntoPatch<K, Graph<f32>> for crate::PluginDecl<K> {
    fn add_to(self, patch: &mut Declarations<K, Graph<f32>>, _: PatchSealed) {
        patch.nodes.push(self.declaration());
    }
}

impl PluginHeld {
    /// The shape the node over this plugin has, from the ports the plugin
    /// reports: what a wire of the patch is checked against before the node
    /// exists.
    pub(super) fn shape(&self) -> Shape {
        self.loaded
            .shape()
            .expect("a plugin a patch adds is in its slot: the check refused a spent one")
    }

    /// Whether `other` declares this plugin: the same instance.
    pub(crate) fn is_plugin_of(&self, other: &Self) -> bool {
        self.loaded.is(&other.loaded)
    }

    /// Whether the plugin's record retired: no node holds it.
    pub(crate) fn is_closed(&self) -> bool {
        self.loaded.is_closed()
    }
}

/// The first two ports of the main output bus of `shape`: the pair a strip
/// reads, `None` for a shape with no main output bus or one narrower than two
/// channels.
fn main_pair(shape: &Shape) -> Option<[u16; 2]> {
    let (first, width) = shape.buses_out().main_span()?;
    if width < 2 {
        return None;
    }
    let first = u16::try_from(first).ok()?;
    Some([first, first.checked_add(1)?])
}

/// The pair a strip reads from a plugin played as an instrument: its main
/// output bus's first two ports.
///
/// # Errors
///
/// [`PluginPatchError::NotInstrument`] for a plugin whose format says it is not
/// one, [`PluginPatchError::NoMainPair`] for a shape with no such bus.
fn instrument_pair<K: Clone>(
    key: &K,
    role: PluginRole,
    shape: &Shape,
) -> Result<[u16; 2], PluginPatchError<K>> {
    if role != PluginRole::Instrument {
        return Err(PluginPatchError::NotInstrument {
            key: key.clone(),
            role,
        });
    }
    main_pair(shape).ok_or_else(|| PluginPatchError::NoMainPair { key: key.clone() })
}

/// Refuses a declared parameter (an initial, or an end of a route, a range or an
/// automation) the plugin does not list or lists read-only.
fn check_params<K: Clone>(
    key: &K,
    ids: impl Iterator<Item = ParamId>,
    listed: &[ParameterInfo],
) -> Result<(), PluginPatchError<K>> {
    for id in ids {
        match listed
            .iter()
            .find(|info| info.id() == id)
            .map(ParamAccess::of)
        {
            None => {
                return Err(PluginPatchError::NoSuchParam {
                    key: key.clone(),
                    id,
                });
            }
            Some(ParamAccess::ReadOnly) => {
                return Err(PluginPatchError::ParamReadOnly {
                    key: key.clone(),
                    id,
                });
            }
            Some(ParamAccess::Writable | ParamAccess::Unreported) => {}
        }
    }
    Ok(())
}

impl<K: AppKey, C: Clock> Session<K, C> {
    /// The key of the plugin declared under `key`, for the calls that take a
    /// plugin's key: its presets, state, info and editor.
    ///
    /// # Errors
    ///
    /// [`KeyError`]: `Undeclared`, `OtherKind` (declared as
    /// a node built from a config) or `Gone` (its node was removed by hand).
    pub fn plugin_key(&self, key: &K) -> Result<Key<AnyPlugin>, KeyError<K>> {
        let Some(stored) = self.declared.nodes.get(key) else {
            return Err(KeyError::Undeclared(key.clone()));
        };
        if stored.declaration.body.plugin().is_none() {
            return Err(KeyError::OtherKind(key.clone()));
        }
        if !self.graph.contains(stored.node) {
            return Err(KeyError::Gone(key.clone()));
        }
        Ok(Key::new(stored.node))
    }

    /// Refuses what the declared plugins cannot be made of, with nothing taken:
    /// one plugin under two keys, a plugin a node took or whose node is gone, a
    /// plugin that is lost or another session's, and a declared parameter the
    /// plugin does not list or lists read-only. A parameter list that has not
    /// been read is not checked here: the commit counts what it cannot write.
    pub(super) fn check_plugins(
        &self,
        nodes: &[(K, Declaration<Graph<C::Float>>, Kind)],
        mods: &ModDecls<K>,
    ) -> Result<(), PatchError<K>> {
        let mut seen: Vec<(&PluginHeld, &K)> = Vec::new();
        for (key, declaration, kind) in nodes {
            let Body::Plugin(held) = &declaration.body else {
                continue;
            };
            let held = held.held();
            if let Some((_, first)) = seen.iter().find(|(known, _)| known.is_plugin_of(held)) {
                return Err(PatchError::Plugin(PluginPatchError::DeclaredTwice {
                    first: (*first).clone(),
                    second: key.clone(),
                }));
            }
            seen.push((held, key));
            let listed = match kind {
                // The node stays: its record's list is the plugin's now.
                Kind::Values => self.declared.nodes.get(key).and_then(|stored| {
                    let hosted = self.graph.plugins.get(&stored.node)?;
                    hosted
                        .mirror
                        .is_ready()
                        .then(|| hosted.mirror.descriptors().to_vec())
                }),
                Kind::Add | Kind::Readd | Kind::Swap => {
                    let spent = || PatchError::Plugin(PluginPatchError::Spent { key: key.clone() });
                    if held.loaded.is_spent() {
                        return Err(spent());
                    }
                    if held.loaded.is_of_another(Cut::of(self)) {
                        return Err(PatchError::Plugin(PluginPatchError::Stale {
                            key: key.clone(),
                        }));
                    }
                    if held.loaded.is_lost() {
                        return Err(PatchError::Plugin(PluginPatchError::Lost {
                            key: key.clone(),
                        }));
                    }
                    held.loaded.listed()
                }
            };
            if declaration.played.is_some() {
                self.check_played(key, held, *kind)?;
            }
            if let Some(listed) = listed {
                let ids = held
                    .initials
                    .iter()
                    .map(|&(id, _)| id)
                    .chain(mods.plugin_ids(key));
                check_params(key, ids, &listed).map_err(PatchError::Plugin)?;
            }
        }
        Ok(())
    }

    /// Refuses a plugin played as an instrument that is not one, has no main
    /// pair or has no event input, and a kept plugin that has a live input and is
    /// played now. A plugin a node already holds is read from its record, one
    /// still to be installed or swapped in from its load; a taken load was
    /// refused as spent before, so its shape and role are there.
    fn check_played(&self, key: &K, held: &PluginHeld, kind: Kind) -> Result<(), PatchError<K>> {
        let (shape, role) = match kind {
            Kind::Values => {
                let node = self.declared.nodes[key].node;
                let hosted = &self.graph.plugins[&node];
                let shape = self
                    .graph
                    .shape(node)
                    .expect("a kept plugin's node is in the graph");
                (shape, hosted.handle.descriptor().class.role())
            }
            Kind::Add | Kind::Readd | Kind::Swap => (
                held.shape(),
                held.loaded
                    .role()
                    .expect("a plugin a patch adds is in its slot: the check refused a spent one"),
            ),
        };
        instrument_pair(key, role, &shape).map_err(PatchError::Plugin)?;
        if matches!(kind, Kind::Values | Kind::Swap)
            && !self.declared.instruments.contains_key(key)
            && self.midi.feeds.has_live(key)
        {
            return Err(PatchError::Plugin(PluginPatchError::LiveInput {
                key: key.clone(),
            }));
        }
        Ok(())
    }

    /// Makes `key`'s node over a plugin match its declaration: installs the
    /// plugin through the session's one entry, swaps the node over to another
    /// plugin, or writes the initials that changed.
    pub(super) fn declare_plugin(
        &mut self,
        kept: &mut Kept<K, C::Float>,
        planned: PlannedNode<K, C::Float, Fate<Shape>>,
        patched: &mut Patched<K>,
        writes: &mut Vec<AnyAssign>,
    ) {
        let PlannedNode {
            key,
            declaration,
            plan: fate,
            parts,
            ..
        } = planned;
        let Body::Plugin(declared) = &declaration.body else {
            unreachable!("a plugin plan is made of a plugin declaration")
        };
        let held = declared.held();
        match fate {
            Fate::Add(shape) => {
                let node = <C::Float as Sealed>::install_declared(self, declared).erase();
                self.write_initials(node, &held.initials, writes);
                if let (Some(parts), Some(main)) = (parts, main_pair(&shape)) {
                    self.add_parts(kept, key.clone(), node, main, parts);
                }
                kept.nodes.insert(key, Stored::new(node, declaration));
            }
            Fate::Readd(shape) => {
                // Taking out a node that is gone finds nothing.
                if let Some(old) = kept.nodes.get(&key) {
                    if let Some(parts) = kept.instruments.remove(&key) {
                        self.take_out_parts(&parts, old.declaration.fading);
                    }
                    self.take_out(old);
                }
                let node = <C::Float as Sealed>::install_declared(self, declared).erase();
                self.write_initials(node, &held.initials, writes);
                if let (Some(parts), Some(main)) = (parts, main_pair(&shape)) {
                    self.add_parts(kept, key.clone(), node, main, parts);
                }
                patched.readded.push(key.clone());
                kept.nodes.insert(key, Stored::new(node, declaration));
            }
            Fate::Swap(shape) => {
                let old = kept.nodes.get_mut(&key).expect("a swap has its old node");
                match <C::Float as Sealed>::swap_declared(self, old.node, declared) {
                    Ok(()) => {
                        let (node, was) = (old.node, old.declaration.played);
                        self.write_initials(node, &held.initials, writes);
                        let main = main_pair(&shape);
                        self.keep_parts(kept, &key, node, main, parts, was, &declaration, writes);
                        let waits = self.graph.is_parked(node);
                        kept.swapped(&key, declaration, waits);
                        patched.rebuilt.push(key);
                    }
                    Err(refused) => patched.unconverged.push((key, refused)),
                }
            }
            Fate::Values => {
                let old = kept.nodes.get_mut(&key).expect("a kept key has its node");
                let before: BTreeMap<ParamId, Normalized> = old
                    .declaration
                    .body
                    .plugin()
                    .expect("a kept plugin node is declared by a plugin declaration")
                    .initials
                    .iter()
                    .copied()
                    .collect();
                let changed: Vec<_> = held
                    .initials
                    .iter()
                    .copied()
                    .filter(|(id, value)| before.get(id) != Some(value))
                    .collect();
                self.write_initials(old.node, &changed, writes);
                let (node, was) = (old.node, old.declaration.played);
                let main = self.graph.shape(node).and_then(|shape| main_pair(&shape));
                self.keep_parts(kept, &key, node, main, parts, was, &declaration, writes);
                kept.nodes
                    .get_mut(&key)
                    .expect("a kept key has its node")
                    .declaration = declaration;
            }
        }
    }

    /// Writes each of `initials` to the plugin at `node` through its record, which
    /// counts the ones the plugin no longer lists.
    fn write_initials(
        &self,
        node: NodeKey,
        initials: &[(ParamId, Normalized)],
        writes: &mut Vec<AnyAssign>,
    ) {
        if let Some(hosted) = self.graph.plugins.get(&node) {
            hosted.write_initials(node, initials, writes);
        }
    }
}

#[cfg(test)]
mod tests {
    use tutti_buffers::{ChannelLayout, ChannelTopology};
    use tutti_graph::{Bus, BusRole, Buses, EventInputPort};

    use super::super::check::event_input_of;
    use super::*;
    use crate::ConnectError;

    fn outputs(list: &[Bus]) -> Shape {
        Shape::buses(Buses::NONE, Buses::new(list).expect("few buses"))
    }

    fn bus(channels: u16, role: BusRole) -> Bus {
        let topology = ChannelTopology::unassigned(ChannelLayout::from(channels)).expect("a width");
        Bus::new(topology, role)
    }

    /// The pair is the first two ports of the main output bus, wherever it sits.
    #[test]
    fn the_pair_is_the_main_output_buss_first_two_ports() {
        let main = bus(2, BusRole::Main);
        let aux = bus(3, BusRole::Aux);
        assert_eq!(main_pair(&outputs(&[main])), Some([0, 1]));
        assert_eq!(main_pair(&outputs(&[aux, main])), Some([3, 4]));
        assert_eq!(
            main_pair(&outputs(&[aux, bus(6, BusRole::Main)])),
            Some([3, 4])
        );
    }

    /// A main bus narrower than two channels, or no main bus, has no pair.
    #[test]
    fn a_main_bus_narrower_than_two_or_missing_is_refused_by_name() {
        for shape in [
            outputs(&[bus(1, BusRole::Main)]),
            outputs(&[bus(2, BusRole::Aux)]),
            outputs(&[]),
        ] {
            assert_eq!(
                instrument_pair(&"fx", PluginRole::Instrument, &shape),
                Err(PluginPatchError::NoMainPair { key: "fx" })
            );
        }
    }

    /// A plugin that is not an instrument is refused for its role, before its
    /// buses are read.
    #[test]
    fn a_plugin_that_is_not_an_instrument_is_refused_for_its_role() {
        assert_eq!(
            instrument_pair(&"fx", PluginRole::Effect, &outputs(&[])),
            Err(PluginPatchError::NotInstrument {
                key: "fx",
                role: PluginRole::Effect
            })
        );
    }

    /// A played key whose shape has no event input is refused by name, the same
    /// error whichever body the key has: one judge over the shape.
    #[test]
    fn a_shape_with_no_event_input_is_refused_by_name_for_any_body() {
        let node = NodeKey::fresh();
        let shape = outputs(&[bus(2, BusRole::Main)]);
        assert_eq!(shape.event_in, 0, "the constructed shape takes no events");
        let refused = event_input_of(&"synth", node, &shape).expect_err("no event input");
        assert!(matches!(
            refused,
            PatchError::Wire {
                cause: ConnectError::NoSuchEventIn(port),
                ..
            } if port == EventInputPort::new(node, 0)
        ));
        let mut taking = shape;
        taking.event_in = 1;
        assert!(event_input_of(&"synth", node, &taking).is_ok());
    }
}
