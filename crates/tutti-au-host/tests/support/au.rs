//! One Audio Unit through the halves an activation splits it into, as one
//! value a test can hold.
//!
//! The product has no such type: a unit is an [`AuLoaded`] until
//! [`Loaded::activate`] splits it into an [`AuProcessor`] and an
//! [`AuController`], and [`Loaded::deactivate`] rejoins them. A test often wants
//! to say "this unit, initialized, now render" and move on, and many of them
//! then move it back and forth (a new rate, a new block ceiling, a render
//! mode). [`Au`] holds whichever state the unit is in, and derefs to the
//! [`AuLoaded`] (through the controller while active), so every inherent call of
//! the host is reachable on it. It adds only the transitions and the raw-slice
//! render calls, each of which is the host's own call on the half that owns it:
//! nothing here decides anything the host does not.

#![cfg(target_os = "macos")]

use std::cell::RefCell;
use std::ops::{Deref, DerefMut};

use coreaudio_sys::{AudioUnitRenderActionFlags, kAudioUnitErr_Uninitialized};
use tutti_au_ffi::{Element, Scope};
use tutti_au_host::offline::PushScratch;
use tutti_au_host::{AuComponentInfo, AuController, AuError, AuLoaded, AuProcessor, StreamConfig};
use tutti_buffers::{Float, InputOutput, Planes, PlanesMut};
use tutti_fixtures::main_thread;
use tutti_plugin_types::{
    Activation, ChannelTable, Control, Driven, Loaded, MaxBlock, PluginError, Prepare, RenderMode,
    SampleRate, StateUse, Writes,
};
use tutti_units::Samples;

enum State {
    Loaded(AuLoaded),
    Active {
        processor: Box<RefCell<AuProcessor>>,
        controller: AuController,
    },
    /// Only seen after an activation that could not hand the unit back.
    Gone,
}

/// A unit in whichever state it is in; see the module docs.
pub(crate) struct Au {
    state: State,
    /// What the next activation carries: the rate and block ceiling of the
    /// configuration the unit was built at, then whatever the test changed.
    prepare: Prepare,
}

fn refusal(error: PluginError) -> AuError {
    AuError::InvalidBuffer(error.to_string())
}

fn prepare_of(rate: SampleRate, block: u32) -> Prepare {
    Prepare::new(rate, MaxBlock::of(Samples::new(block as usize)))
}

impl Au {
    /// A unit at `rate`/`block`, not initialized. See [`AuLoaded::new`].
    pub(crate) fn new(
        component: tutti_au_host::component::AuComponentRef,
        rate: SampleRate,
        block: u32,
    ) -> tutti_au_host::Result<Self> {
        Ok(Self::of(AuLoaded::new(
            component,
            rate,
            block,
            &tutti_fixtures::detached_work(),
        )?))
    }

    /// [`new`](Self::new) with its drops handed to `work`, for a test that
    /// runs the collector itself.
    pub(crate) fn new_on(
        component: tutti_au_host::component::AuComponentRef,
        rate: SampleRate,
        block: u32,
        work: &tutti_plugin_types::MainWorkHandle,
    ) -> tutti_au_host::Result<Self> {
        Ok(Self::of(AuLoaded::new(component, rate, block, work)?))
    }

    /// See [`AuLoaded::new_with_config`].
    pub(crate) fn new_with_config(
        component: tutti_au_host::component::AuComponentRef,
        config: StreamConfig,
    ) -> tutti_au_host::Result<Self> {
        Ok(Self::of(AuLoaded::new_with_config(
            component,
            config,
            &tutti_fixtures::detached_work(),
        )?))
    }

    /// The shared test plugin's Audio Unit at `rate`/`block`, loaded the way a
    /// host loads an installed unit and not initialized.
    ///
    /// # Panics
    ///
    /// When the unit does not load or refuses the stream configuration.
    pub(crate) fn shared(rate: SampleRate, block: u32) -> Self {
        let loaded = AuLoaded::load(
            main_thread(),
            &tutti_fixtures::detached_work(),
            &tutti_plugin_types::PluginRef::new(
                tutti_fixtures::au_bundle(),
                tutti_shared_plugin::AU_ID
                    .parse()
                    .expect("the shared AU's id is an AU id"),
            ),
        )
        .expect("the shared AU loads");
        let mut au = Self::of(loaded);
        au.set_sample_rate(rate)
            .expect("the shared AU takes the rate");
        au.set_block_size(block)
            .expect("the shared AU takes the block size");
        au
    }

    /// A unit from a scan result, not initialized.
    pub(crate) fn from_info(
        info: &AuComponentInfo,
        rate: SampleRate,
        block: u32,
    ) -> tutti_au_host::Result<Self> {
        Self::new(info.component, rate, block)
    }

    fn of(loaded: AuLoaded) -> Self {
        let prepare = prepare_of(loaded.config().sample_rate, loaded.config().block_size);
        Self {
            state: State::Loaded(loaded),
            prepare,
        }
    }

    /// Whether the unit is initialized: split into its halves.
    pub(crate) fn is_initialized(&self) -> bool {
        matches!(self.state, State::Active { .. })
    }

    /// Activates at the current [`Prepare`]. No-op if already active. On a
    /// refusal the unit is as it was (loaded), unless it could not be handed
    /// back, which leaves it gone.
    pub(crate) fn initialize(&mut self) -> tutti_au_host::Result<()> {
        match std::mem::replace(&mut self.state, State::Gone) {
            State::Loaded(loaded) => match loaded.initialize(self.prepare) {
                Ok(Activation {
                    processor,
                    controller,
                    ..
                }) => {
                    self.state = State::Active {
                        processor: Box::new(RefCell::new(processor)),
                        controller,
                    };
                    Ok(())
                }
                Err((loaded, error)) => {
                    if let Some(loaded) = loaded {
                        self.state = State::Loaded(loaded);
                    }
                    Err(error)
                }
            },
            active @ State::Active { .. } => {
                self.state = active;
                Ok(())
            }
            State::Gone => panic!("the unit is gone"),
        }
    }

    /// Rejoins the halves. No-op if not initialized. A unit that will not
    /// uninitialize stays active.
    pub(crate) fn uninitialize(&mut self) -> tutti_au_host::Result<()> {
        match std::mem::replace(&mut self.state, State::Gone) {
            State::Active {
                processor,
                controller,
            } => match AuLoaded::deactivate(main_thread(), (*processor).into_inner(), controller) {
                Ok(loaded) => {
                    self.state = State::Loaded(loaded);
                    Ok(())
                }
                Err(stuck) => {
                    self.state = State::Active {
                        processor: Box::new(RefCell::new(stuck.processor)),
                        controller: stuck.controller,
                    };
                    Err(refusal(stuck.reason))
                }
            },
            loaded @ State::Loaded(_) => {
                self.state = loaded;
                Ok(())
            }
            State::Gone => panic!("the unit is gone"),
        }
    }

    /// Rejoins the halves, applies the stream configuration (the host's own
    /// step of an activation, whose refusal rolls itself back), and activates
    /// again if the unit was active. A refusal is reported as the host's error.
    fn restream(&mut self, rate: SampleRate, block: u32) -> tutti_au_host::Result<()> {
        let was_active = self.is_initialized();
        if was_active {
            self.uninitialize()?;
        }
        let result = self.reconfigure_stream(rate, block);
        if result.is_ok() {
            self.prepare = Prepare::new(rate, MaxBlock::of(Samples::new(block as usize)))
                .with_mode(self.prepare.mode());
        }
        if was_active {
            self.initialize()?;
        }
        result
    }

    /// A new sample rate: a rejected one leaves the unit on the rate it was on.
    pub(crate) fn set_sample_rate(&mut self, rate: SampleRate) -> tutti_au_host::Result<()> {
        let block = self.block_size();
        self.restream(rate, block)
    }

    /// A new block ceiling. Zero is refused.
    pub(crate) fn set_block_size(&mut self, frames: u32) -> tutti_au_host::Result<()> {
        if frames == 0 {
            return Err(AuError::InvalidBuffer(
                "block_size must be non-zero".to_string(),
            ));
        }
        let rate = self.sample_rate();
        self.restream(rate, frames)
    }

    /// Writes the render mode the way the host does: the next activation carries
    /// it. Returns whether *this unit* accepted the property.
    pub(crate) fn set_offline_render_bracketed(
        &mut self,
        offline: bool,
    ) -> tutti_au_host::Result<bool> {
        self.prepare = self.prepare.with_mode(if offline {
            RenderMode::Offline
        } else {
            RenderMode::Realtime
        });
        if self.is_initialized() {
            self.uninitialize()?;
            self.initialize()?;
        } else {
            // Not active: the unit takes the mode now, as the host's
            // `Driven::set_render_mode` does on a loaded one.
            let mode = self.prepare.mode();
            Driven::set_render_mode(&mut **self, main_thread(), mode);
        }
        Ok(self.render_mode_accepted())
    }

    fn uninitialized(function: &'static str) -> AuError {
        AuError::OsStatus {
            function,
            code: kAudioUnitErr_Uninitialized,
        }
    }

    /// See [`AuProcessor::render_planes`]; an uninitialized unit refuses.
    pub(crate) fn process(
        &mut self,
        input: &[&[f32]],
        output: &mut [&mut [f32]],
        num_frames: u32,
    ) -> tutti_au_host::Result<()> {
        match &self.state {
            State::Active { processor, .. } => {
                render(&mut processor.borrow_mut(), input, output, num_frames)
            }
            _ => Err(Self::uninitialized("Au::process")),
        }
    }

    /// See [`AuProcessor::render_planes`]; an uninitialized unit refuses.
    pub(crate) fn process_f64(
        &mut self,
        input: &[&[f64]],
        output: &mut [&mut [f64]],
        num_frames: u32,
    ) -> tutti_au_host::Result<()> {
        match &self.state {
            State::Active { processor, .. } => {
                render(&mut processor.borrow_mut(), input, output, num_frames)
            }
            _ => Err(Self::uninitialized("Au::process_f64")),
        }
    }

    /// Clears the unit's audio state. Legal before initialization too, where it
    /// is a no-op in practice (see `au_notification.rs`); while active the
    /// Processor's flush also restarts its render clock.
    pub(crate) fn reset(&mut self) -> tutti_au_host::Result<()> {
        match &self.state {
            State::Active { processor, .. } => processor.borrow_mut().flush(),
            _ => Ok(self.unit().reset(Scope::GLOBAL, Element::ZERO)?),
        }
    }

    /// See [`AuProcessor::send_midi`]. Only an active unit has the SysEx room
    /// and the render path; a loaded one takes nothing.
    pub(crate) fn send_midi(&self, events: &[tutti_graph_node::UmpAt]) {
        if let State::Active { processor, .. } = &self.state {
            processor.borrow_mut().send_midi(events);
        }
    }

    /// The protocol the active unit takes MIDI in; `None` before activation or
    /// for a legacy unit.
    pub(crate) fn midi_protocol(&self) -> Option<tutti_au_ffi::Wire> {
        match &self.state {
            State::Active { processor, .. } => processor.borrow().midi_protocol(),
            _ => None,
        }
    }

    /// See [`AuProcessor::groups_dropped`]; zero before activation.
    pub(crate) fn groups_dropped(&self) -> u64 {
        match &self.state {
            State::Active { processor, .. } => processor.borrow().groups_dropped(),
            _ => 0,
        }
    }

    /// See [`AuProcessor::unsendable_dropped`]; zero before activation.
    pub(crate) fn unsendable_dropped(&self) -> u64 {
        match &self.state {
            State::Active { processor, .. } => processor.borrow().unsendable_dropped(),
            _ => 0,
        }
    }

    /// See [`AuProcessor::sysex_dropped`]; zero before activation.
    pub(crate) fn sysex_dropped(&self) -> u64 {
        match &self.state {
            State::Active { processor, .. } => processor.borrow().sysex_dropped(),
            _ => 0,
        }
    }

    /// See [`AuController::process_push`]; an uninitialized unit refuses.
    pub(crate) fn process_push(
        &mut self,
        scratch: &mut PushScratch,
        frames: u32,
    ) -> tutti_au_host::Result<AudioUnitRenderActionFlags> {
        match &mut self.state {
            State::Active { controller, .. } => controller.process_push(scratch, frames),
            _ => Err(Self::uninitialized("Au::process_push")),
        }
    }

    /// See [`AuController::process_push_multiple`]; an uninitialized unit refuses.
    pub(crate) fn process_push_multiple(
        &mut self,
        scratch: &mut PushScratch,
        frames: u32,
    ) -> tutti_au_host::Result<AudioUnitRenderActionFlags> {
        match &mut self.state {
            State::Active { controller, .. } => controller.process_push_multiple(scratch, frames),
            _ => Err(Self::uninitialized("Au::process_push_multiple")),
        }
    }

    /// The state as bytes ([`AuLoaded::class_info`]).
    pub(crate) fn get_state(
        &self,
        _main: tutti_plugin_types::MainThreadMarker,
    ) -> tutti_au_host::Result<Vec<u8>> {
        self.class_info()
    }

    /// Restores state ([`AuLoaded::set_class_info`]).
    pub(crate) fn set_state(
        &mut self,
        _main: tutti_plugin_types::MainThreadMarker,
        data: &[u8],
    ) -> tutti_au_host::Result<()> {
        self.set_class_info(data)
    }

    /// The state saved for `state_use`, through the host's [`Control`] entry.
    pub(crate) fn save_for(
        &mut self,
        main: tutti_plugin_types::MainThreadMarker,
        state_use: StateUse,
    ) -> tutti_plugin_types::PluginResult<Vec<u8>> {
        Control::save_state(&mut **self, main, state_use)
    }

    /// Restores state loaded for `state_use`, through the host's [`Writes`] entry.
    pub(crate) fn load_for(
        &mut self,
        main: tutti_plugin_types::MainThreadMarker,
        data: &[u8],
        state_use: StateUse,
    ) -> tutti_plugin_types::PluginResult<()> {
        Writes::load_state(&mut **self, main, data, state_use)
    }

    /// How many times the input render callback was installed on the current
    /// activation (0 when not active).
    pub(crate) fn callback_install_count(&self) -> u32 {
        match &self.state {
            State::Active { processor, .. } => processor.borrow().input_callback_installs(),
            _ => 0,
        }
    }

    /// The halves, for a test that drives the traits itself.
    pub(crate) fn halves(&mut self) -> Option<(&mut AuProcessor, &mut AuController)> {
        match &mut self.state {
            State::Active {
                processor,
                controller,
            } => Some((processor.get_mut(), controller)),
            _ => None,
        }
    }
}

impl Deref for Au {
    type Target = AuLoaded;

    fn deref(&self) -> &AuLoaded {
        match &self.state {
            State::Loaded(loaded) => loaded,
            State::Active { controller, .. } => controller,
            State::Gone => panic!("the unit is gone"),
        }
    }
}

impl DerefMut for Au {
    fn deref_mut(&mut self) -> &mut AuLoaded {
        match &mut self.state {
            State::Loaded(loaded) => loaded,
            State::Active { controller, .. } => controller,
            State::Gone => panic!("the unit is gone"),
        }
    }
}

impl std::fmt::Debug for Au {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Au")
            .field("initialized", &self.is_initialized())
            .finish_non_exhaustive()
    }
}

/// One block of `num_frames` frames over the caller's channel slices, as the views
/// [`AuProcessor::render_planes`] takes. The tables are on the stack: the no-alloc suites run it.
fn render<S: Float>(
    processor: &mut AuProcessor,
    input: &[&[S]],
    output: &mut [&mut [S]],
    num_frames: u32,
) -> tutti_au_host::Result<()> {
    let n = num_frames as usize;
    let ins: ChannelTable<&[S]> = input.iter().map(|c| &c[..n.min(c.len())]).collect();
    let mut outs: ChannelTable<&mut [S]> = output
        .iter_mut()
        .map(|c| {
            let len = n.min(c.len());
            &mut c[..len]
        })
        .collect();
    let input = if ins.is_empty() {
        Planes::default()
    } else {
        Planes::new(&ins).expect("equal channels")
    };
    let output = if outs.is_empty() {
        PlanesMut::default()
    } else {
        PlanesMut::new(&mut outs).expect("equal channels")
    };
    let mut io =
        InputOutput::new(Samples::new(n), input, output).expect("the channels hold the block");
    processor.render_planes(&mut io)
}

/// The `document` entry of a state the shared plugin's unit saved, `None` for a
/// plain `ClassInfo` plist (no such entry). Read by `plutil`, CoreFoundation's own
/// parser in a separate process.
pub(crate) fn document_entry(state: &[u8]) -> Option<i32> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut plutil = Command::new("plutil")
        .args(["-extract", "document", "raw", "-o", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("plutil ships with macOS");
    plutil
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(state)
        .expect("plutil reads its input");
    let out = plutil.wait_with_output().expect("plutil answers");
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .expect("the document entry is an integer")
    })
}

/// `state` with the bits of the plugin's mode word selected by `mask` set to
/// `bits`: the plugin's blob sits verbatim in the plist's `data` entry, so the
/// word is patched where the blob's magic is found.
fn with_mode_bits(state: &[u8], mask: u32, bits: u32) -> Vec<u8> {
    let magic = tutti_shared_plugin::core::MAGIC.to_le_bytes();
    let at = state
        .windows(magic.len())
        .position(|w| w == magic)
        .expect("the plist carries the plugin's blob")
        + magic.len();
    let mut patched = state.to_vec();
    let mut word = [0u8; 4];
    word.copy_from_slice(&patched[at..at + 4]);
    let word = u32::from_le_bytes(word) & !mask | bits;
    patched[at..at + 4].copy_from_slice(&word.to_le_bytes());
    patched
}

/// A state the shared plugin's unit saved, with the document-state notice
/// selected (`NOTICE_DOCUMENT_STATE`, bits 16 to 19 of the mode word).
pub(crate) fn with_document_notice(state: &[u8]) -> Vec<u8> {
    with_mode_bits(
        state,
        0xF << 16,
        tutti_shared_plugin::core::NOTICE_DOCUMENT_STATE << 16,
    )
}

/// A state the shared plugin's unit saved, with the input pull behaviour
/// `pulls` (`PULLS_*`, bits 18 and 19 of the mode word) selected.
pub(crate) fn with_pulls(state: &[u8], pulls: u32) -> Vec<u8> {
    with_mode_bits(state, 0b11 << 18, pulls << 18)
}
