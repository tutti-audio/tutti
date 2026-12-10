//! The case a live controller reaches the plugin's own MIDI learn by, and its
//! oracle.

use super::{activated, main_thread, tick_until};
use crate::active::Pipeline;
use crate::spec::{self, Mode, Param};
use crate::{BLOCK, Format, Hosting, RendersHere, set_mode};
use tutti_fixtures::midi;
use tutti_graph_node::{Offset, UmpAt};
use tutti_plugin_types::{Lifecycle, Loaded, ProcessContext, Seat};
use tutti_ump::{Address, CCNumber, MidiChannel, MidiGroup};
use tutti_units::Samples;

/// The first controller of the case's first block, and the last, which a
/// plugin that keeps the last live controller ends on. Neither is
/// [`spec::LEARNED_CONTROLLER`].
const FIRST_OF_BLOCK: CCNumber = CCNumber::VOLUME;
const LAST_OF_BLOCK: CCNumber = CCNumber::PAN;

/// A live controller reaches the plugin's own MIDI learn: see
/// `live_controllers_reach_the_plugins_learn`.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: vst3.IMidiLearn.onLiveMIDIControllerInput, tutti.ext-vst3-midi-learn#3
pub fn the_plugins_own_midi_learn_is_told_every_live_controller<F: Format, H: Hosting<F>>() {
    if F::SURFACE.plugin_learn != spec::PluginLearn::Forwards {
        return;
    }
    let mut loaded = H::load();
    set_mode::<F, _>(&mut H::loaded_shell(&mut loaded), Mode::Silent);
    live_controllers_reach_the_plugins_learn::<F, _>(loaded, aux::<F, H>);
}

/// A block of live controllers alone tells a plugin hosted on the caller's thread
/// nothing: the plugin is told from the main thread, at the host's next tick.
///
/// # Panics
///
/// Panics when the plugin's `aux` has moved by the end of the block.
///
/// Spec: vst3.IMidiLearn.onLiveMIDIControllerInput, tutti.ext-vst3-midi-learn#3
pub fn a_block_alone_tells_the_plugins_learn_nothing<F: Format, H: RendersHere<F>>() {
    if F::SURFACE.plugin_learn != spec::PluginLearn::Forwards {
        return;
    }
    let mut loaded = H::load();
    set_mode::<F, _>(&mut H::loaded_shell(&mut loaded), Mode::Silent);
    let (mut lifecycle, _state, _hand) = activated(loaded);
    let default = aux::<F, H>(&mut lifecycle);
    assert_eq!(default, 0.25, "{}: aux starts at its default", F::NAME);
    render(
        &mut lifecycle,
        &mut Pipeline::default(),
        &[FIRST_OF_BLOCK, LAST_OF_BLOCK],
    );
    assert_eq!(
        aux::<F, H>(&mut lifecycle),
        default,
        "{}: the plugin is told from the main thread, not from the block",
        F::NAME
    );
}

/// The plugin's own value of `aux`, through the hosting.
fn aux<F: Format, H: Hosting<F>>(lifecycle: &mut Lifecycle<H::L>) -> f64 {
    let Lifecycle::Active { controller, .. } = lifecycle else {
        panic!("{}: the plugin is active", F::NAME);
    };
    H::own_value(controller, Param::Aux)
}

/// A block of `controllers`, each a live Control Change at the block's first
/// frame, through the active plugin's processor.
fn render<L: Loaded>(
    lifecycle: &mut Lifecycle<L>,
    pipeline: &mut Pipeline,
    controllers: &[CCNumber],
) {
    let Lifecycle::Active {
        seat: Seat::Held(processor),
        ..
    } = lifecycle
    else {
        panic!("the plugin is active and holds its processor");
    };
    let events: Vec<UmpAt> = controllers.iter().map(|&c| live(c)).collect();
    pipeline.render_blocks::<_, f32>(
        processor,
        &[vec![0.0; BLOCK], vec![0.0; BLOCK]],
        &[BLOCK],
        &ProcessContext::new().midi(&events),
    );
}

/// Every unmapped live controller of a block reaches a plugin that answers `IMidiLearn`,
/// from the main thread and no earlier than the host's next tick, whatever the
/// app does: the last controller of the block is the one the plugin ends on, and
/// the controller the plugin learns on ([`spec::LEARNED_CONTROLLER`]) changes its
/// map, which the app is told ([`Notice::MidiMapChanged`](tutti_plugin_types::Notice::MidiMapChanged))
/// and then reads as the spec's second table. A format with no such plugin
/// ([`spec::PluginLearn::NotApplicable`], [`spec::PluginLearn::Declined`]) returns.
///
/// `aux` reads the plugin's own value of `aux` through the hosting. A served
/// plugin forwards on its own main, which no call of this one orders, so it is
/// ticked for until it has been told.
///
/// # Panics
///
/// Panics when the plugin, the notice or the wiring disagrees with the spec.
fn live_controllers_reach_the_plugins_learn<F: Format, L: Loaded>(
    loaded: L,
    mut aux: impl FnMut(&mut Lifecycle<L>) -> f64,
) {
    if F::SURFACE.plugin_learn != spec::PluginLearn::Forwards {
        return;
    }
    let main = main_thread();
    let (mut lifecycle, mut state, mut hand) = activated(loaded);
    let default = aux(&mut lifecycle);
    assert_eq!(default, 0.25, "{}: aux starts at its default", F::NAME);

    let mut pipeline = Pipeline::default();

    // A block of controllers: none reaches the plugin from the block, and the
    // last of them is where it ends after the tick. None of them changes the map.
    render(
        &mut lifecycle,
        &mut pipeline,
        &[FIRST_OF_BLOCK, LAST_OF_BLOCK],
    );
    let last = f64::from(LAST_OF_BLOCK.get()) / 127.0;
    let told = tick_until(
        "the plugin to be told the block's last controller",
        &mut lifecycle,
        &mut state,
        &mut hand,
        |lifecycle, _| aux(lifecycle) == last,
    );
    assert!(
        !told,
        "{}: a controller the plugin does not learn on changes no map",
        F::NAME
    );

    // The controller it learns on: the plugin changes its map and the app is told.
    let learned = CCNumber::of(spec::LEARNED_CONTROLLER);
    render(&mut lifecycle, &mut pipeline, &[learned]);
    // Returns once the app has been told the map changed; the wait panics when
    // the notice never comes.
    tick_until(
        "the learned controller's change notice",
        &mut lifecycle,
        &mut state,
        &mut hand,
        |_, told| told,
    );
    assert_eq!(
        aux(&mut lifecycle),
        f64::from(spec::LEARNED_CONTROLLER) / 127.0,
        "{}: the learned controller reached the plugin",
        F::NAME
    );
    let spec::MidiTables::Declared { second, .. } = F::SURFACE.midi_tables else {
        panic!("{}: a plugin that learns declares tables", F::NAME);
    };
    let wiring = lifecycle.driven().expect("a plugin").wiring(main);
    assert_eq!(
        wiring.assignments,
        second,
        "{}: the table the app reads after the plugin's learn",
        F::NAME
    );
}

/// A Control Change `controller` on the first channel of Group 1, at the block's
/// first frame.
fn live(controller: CCNumber) -> UmpAt {
    let address = Address::new(MidiGroup::FIRST, MidiChannel::of(0));
    let ump = midi::cc(address, controller, 0x8000_0000);
    (Offset::of(Samples::new(0), Samples::new(BLOCK)), ump)
}
