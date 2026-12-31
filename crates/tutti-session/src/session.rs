use std::any::Any;
use std::error::Error;
use std::fmt;
use std::ops::RangeBounds;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::time::Duration;

use tutti_audio_device::{ConnectionConfig, ConnectionState, ListedDevice};
use tutti_buffers::SignalSpec;
use tutti_graph::Samples;
use tutti_graph::{
    CommitError, Frame, Generation, Graph, NodeKey, RenderMode, SampleRate, SendError, WorkFailure,
    WorkQueue,
};
use tutti_nodes_clip::tutti_graph_node::WorkError;
use tutti_nodes_clip::{ClipControls, ClipSound};
use tutti_rt_lock::Mutex;
use tutti_rt_panic::catch;
use tutti_stream::AudioSource;
use tutti_timeline::tutti_units::Beat;

use crate::applied::{Applied, ApplyError, ChangeResult, ClickWait, Patched, PendingChange};
use crate::builder::SessionBuilder;
#[cfg(feature = "cpal")]
use crate::builder::StartError;
use crate::controls::{ControlsMap, NodeControls};
use crate::event_recording::EventRecording;
use crate::events::{Event, Events};
use crate::input::{InputControls, find_input_controls};
#[cfg(any(feature = "soundfont", feature = "sfz"))]
use crate::instrument::{InstrumentLoader, instrument_job};
use crate::key::{Key, NodeId};
use crate::node_key::is_patch_node;
use crate::nodes::{Nodes, PatchError, PatchPlan};
use crate::output::SessionOutput;
use crate::patch::{IntoPatch, NodeContext, Source};
use crate::recording::{ActiveRecording, RecordError, Recording};
use crate::sample::SessionSample;
use crate::sound::{LoadError, StreamError, load_job, stream_job};
use crate::task::{Task, TaskReporter};
use crate::transport::{SessionTransport, TransportControls};
use crate::values::{NodeValues, Values};
use crate::worker::Worker;
use tutti_timeline::BeatRangeTracker;

/// A running graph that follows the descriptions an app gives it.
///
/// It is a handle: a clone is the same session, and it can be used on any thread. Do not call it in
/// a node while it processes: the methods allocate, and wait for locks. `Id` is the app's own type
/// of id, and `F` the type of the samples, [`f32`] unless
/// [`SessionBuilder::sample_type`](crate::SessionBuilder::sample_type) chooses another.
///
/// The [crate page](crate) shows how to use one, with a sound card and without.
///
/// # When a change is heard
///
/// A control or a patch changes a node from the next block that is rendered, and is heard after
/// what lies behind that node. A command changes the song after the graph's latency
/// (`output_latency`), so that every node has it on the same beat. So a `stop` followed by a knob
/// is heard knob first.
///
/// An app that has to know when a patch or a command is heard waits for the [`Applied`] that it
/// returns.
///
/// Dropping the last handle returns at once, and does not wait for a file. The session closes at
/// the next poll of its [`Driver`](crate::Driver). A read that hangs keeps its thread and its
/// source until it returns.
#[must_use = "the sound stops when the last handle of a session is dropped"]
pub struct Session<Id = u32, F: SessionSample = f32>(Arc<SessionState<Id, F>>);

impl Session<()> {
    /// Returns the settings of a new session, all at their defaults.
    pub fn builder() -> SessionBuilder {
        SessionBuilder::new()
    }
}

impl<Id: NodeId, F: SessionSample> Session<Id, F> {
    pub(crate) const fn new(state: Arc<SessionState<Id, F>>) -> Self {
        Self(state)
    }

    /// Changes what sounds into what `patch` describes.
    ///
    /// The patch is the whole description, not an addition to the last one. For each id:
    ///
    /// - A new one: the node is built.
    /// - One with the same settings as before: the running node is kept.
    /// - One with other settings: the node is built again. Which of its parameters keep their values
    ///   is said below.
    /// - A [`clip`](crate::clip()) with other settings: the running node is kept and changes,
    ///   unless its documentation says otherwise.
    /// - One that is not in the patch any more: the node is removed.
    ///
    /// Such a clip changes right after the new graph is sent, so its change can come up to one
    /// block after the rest of the patch: a wire that is new in the patch can carry the clip as it
    /// was for that long.
    ///
    /// # Values and handles
    ///
    /// A parameter of a node that is built again, with the same first value as last time, is the
    /// same parameter: it keeps its value, and handles from before the patch still set it. One with
    /// another first value is a new parameter: it starts at that value, and handles from before do
    /// not set it ([`controls`](Self::controls) gives the new ones). That is so whether the settings
    /// changed the first value or a [`Param`](tutti_param::Param) of the app's own did.
    ///
    /// [`Values`] in the patch set parameters when this returns. Those that do not fit are in
    /// [`Patched::skipped`]. A value that the user or the app sets on a running parameter while the
    /// patch runs stays, unless the patch puts a new parameter in its place.
    ///
    /// The exceptions:
    ///
    /// - A parameter in a bank of a node's own, and one that others follow or that follows another
    ///   ([`Param::share_with`](tutti_param::Param::share_with)), cannot be shared. The new node gets
    ///   a copy of the old value, and the old handle does not set it after the patch. What is set
    ///   there at the very moment of the patch can be lost.
    /// - A `Param` that a node had already is neither shared nor copied: its own value counts. The
    ///   old handle of a node sets it only if it is that `Param`.
    /// - Where several nodes that are built again are given one `Param`, the value and the old
    ///   handle are those of the node whose id comes first, of those that would keep it.
    /// - Where values of the patch are for one `Param` under two ids, the id that comes first of
    ///   those that have one counts.
    /// - A node built as another kind of controls keeps nothing.
    ///
    /// A value set while this call still waits for a patch of another thread, or one that ends as
    /// it began (2, then 9, then 2), counts as not set. On a parameter that no node had before, the
    /// patch's value wins over one that a function of the patch sets. A refused patch moves nothing.
    /// If a function of the patch panics, a `Param` of the app's keeps what your functions wrote to
    /// it.
    ///
    /// A node that is new in the patch has the patch's values from its first sound on. A parameter
    /// that runs already, or shares with one that does, is set right after the new graph is sent: for
    /// up to one block it can be heard with the new value before the rest of the change, or with the
    /// old one after it.
    ///
    /// # Threads
    ///
    /// The call builds the new graph on the calling thread, and does not wait for the audio thread.
    /// [`Patched::applied`] tells when the change is heard, and can be ignored: once the new graph
    /// and the values are heard through the latency of the graph. A patch waits for one that
    /// another thread is making.
    ///
    /// The `Drop` of a node or a processor must not call `patch` or [`record`](Self::record): it
    /// can run while one of them is being made, or while what the renderer no longer uses is freed,
    /// and would then wait for ever. That happens on the driver's thread, on the thread that calls
    /// [`Offline::render`](crate::Offline::render), and on the one that runs an
    /// export.
    ///
    /// # Cost
    ///
    /// The whole graph is built each time, however small the change: with 1,000 sounds into one bus
    /// that takes about 2.5 ms, and with 10,000 nodes about 85 ms to 650 ms, by the shape of the
    /// graph. To change a parameter while the user drags it, set it through
    /// [`controls`](Self::controls), which builds nothing.
    ///
    /// A play can be given right after a patch: it takes effect only once the new graph runs, so it
    /// starts with the new sound. Every command given after a patch takes effect up to three blocks
    /// later than without it, as [`TransportControls`](crate::TransportControls) says.
    ///
    /// # Errors
    ///
    /// [`PatchError`], if the patch does not fit together or a node cannot be prepared. Nothing
    /// changes then.
    ///
    /// # Examples
    ///
    /// A tone, and then nothing:
    ///
    /// ```
    /// use tutti_session::{Key, Patch, Session, Speakers, node, wire};
    /// # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
    /// # use tutti_units::{Amplitude, Hz};
    /// # const TONE: Key<OscillatorControls> = Key::new(1);
    /// # let tone = || node(TONE, OscillatorWave::Sine, |wave| {
    /// #     Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
    /// # });
    ///
    /// let (session, _offline) = Session::builder().offline()?;
    /// session.patch((tone(), wire(TONE, Speakers)))?;
    /// assert!(session.controls(TONE).is_ok());
    ///
    /// // The tone is not in this patch, so it stops.
    /// session.patch(Patch::new())?;
    /// assert!(session.controls(TONE).is_err());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// A wire to a node that is not there:
    ///
    /// ```
    /// use tutti_session::{Key, PatchError, Session, Speakers, node, wire};
    /// # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
    /// # use tutti_units::{Amplitude, Hz};
    /// # const TONE: Key<OscillatorControls> = Key::new(1);
    /// # let tone = || node(TONE, OscillatorWave::Sine, |wave| {
    /// #     Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
    /// # });
    ///
    /// const OTHER: Key<OscillatorControls> = Key::new(2);
    ///
    /// let (session, _offline) = Session::builder().offline()?;
    /// let refused = session.patch((tone(), wire(OTHER, Speakers)));
    /// assert!(matches!(refused, Err(PatchError::UnknownNode(2))));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn patch(&self, patch: impl IntoPatch<Id, F>) -> Result<Patched<Id>, PatchError<Id>> {
        let mut patch = patch.into_patch();
        let (change, applied) = Applied::new();
        // Before the lock, so that what a refused patch leaves is dropped after it: a drop of what the
        // app gave can run code that calls the session.
        let mut plan = PatchPlan::new();
        let mut nodes = self.0.nodes.lock();
        // Everything that runs code of the app comes before the first change.
        let planned = nodes.plan(&mut patch, &mut plan, &self.0.node_context);
        planned.inspect_err(|_| plan.take_back_writes())?;
        let mut graph_state = self.0.graph_state.lock();
        let applied_to_graph = nodes.apply(&mut graph_state.graph, &mut plan, &self.0.transport);
        let node_changes = applied_to_graph.inspect_err(|_| plan.take_back_writes())?;
        let is_closed = graph_state.is_closed;
        // Before the controls are replaced: a handle that the app holds shows the new node from then
        // on, and what is set there must stay.
        nodes.share_values(&plan, &node_changes.removed);
        let mut controls = self.0.controls.lock();
        let old_controls = controls.replace(node_changes.removed.keys(), node_changes.added);
        drop(controls);
        // Sent before the patch returns, so that a command given after it is for frames that the
        // new graph renders. The values of the patch and the changes of its kept nodes follow the
        // send, so that they are not heard through the old wires while the graph is built.
        let ended_change = graph_state.send(Some(change), &self.0.transport, || {
            nodes.after_send(&mut plan)
        });
        drop(graph_state);
        let skipped = nodes.skipped_values(&plan);
        drop(nodes);
        // First, because the code of the app below may panic. A closed session opens nothing.
        let mut panic = None;
        for start in std::mem::take(&mut plan.when_accepted) {
            if is_closed {
                break;
            }
            // `connect_*` panics if the patch is made in the function of a connection. The rest of
            // the patch is done all the same.
            if let Err(payload) = catch_unwind(AssertUnwindSafe(start)) {
                panic.get_or_insert(payload);
            }
        }
        // The end of a change, and a drop of what the app gave, can run code that calls the session.
        if let Some((change, result)) = ended_change {
            change.finish(result);
        }
        drop(node_changes.removed);
        drop(old_controls);
        self.0.output.wake_driver();
        if let Some(payload) = panic {
            resume_unwind(payload);
        }
        Ok(Patched { applied, skipped })
    }

    /// Returns a [`Task`] that finishes once all nodes have what a play from where the song is,
    /// or is going, starts with, such as what a streamed clip reads from its file. A node is ready
    /// when waiting longer would change nothing for it.
    ///
    /// Nodes get ready as blocks are rendered. So where none is rendered, a wait for a node that
    /// is not ready ends with [`ReadyError::NotRendered`]: once there is no sound card to open, and
    /// where a web page has waited half a second for the user to click, as a change ends as
    /// [`NotHeard`](crate::ChangeResult::NotHeard). In the page, ask for the click, then call
    /// `ready` again. An [offline](crate::SessionBuilder::offline) session renders only when asked
    /// to, so there the task is finished at once: `Ok` if all nodes are ready, and `NotRendered` if
    /// not.
    ///
    /// While a sound card is opened or switched, the task waits.
    ///
    /// # Errors
    ///
    /// [`ReadyError`], as above.
    ///
    /// # Examples
    ///
    /// A session without nodes is ready:
    ///
    /// ```
    /// use tutti_session::Session;
    ///
    /// let (session, _offline) = Session::builder().offline::<u32>()?;
    /// assert_eq!(session.ready().wait(), Ok(()));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn ready(&self) -> Task<(), ReadyError> {
        let (reporter, task) = Task::new(|| ReadyError::Closed);
        let mut graph_state = self.0.graph_state.lock();
        // A closed session drops the reporter, which says so.
        if graph_state.is_closed {
            return task;
        }
        if self.0.node_context.config.mode() == RenderMode::Offline {
            let is_ready = graph_state.graph.is_ready();
            reporter.finish(is_ready.then_some(()).ok_or(ReadyError::NotRendered));
        } else {
            graph_state.ready_waiters.push(ReadyWaiter {
                reporter,
                click_wait: ClickWait::default(),
            });
            self.0.output.wake_driver();
        }
        task
    }

    /// Returns a handle to the controls of the node at `key`: its parameters, to read and to set,
    /// and what it reports.
    ///
    /// The app can keep the handle: it follows the key when a patch builds the node again.
    ///
    /// # Errors
    ///
    /// [`UnknownNode`], if the last patch has no node at `key`, or one with other controls.
    pub fn controls<C: Any + Send + Sync>(
        &self,
        key: Key<C, Id>,
    ) -> Result<NodeControls<C>, UnknownNode<Id>> {
        let controls = self.0.controls.lock().find_controls(key.id());
        controls.ok_or_else(|| UnknownNode(key.id().clone()))
    }

    /// Returns the values that the parameters of all nodes have now, to save them.
    ///
    /// They are a part of a patch, which sets them again: see [`Values`]. A parameter without a
    /// valid value, such as NaN, is left out.
    ///
    /// # Examples
    ///
    /// Saving the pitch, and setting it again:
    ///
    /// ```
    /// use tutti_session::{Key, Session, node};
    /// # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
    /// # use tutti_units::{Amplitude, Hz};
    /// # const TONE: Key<OscillatorControls> = Key::new(1);
    /// # let tone = || node(TONE, OscillatorWave::Sine, |wave| {
    /// #     Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
    /// # });
    ///
    /// let (session, _offline) = Session::builder().offline()?;
    /// session.patch(tone())?;
    /// let saved = session.values();
    ///
    /// session.controls(TONE)?.now().frequency.store(Hz::new(220.0));
    /// session.patch((tone(), saved))?;
    /// assert_eq!(session.controls(TONE)?.now().frequency.load(), Hz::new(440.0));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn values(&self) -> Values<Id> {
        let controls = self.0.controls.lock().current_controls().clone();
        let controls = controls.into_iter();
        controls
            .map(|(id, controls)| (id, NodeValues::from_params(&controls.named_params())))
            .filter(|(_, values)| !values.is_empty())
            .collect()
    }
}

impl<Id: NodeId, F: SessionSample> Session<Id, F> {
    /// Records what a node puts out, from one beat of the song to another.
    ///
    /// The [`Recording`] gives the sound in blocks while it is played. The first frame is the one
    /// that was played at the start beat. `from` is a [`Key`], for the first output of its node, or
    /// a [`Key::output`]. The recording belongs to no patch, and changes nothing that is heard.
    ///
    /// `beats` can be open: `beat..` ends when the song stops, and `..` also starts as soon as the
    /// song plays. The song has to reach the start beat after this call. Until it does, the
    /// recording waits. `..beat` waits, too, while the song is past that beat.
    ///
    /// Record first, and play then. If the song reaches the start sooner than the session can
    /// connect the recording, [the start is lost](Recording#lost-sound).
    ///
    /// A recording is of the song as the app has commanded it when the call is made. A stop or a
    /// seek for now, with [`At::NextBlock`](crate::tutti_timeline::At::NextBlock), that was given
    /// before never ends it, also while it still waits. One for later, such as at a beat, does not
    /// hold the recording back, and ends it when it comes, as any stop or seek does once the song
    /// has reached the start beat. Before that, none ends it: the recording waits. It
    /// begins with what is rendered next, or where the last stop or seek for now that still waits
    /// takes effect.
    ///
    /// The recording goes on across a patch, also with a node that is built again. It is silent
    /// while the node is not there or has other channels.
    ///
    /// The sound is what the node puts out, at the moment when it reaches the speakers. An
    /// [`input`](crate::input) comes later than what is heard, and its
    /// [recording](Recording#recording-an-input) is moved back for that.
    /// An instrument that is played live comes later too, by what the device and the instrument
    /// take, and stays late: its sound lies behind the notes that
    /// [`record_events`](Self::record_events) gives of the same playing.
    ///
    /// It must not be called from the function that builds a [`node`](crate::node): it would wait
    /// for the patch for ever.
    ///
    /// The call builds the whole graph on the calling thread, at the cost that
    /// [`patch`](Self::patch) has, under its *Cost*.
    ///
    /// The `Drop` of a node or a processor must not call [`patch`](Self::patch), `record` or
    /// [`record_events`](Self::record_events): it can run while one of them is being made, or while
    /// what the renderer no longer uses is freed, and would then wait for ever. That happens on the
    /// driver's thread, on the thread that calls [`Offline::render`](crate::Offline::render), and
    /// on the one that runs an export.
    ///
    /// # Errors
    ///
    /// [`RecordError`] says which node or output is not there, that the output is for events,
    /// that the key is for other controls, or that the range is empty.
    ///
    /// # Examples
    ///
    /// The first bar of a tone, into `encode`, which would write a file:
    ///
    /// ```
    /// use futures_lite::StreamExt;
    /// # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
    /// use tutti_session::tutti_buffers::Interleaved;
    /// use tutti_session::tutti_timeline::{At, tutti_units::Beat};
    /// use tutti_session::{Key, Recording, Session, Speakers, node, wire};
    /// # use tutti_units::{Amplitude, Hz, Samples};
    ///
    /// const TONE: Key<OscillatorControls> = Key::new(1);
    ///
    /// async fn save(mut recording: Recording, mut encode: impl FnMut(Interleaved<'_, f32>)) {
    ///     while let Some(block) = recording.next().await {
    ///         encode(block.as_interleaved());
    ///     }
    ///     if recording.losses().lost > 0 {
    ///         println!("some of the sound was lost");
    ///     }
    /// }
    ///
    /// # let (session, mut offline) = Session::builder().offline()?;
    /// # let tone = node(TONE, OscillatorWave::Sine, |wave| {
    /// #     Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
    /// # });
    /// session.patch((tone, wire(TONE, Speakers)))?;
    /// let recording = session.record(TONE, Beat::ZERO..Beat::new(4.0))?;
    /// session.transport().play(At::NextBlock)?;
    ///
    /// # offline.render(Samples::new(100_000), |_| {});
    /// let mut frames = 0;
    /// # futures_lite::future::block_on(
    /// save(recording, |block| frames += block.frames().get())
    /// # );
    /// // Four beats at 120 beats per minute and 48 kHz.
    /// assert_eq!(frames, 96_000);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn record(
        &self,
        from: impl Into<Source<Id>>,
        beats: impl RangeBounds<Beat>,
    ) -> Result<Recording<F>, RecordError<Id>> {
        let source = from.into();
        let beats = BeatRangeTracker::new(beats).ok_or(RecordError::EmptyRange)?;
        let mut nodes = self.0.nodes.lock();
        let channels = nodes.find_channels(&source)?;
        let mut graph_state = self.0.graph_state.lock();
        let spec = SignalSpec::new(channels, graph_state.graph.config().sample_rate());
        let (recording, tap) = ActiveRecording::new(beats, spec, nodes.find_input(&source));
        let recording = Arc::new(recording);
        let graph = &mut graph_state.graph;
        nodes.add_recording(graph, source, tap, Arc::clone(&recording))?;
        // Before the graph is sent, so that the recording is told the beats of its first block.
        self.0.transport.add_recording(recording.clone());
        graph_state.send(None, &self.0.transport, || false);
        drop(graph_state);
        drop(nodes);
        self.0.output.wake_driver();
        Ok(Recording::new(recording, spec))
    }

    /// Records the notes of a node from one beat to another.
    ///
    /// Such as what is played on a keyboard. With the notes come the controllers, the pedals,
    /// the pitch bend and the other messages, and the recording makes a clip of them.
    ///
    /// The beats are those of [`record`](Self::record), and a recording of the sound and one of the
    /// notes of the same beats lie on one another in the song. But what is played live on an
    /// instrument and recorded as sound is as late as the device and the instrument make it, and
    /// its notes are not.
    ///
    /// A recording is of the song as the app has commanded it when the call is made. A stop or a
    /// seek for now, with [`At::NextBlock`](crate::tutti_timeline::At::NextBlock), that was given
    /// before never ends it, also while it still waits. One for later, such as at a beat, does not
    /// hold the recording back, and ends it when it comes, as any stop or seek does once the song
    /// has reached the start beat. Before that, none ends it: the recording waits. It
    /// begins with what is heard then, or where the last stop or seek for now that still waits
    /// takes effect; with a start beat, when the song next reaches it. A change of tempo does not move where it begins.
    ///
    /// [`EventRecording`] says what is recorded, and when it ends. To hear the take, add
    /// [`midi_clip`](crate::midi_clip()) with it to your patch, wired to the instrument, and keep
    /// the rest of the patch. It plays on the beats it was recorded on, so if the song is past
    /// them, stop or seek back first.
    ///
    /// It must not be called from the function that builds a [`node`](crate::node): it would wait
    /// for the patch for ever. Nor from the `Drop` of a node or a processor, as
    /// [`record`](Self::record) says.
    ///
    /// # Errors
    ///
    /// Returns a [`RecordError`] if there is no such node or event output, the output is for sound,
    /// the key is for other controls, or `beats` is empty.
    ///
    /// # Examples
    ///
    /// Two notes that the app sends while it renders:
    ///
    /// ```
    /// use tutti_session::tutti_graph::Samples;
    /// use tutti_session::tutti_timeline::At;
    /// use tutti_session::tutti_timeline::tutti_units::Beat;
    /// use tutti_session::tutti_ump::Message;
    /// use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
    /// use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
    /// use tutti_session::{Key, NotesControls, Session, notes};
    ///
    /// const KEYS: Key<NotesControls, &str> = Key::new("keys");
    ///
    /// let (session, mut offline) = Session::builder().offline()?;
    /// session.patch(notes(KEYS))?;
    /// let mut recording = session.record_events(KEYS, Beat::ZERO..Beat::new(2.0))?;
    /// session.transport().play(At::NextBlock)?;
    ///
    /// let keys = session.controls(KEYS)?;
    /// let note = NoteNumber::new(60).ok_or("no such note")?;
    /// for message in [
    ///     ChannelVoice::note_on(note, Velocity::MAX),
    ///     ChannelVoice::note_off(note, Velocity::MAX),
    /// ] {
    ///     keys.now().send(Message::midi2(MidiChannel::MIN, message))?;
    ///     // Half a beat at 120 beats per minute and 48 kHz.
    ///     offline.render(Samples::new(12_000), |_| {});
    /// }
    /// offline.render(Samples::new(48_000), |_| {});
    ///
    /// let beats: Vec<f64> = std::iter::from_fn(|| recording.try_next())
    ///     .map(|(beat, _)| beat.get())
    ///     .collect();
    /// assert_eq!(beats, [0.0, 0.5]);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn record_events(
        &self,
        from: impl Into<Source<Id>>,
        beats: impl RangeBounds<Beat>,
    ) -> Result<EventRecording, RecordError<Id>> {
        let source = from.into();
        let beats = (beats.start_bound().cloned(), beats.end_bound().cloned());
        BeatRangeTracker::new(beats).ok_or(RecordError::EmptyRange)?;
        let mut nodes = self.0.nodes.lock();
        let mut graph_state = self.0.graph_state.lock();
        let sample_rate = graph_state.graph.config().sample_rate();
        let graph = &mut graph_state.graph;
        let input = self.0.transport.new_input_id();
        let (recording, is_tapped) =
            nodes.add_event_recording(graph, source, beats, sample_rate, input)?;
        // Before the graph is sent, so that the recording is told the beats of its first block.
        self.0.transport.add_recording(recording.clone());
        if is_tapped {
            graph_state.send(None, &self.0.transport, || false);
        }
        drop(graph_state);
        drop(nodes);
        self.0.output.wake_driver();
        Ok(EventRecording::new(recording))
    }
}

impl<Id, F: SessionSample> Session<Id, F> {
    /// Reads all of `source` into memory, on a thread of the session, and converts it to the sample
    /// rate of the session.
    ///
    /// The sources for files are in [`tutti_stream`]: `WavSource`, `AiffSource`,
    /// `FlacSource`, `Mp3Source` and `VorbisSource`, each with the [feature](crate#crate-features)
    /// of its format. A type of your own can be one too.
    ///
    /// The session loads up to four sounds at the same time, and the others after them, in the
    /// order of the calls. A minute in stereo at 48 kHz takes 23 MB of memory in an `f32` session,
    /// and twice that in an `f64` one.
    ///
    /// In a web page, which has no threads, the session loads one sound after the other, a part at
    /// a time between its other work. There, an [offline](SessionBuilder::offline) session loads a
    /// part at each [`render`](crate::Offline::render), and nothing without it.
    ///
    /// # Errors
    ///
    /// The task ends with a [`LoadError`], if the source cannot be read or converted, panics, or is
    /// too long for the memory, or if the session ends first.
    ///
    /// # Examples
    ///
    /// A file:
    ///
    /// ```no_run
    /// # #[cfg(feature = "wav")] {
    /// use std::fs::File;
    /// use tutti_session::Session;
    /// use tutti_session::tutti_stream::WavSource;
    ///
    /// # let (session, _offline) = Session::builder().offline::<u32>()?;
    /// let drums = session.load(WavSource::new(File::open("drums.wav")?)?).wait()?;
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// The source gives samples of the session's type, `F`. A [`MemorySource`] of integers does for
    /// either type. One of floats of the other size does not ([`AudioBuf::map`] changes that). An
    /// `f64` session reads files of 32-bit floats; an `f32` session refuses a WAV or AIFF file of
    /// 64-bit floats when it is opened.
    ///
    /// [`MemorySource`]: tutti_stream::MemorySource
    /// [`AudioBuf::map`]: tutti_buffers::AudioBuf::map
    ///
    /// Any source that is read by position works. This one is in memory already, at another rate:
    ///
    /// ```
    /// use tutti_session::Session;
    /// use tutti_session::tutti_buffers::AudioBuf;
    /// use tutti_session::tutti_graph::{SampleRate, Samples};
    /// use tutti_session::tutti_stream::MemorySource;
    ///
    /// # futures_lite::future::block_on(async {
    /// let (session, _offline) = Session::builder().offline::<u32>()?;
    /// let audio = AudioBuf::from_mono(SampleRate::HZ_44100, &[0.0_f32; 441]);
    /// let sound = session.load(MemorySource::new(audio)).await?;
    /// assert_eq!(sound.frames(), Samples::new(480));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// # })?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn load<S>(&self, source: S) -> Task<ClipSound<F>, LoadError>
    where
        S: AudioSource<F, Error: Send + Sync> + Send + 'static,
    {
        let (reporter, task) = Task::new(|| LoadError::Closed);
        let sample_rate = self.0.sample_rate();
        self.0.worker.add(load_job(source, sample_rate, reporter));
        self.0.output.wake_driver();
        task
    }

    /// Returns sound that is read from its file while it plays, for recordings that are too long to
    /// [`load`](Self::load).
    ///
    /// `open` opens the file. It is called once for this task, to look at the sound, again for
    /// every further clip that plays it, and after a failure when [`ClipControls::retry`] asks for
    /// it. The first call is made on a thread of the session, not in the caller. The others are
    /// made on a thread of the session too, where it has one:
    /// [`Offline`](crate::Offline) makes them while it renders, on the threads of its graph or on
    /// the one that renders. A web page has no threads, and the session makes all calls there
    /// between its other work.
    ///
    /// The task shares its threads with [`load`](Self::load) and with exports, and waits behind
    /// them if four run. A clip keeps about a second of the sound in memory, and more for a loop or
    /// a seek that is about to come. The formats are those of [`load`](Self::load).
    ///
    /// Two other threads read for all clips. If `open` or a read takes long in both, the other
    /// clips wait.
    ///
    /// After a seek, a clip whose sound is not in memory at the new place is silent for the moment
    /// that it takes to read it, and then fades in. The song goes on. A song that is stopped
    /// reads ahead, so it starts with all clips once each one is
    /// [ready](ClipControls::is_ready). [`Offline`](crate::Offline) reads first and misses
    /// nothing.
    ///
    /// If a file cannot be read later, [`Event::NodeFailed`] says so.
    ///
    /// # Errors
    ///
    /// The task ends with a [`StreamError`], if the sound cannot be opened or has another sample
    /// rate than the session, which [`load`](Self::load) converts, if `open` or the source panics,
    /// or if the session ends first.
    ///
    /// # Examples
    ///
    /// A file. Async code writes `.await?` in the place of `.wait()?`:
    ///
    /// ```no_run
    /// # #[cfg(feature = "flac")] {
    /// use std::fs::File;
    /// use std::io;
    /// use tutti_session::tutti_stream::FlacSource;
    /// use tutti_session::tutti_timeline::tutti_units::Beat;
    /// use tutti_session::{ClipConfig, ClipControls, Key, Session, Speakers, clip, wire};
    ///
    /// const PIANO: Key<ClipControls> = Key::new(1);
    ///
    /// # let (session, _offline) = Session::builder().offline()?;
    /// let open = || FlacSource::new(File::open("piano.flac")?).map_err(io::Error::other);
    /// let piano = session.stream(open).wait()?;
    /// session.patch((
    ///     clip(PIANO, piano, ClipConfig::new(Beat::ZERO)),
    ///     wire(PIANO, Speakers),
    /// ))?;
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn stream<S, E>(
        &self,
        open: impl Fn() -> Result<S, E> + Send + Sync + 'static,
    ) -> Task<ClipSound<F>, StreamError>
    where
        S: AudioSource<F, Error: Send + Sync> + Send + 'static,
        E: Into<Box<dyn Error + Send + Sync>> + 'static,
    {
        let (reporter, task) = Task::new(|| StreamError::Closed);
        let sample_rate = self.0.sample_rate();
        let is_closed = self.0.worker.is_closed_reader();
        self.0
            .worker
            .add(stream_job(open, sample_rate, reporter, is_closed));
        self.0.output.wake_driver();
        task
    }

    /// Loads the instruments of a SoundFont file in the background.
    ///
    /// The loader reads the file: give it the bytes with [`BankLoader::new`], or with
    /// [`BankLoader::streamed`] a way to open the file, for a bank that plays from disk. The result
    /// is shared by every node that plays it, as `soundfont_instrument` of
    /// [`tutti_nodes_soundfont`](crate::tutti_nodes_soundfont) makes one. The task goes on only
    /// while it is kept.
    ///
    /// In a web page the loading runs between the other work of the page, a step at a time. The
    /// file is read in one step and the presets are built in one, so the page stands still for each
    /// of them, the longer the larger the file is.
    ///
    /// [`Task::progress`] goes up as the file is decoded, roughly with the work. For a bank that
    /// plays from disk it stays 0 until the records of the file have been read.
    ///
    /// # Errors
    ///
    /// The task ends with [`LoadError::Read`] if the file is not a SoundFont or cannot be read,
    /// with [`LoadError::Panicked`] if the loader's source panicked, and with [`LoadError::Closed`]
    /// if the session ended first.
    ///
    /// # Examples
    ///
    /// A file that is no SoundFont is refused:
    ///
    /// ```
    /// use tutti_session::tutti_nodes_soundfont::tutti_soundfont::BankLoader;
    /// use tutti_session::{LoadError, Session};
    ///
    /// let (session, _offline) = Session::builder().offline::<u32>()?;
    /// let task = session.load_soundfont(BankLoader::new(b"not a SoundFont".to_vec()));
    /// assert!(matches!(task.wait(), Err(LoadError::Read(_))));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// [`BankLoader::new`]: crate::tutti_nodes_soundfont::tutti_soundfont::BankLoader::new
    /// [`BankLoader::streamed`]: crate::tutti_nodes_soundfont::tutti_soundfont::BankLoader::streamed
    #[cfg(feature = "soundfont")]
    pub fn load_soundfont(
        &self,
        loader: tutti_nodes_soundfont::tutti_soundfont::BankLoader,
    ) -> Task<Arc<tutti_nodes_soundfont::tutti_soundfont::Bank>, LoadError> {
        self.load_instrument(loader)
    }

    /// Loads an SFZ instrument and the recordings it names in the background.
    ///
    /// [`LoadSfz::open`] reads the `.sfz` file of a path at once, and the task then reads the
    /// recordings. The features `wav`, `aiff`, `flac`, `mp3` and `vorbis` say which recordings can
    /// be read. The result is shared by every node that plays it, as `SfzNode` of
    /// [`tutti_nodes_sfz`](crate::tutti_nodes_sfz) does. The task goes on only while it is kept.
    ///
    /// [`Task::progress`] goes up as the recordings are read. Each counts the same, whatever its
    /// length.
    ///
    /// # Errors
    ///
    /// The task ends with [`LoadError::Read`] if no instrument can be made of the files, with
    /// [`LoadError::Panicked`] if the loader's source panicked, and with [`LoadError::Closed`] if
    /// the session ended first. A recording that is missing does not fail the load: its notes are
    /// silent, and the bank of the result says which were left out.
    ///
    /// # Examples
    ///
    /// An instrument that plays a tone the loader makes itself, so it needs no recording:
    ///
    /// ```
    /// use tutti_session::Session;
    /// use tutti_session::tutti_nodes_sfz::LoadSfz;
    ///
    /// let name = format!("tutti-session-load-sfz-{}.sfz", std::process::id());
    /// let path = std::env::temp_dir().join(name);
    /// std::fs::write(&path, "<region> sample=*sine")?;
    ///
    /// let (session, _offline) = Session::builder().offline::<u32>()?;
    /// let instrument = session.load_sfz(LoadSfz::open(&path)?).wait()?;
    /// assert_eq!(instrument.bank().len(), 1);
    /// # std::fs::remove_file(&path)?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// [`LoadSfz::open`]: crate::tutti_nodes_sfz::LoadSfz::open
    #[cfg(feature = "sfz")]
    pub fn load_sfz<S>(
        &self,
        loader: tutti_nodes_sfz::LoadSfz<F, S>,
    ) -> Task<Arc<tutti_nodes_sfz::LoadedSfz<F>>, LoadError>
    where
        S: tutti_nodes_sfz::tutti_sfz::SampleSource + 'static,
        tutti_nodes_sfz::LoadSfz<F, S>: Send,
    {
        self.load_instrument(loader)
    }

    #[cfg(any(feature = "soundfont", feature = "sfz"))]
    fn load_instrument<L: InstrumentLoader>(&self, loader: L) -> Task<L::Instrument, LoadError> {
        let (reporter, task) = Task::new(|| LoadError::Closed);
        self.0.worker.add(instrument_job(loader, reporter));
        self.0.output.wake_driver();
        task
    }
}

#[cfg(feature = "cpal")]
impl<Id: NodeId> Session<Id> {
    /// Creates a session that plays on the default sound card, until the last handle is dropped. So
    /// keep it in a variable: after `Session::start()?.patch(song)?;` nothing is heard.
    ///
    /// It is [`Session::builder`] with nothing changed, and
    /// [`start`](crate::SessionBuilder::start). Having no sound card is not an error, because the
    /// user can plug one in later: [`output_state`](Self::output_state) and
    /// [`events`](Self::events) tell.
    ///
    /// Its samples are [`f32`]. For another type, use [`builder`](Self::builder) and
    /// [`sample_type`](crate::SessionBuilder::sample_type).
    ///
    /// # Errors
    ///
    /// [`StartError`], if a thread cannot be started.
    ///
    /// # Examples
    ///
    /// A quiet tone for a second:
    ///
    /// ```no_run
    /// use std::thread;
    /// use std::time::Duration;
    ///
    /// use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
    /// use tutti_session::{Key, Session, Speakers, node, wire};
    /// use tutti_units::{Amplitude, Hz};
    ///
    /// const TONE: Key<OscillatorControls> = Key::new(1);
    ///
    /// let session = Session::start()?;
    /// session.patch((
    ///     node(TONE, OscillatorWave::Sine, |wave| {
    ///         Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
    ///     }),
    ///     wire(TONE, Speakers),
    /// ))?;
    /// thread::sleep(Duration::from_secs(1));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn start() -> Result<Self, StartError> {
        SessionBuilder::new().start()
    }
}

impl<Id, F: SessionSample> Session<Id, F> {
    /// Returns what happens to the session, such as the loss of the sound card.
    ///
    /// Each call gives a list of its own. The first one also has what happened since the session
    /// was started, and the others what happens from now on. So call it right after the start:
    /// later, the first events can be old ones.
    ///
    /// # Examples
    ///
    /// Showing the user when the sound card changes:
    ///
    /// ```no_run
    /// use tutti_session::tutti_audio_device::ConnectionEvent;
    /// use tutti_session::{Event, Session};
    ///
    /// fn show_device(session: &Session) {
    ///     let mut events = session.events();
    ///     std::thread::spawn(move || {
    ///         // Ends when the session does.
    ///         while let Some(event) = events.wait_next() {
    ///             match event {
    ///                 Event::Output(ConnectionEvent::Opened(device)) => println!("on {}", device.name),
    ///                 Event::Output(ConnectionEvent::Lost { error, .. }) => println!("no sound: {error}"),
    ///                 Event::Output(ConnectionEvent::Ended { error, .. }) => {
    ///                     println!("no sound any more: {error}");
    ///                 }
    ///                 _ => {}
    ///             }
    ///         }
    ///     });
    /// }
    /// ```
    #[must_use]
    pub fn events(&self) -> Events<Event<Id>> {
        self.0.output.event_sender.subscribe()
    }

    /// Returns where the connection of the output is: which device plays, or why none does.
    ///
    /// It is `None` if there is no connection: the session renders
    /// [offline](crate::SessionBuilder::offline), or its [`Driver`](crate::Driver) was dropped. A
    /// connection that [ended](ConnectionState::Ended) stays so, and the session is closed then:
    /// start another one.
    ///
    /// While a web page [waits for a click](ConnectionState::WaitingForUser), a change that has
    /// waited half a second ends as [`NotHeard`](crate::ChangeResult::NotHeard), so that an app may
    /// wait for it before it shows what to click on. It is also so for a moment whenever a page
    /// opens a device.
    ///
    /// The next device can begin with an older patch for one block, before the last one. That
    /// happens if the older one was on its way to the audio thread when the last one was made.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::Session;
    ///
    /// let (session, _offline) = Session::builder().offline::<u32>()?;
    /// assert_eq!(session.output_state(), None);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn output_state(&self) -> Option<ConnectionState> {
        self.0.output.state()
    }

    /// Returns the devices that there were at the last search, to choose one of for
    /// [`set_output`](Self::set_output) by its [id](ListedDevice::id). All of them, also those
    /// that the config leaves out.
    ///
    /// It is empty while there is no connection, and until the first search is done.
    /// [`ConnectionEvent::DevicesChanged`](tutti_audio_device::ConnectionEvent::DevicesChanged)
    /// tells when it changes after that.
    #[must_use]
    pub fn output_devices(&self) -> Vec<ListedDevice> {
        self.0.output.devices()
    }

    /// Returns which device the session is to play on, and how, as it was last set.
    ///
    /// Another one can play now, if that one is missing: see [`output_state`](Self::output_state).
    #[must_use]
    pub fn output_config(&self) -> ConnectionConfig {
        self.0.output.config()
    }

    /// Changes which device the session plays on, and how. Call it when the user has chosen another
    /// one.
    ///
    /// The call does not wait for the device. The sound fades out and goes on from where it was, on
    /// the new device or on one that takes its place. [`Event::Output`] tells how that goes.
    ///
    /// There is no event if nothing changes for the listener:
    ///
    /// - The device that plays goes on, for example because only the
    ///   [`latency_offset`](ConnectionConfig::latency_offset) is another one, or only what may play
    ///   instead of a chosen device that is there.
    /// - No device played before, and none opens now for the same reason.
    ///
    /// So show the user the [`output_state`](Self::output_state), and do not wait for an event. An
    /// [offline](crate::SessionBuilder::offline) session plays on no device, and only keeps the
    /// configuration.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::tutti_audio_device::DeviceId;
    /// use tutti_session::{ConnectionConfig, Session};
    ///
    /// fn choose_device(session: &Session, id: Option<DeviceId>) {
    ///     let mut config = session.output_config();
    ///     config.device = id;
    ///     session.set_output(config);
    /// }
    /// ```
    pub fn set_output(&self, config: ConnectionConfig) {
        self.0.output.set_config(config);
    }

    /// Closes the device and opens the best one again, also one that did not open before. Call it
    /// when the user asks to try again.
    ///
    /// The sound fades out, and goes on from where it was. The events are those of
    /// [`set_output`](Self::set_output).
    pub fn reopen_output(&self) {
        self.0.output.reopen();
    }
}

impl<Id, F: SessionSample> Session<Id, F> {
    /// Returns the controls of the transport: play, stop, seek, the loop, the tempo and the
    /// position.
    #[must_use]
    pub fn transport(&self) -> TransportControls {
        TransportControls::new(Arc::clone(&self.0.transport))
    }
}

impl<Id, F: SessionSample> Clone for Session<Id, F> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<Id, F: SessionSample> fmt::Debug for Session<Id, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

/// The last patch has no node with this id and the controls of its key.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the session has no node {0:?}")]
pub struct UnknownNode<Id: fmt::Debug>(pub Id);

/// What a session is made of. Its handles use it, and so does the driver or the renderer of it.
///
/// Where several locks are held, they are taken in the order of the fields.
pub(crate) struct SessionState<Id, F: SessionSample> {
    node_context: NodeContext,
    /// Held while a patch is made, with code of the app in it.
    nodes: Mutex<Nodes<Id, F>>,
    graph_state: Mutex<GraphState<F>>,
    transport: Arc<SessionTransport>,
    /// The controls of the nodes in the last patch. The lock is held only for moments, so reading
    /// them waits for no patch.
    controls: Mutex<ControlsMap<Id>>,
    pub(crate) worker: Worker,
    pub(crate) output: SessionOutput<Id>,
    work_queue: WorkQueue,
}

/// One that waits until the nodes are ready.
struct ReadyWaiter {
    reporter: TaskReporter<(), ReadyError>,
    click_wait: ClickWait,
}

/// Why [`Session::ready`] gave no readiness.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReadyError {
    /// No block is rendered, so no node gets ready: there is no sound card to open, a web page
    /// waits for the user to click, or the session is
    /// [offline](crate::SessionBuilder::offline) and not all nodes are ready yet.
    NotRendered,
    /// The session is closed.
    Closed,
}

impl fmt::Display for ReadyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotRendered => "nothing is rendered, so the nodes do not get ready",
            Self::Closed => "the session is closed",
        })
    }
}

impl std::error::Error for ReadyError {}

struct GraphState<F: SessionSample> {
    graph: Graph<F>,
    /// The changes the renderer was sent, each until it runs, with what says from which frame on
    /// it is heard.
    sent_changes: Vec<(Generation, Sent, PendingChange)>,
    /// The newest graph that was sent.
    newest_sent: Option<Generation>,
    /// Who waits until the nodes of the graph are ready. Under the graph's lock, so that one who
    /// asks after a later move of the song cannot get the answer for before it.
    ready_waiters: Vec<ReadyWaiter>,
    is_closed: bool,
}

/// What a change was sent with.
#[derive(Clone, Copy)]
struct Sent {
    /// The latency of the graph's outputs.
    latency: Samples,
    /// Whether the change sent a graph.
    has_graph: bool,
    /// The first frame of a block that begins after the change was whole, for a change that sent
    /// no graph or changed something behind its send.
    first_block_after: Option<Frame>,
    /// Whether the graph of the change interrupts sound that is on its way, so that an earlier
    /// patch that is not heard yet by then never is as it was made.
    interrupts_sound: bool,
}

impl<Id: NodeId, F: SessionSample> SessionState<Id, F> {
    /// Returns the inputs of the last patch.
    pub(crate) fn inputs(&self) -> Vec<(Id, InputControls)> {
        let controls = self.controls.lock();
        let nodes = controls.current_controls().iter();
        nodes
            .filter_map(|(id, controls)| Some((id.clone(), find_input_controls(&**controls)?)))
            .collect()
    }
}

#[cfg(test)]
impl<Id, F: SessionSample> Session<Id, F> {
    /// Returns how many nodes the graph has, with those that the session adds itself.
    pub(crate) fn graph_node_count(&self) -> usize {
        self.0.graph_state.lock().graph.topology().nodes().len()
    }
}

/// The node, if it is one of the patch, and what failed.
pub(crate) type NodeFailure<Id> = (Option<Id>, WorkError);

/// Drops an error that may be the last of its kind: that runs code of the app, which must not end
/// the thread that runs this.
pub(crate) fn drop_error<T>(error: T) {
    let _ = catch(|| drop(error));
}

impl<Id: NodeId, F: SessionSample> SessionState<Id, F> {
    pub(crate) fn new(
        graph: Graph<F>,
        nodes: Nodes<Id, F>,
        output: SessionOutput<Id>,
        work_queue: WorkQueue,
    ) -> Self {
        let config = *graph.config();
        let transport = Arc::new(SessionTransport::new(&config, graph.running_reader()));
        transport.set_event_sender(&output.event_sender);
        let node_context = NodeContext {
            config,
            transport: Arc::clone(&transport),
        };
        let mut graph_state = GraphState {
            graph,
            sent_changes: Vec::new(),
            newest_sent: None,
            ready_waiters: Vec::new(),
            is_closed: false,
        };
        // The empty graph is sent at once: the renderer renders nothing before it has one.
        graph_state.send(None, &transport, || false);
        Self {
            node_context,
            nodes: Mutex::new(nodes),
            transport,
            graph_state: Mutex::new(graph_state),
            controls: Mutex::new(ControlsMap::new()),
            worker: Worker::new(),
            output,
            work_queue,
        }
    }
}

impl<Id, F: SessionSample> SessionState<Id, F> {
    /// Returns the sample rate of the session.
    pub(crate) const fn sample_rate(&self) -> SampleRate {
        self.node_context.config.sample_rate()
    }

    /// Returns the controls of each clip of the song, with its id.
    #[cfg_attr(
        not(feature = "export"),
        expect(dead_code, reason = "only the export asks")
    )]
    pub(crate) fn clips(&self) -> Vec<(Id, ClipControls<F>)>
    where
        Id: NodeId,
    {
        let controls = self.controls.lock();
        let nodes = controls.current_controls().iter();
        nodes
            .filter_map(|(id, controls)| {
                let controls: &dyn Any = &**controls;
                let clip: &ClipControls<F> = controls.downcast_ref()?;
                Some((id.clone(), clip.clone()))
            })
            .collect()
    }

    /// Returns whether all nodes of the graph have what a play from here starts with.
    #[cfg(feature = "export")]
    pub(crate) fn is_ready(&self) -> bool {
        self.graph_state.lock().graph.is_ready()
    }

    /// Does the due work of the nodes on this thread, where no thread of the session does it: in a
    /// web page, and offline. Returns how long nothing is due, which is zero if `budget` ran out,
    /// and the first failure that it told the app of.
    pub(crate) fn serve_node_work(&self, budget: Duration) -> (Duration, Option<NodeFailure<Id>>)
    where
        Id: NodeId,
    {
        let mut first_failure = None;
        let idle = self.work_queue.run_for(budget, |failure| {
            let told = self.report_failure(failure);
            if first_failure.is_none() {
                first_failure = told;
            } else {
                drop_error(told);
            }
        });
        (idle, first_failure)
    }

    /// Tells the app that the work of a node failed, or that it reported an error. Returns what it
    /// told, which is nothing for a node that is gone.
    pub(crate) fn report_failure(&self, failure: WorkFailure) -> Option<NodeFailure<Id>>
    where
        Id: NodeId,
    {
        let key = failure.key();
        let is_node_removed = || failure.is_node_removed();
        self.tell_failure(key, failure.error().clone(), is_node_removed)
    }

    /// Tells the app of an error of the node with the number `key`, unless it is gone.
    /// `is_node_removed` is asked under the lock that a patch removes nodes under.
    fn tell_failure(
        &self,
        key: Option<NodeKey>,
        error: WorkError,
        is_node_removed: impl FnOnce() -> bool,
    ) -> Option<NodeFailure<Id>>
    where
        Id: NodeId,
    {
        let id = match key {
            Some(key) if is_patch_node(key) => {
                let nodes = self.nodes.lock();
                // Nothing is told of a node that is gone: by now its number may be that of the
                // node that took its place.
                if is_node_removed() {
                    return None;
                }
                Some(nodes.find_id(key)?)
            }
            _ => None,
        };
        let failure = (id.clone(), error.clone());
        let event = Event::NodeFailed { id, error };
        self.output.event_sender.send(&event);
        Some(failure)
    }

    pub(crate) fn shared_transport(&self) -> Arc<SessionTransport> {
        Arc::clone(&self.transport)
    }

    pub(crate) fn transport(&self) -> &SessionTransport {
        &self.transport
    }

    /// Returns whether a change is on its way to the audio thread.
    pub(crate) fn is_changing(&self) -> bool {
        !self.graph_state.lock().sent_changes.is_empty()
    }

    /// Returns whether one waits until the nodes are ready.
    pub(crate) fn has_ready_waiters(&self) -> bool {
        !self.graph_state.lock().ready_waiters.is_empty()
    }

    /// Ends the waits for readiness that can end: all nodes are ready, or `gives_up` says that no
    /// block is rendered to get them ready.
    pub(crate) fn finish_ready_waits(&self, mut gives_up: impl FnMut(&mut ClickWait) -> bool) {
        let mut graph_state = self.graph_state.lock();
        let waiters = &mut graph_state.ready_waiters;
        waiters.retain(|waiter| !waiter.reporter.is_task_dropped());
        if waiters.is_empty() {
            return;
        }
        let (result, finished) = if graph_state.graph.is_ready() {
            (Ok(()), std::mem::take(&mut graph_state.ready_waiters))
        } else {
            let waiters = &mut graph_state.ready_waiters;
            let finished = waiters.extract_if(.., |waiter| gives_up(&mut waiter.click_wait));
            (Err(ReadyError::NotRendered), finished.collect())
        };
        drop(graph_state);
        // Without the lock: a task that ends wakes code of the app, which may call the session.
        for waiter in finished {
            waiter.reporter.finish(result.clone());
        }
    }

    /// Completes the changes that are heard by now.
    pub(crate) fn complete_heard(&self) {
        self.graph_state.lock().stamp_applied(&self.transport);
        self.transport.complete_heard();
    }

    /// Completes, without a sound card, the changes that are in the frames before `rendered`,
    /// which are all heard. A command that is given now can take effect from `next` on.
    pub(crate) fn complete_rendered(&self, rendered: Frame, next: Frame) {
        self.graph_state.lock().stamp_applied(&self.transport);
        self.transport.advance_offline(rendered, next);
    }

    /// Completes the changes that are not heard yet and that `is_over` returns `true` for. They are
    /// made all the same, and heard when a device plays.
    pub(crate) fn complete_as_not_heard(
        &self,
        mut is_over: impl FnMut(&mut PendingChange) -> bool,
    ) {
        let mut graph_state_guard = self.graph_state.lock();
        let graph_state = &mut *graph_state_guard;
        let changes = graph_state
            .sent_changes
            .iter_mut()
            .map(|(_, _, change)| change);
        let changes = changes.filter_map(|change| is_over(change).then(|| change.clone()));
        let changes: Vec<_> = changes.collect();
        drop(graph_state_guard);
        for change in changes {
            change.finish(Ok(ChangeResult::NotHeard));
        }
        self.transport.complete_as_not_heard(is_over);
    }

    /// Frees what the renderer no longer uses.
    pub(crate) fn free_unused(&self) {
        // A patch that is being built holds the nodes, and there is time after it.
        if let Some(mut nodes) = self.nodes.try_lock() {
            let mut graph_state = self.graph_state.lock();
            if nodes.remove_finished_recordings(&mut graph_state.graph) {
                graph_state.send(None, &self.transport, || false);
            }
        }
        self.graph_state.lock().graph.reclaim();
    }

    /// Ends every change: the renderer is about to go.
    pub(crate) fn close(&self) {
        let mut graph_state = self.graph_state.lock();
        graph_state.is_closed = true;
        let changes = std::mem::take(&mut graph_state.sent_changes);
        // Each says as it is dropped that the session is closed.
        let waiters = std::mem::take(&mut graph_state.ready_waiters);
        drop(graph_state);
        drop(changes);
        drop(waiters);
        self.transport.close();
        self.worker.close();
        self.work_queue.close();
        self.output.event_sender.close();
    }
}

impl<F: SessionSample> GraphState<F> {
    /// Gives each change that the renderer has taken the frame that it is heard by. What the
    /// renderer runs says since when it does, so this is asked before another graph is sent.
    fn stamp_applied(&mut self, transport: &SessionTransport) {
        let graph = &self.graph;
        let since = graph.running().since;
        let applied = self
            .sent_changes
            .extract_if(.., |(sent, _, _)| graph.is_running(*sent));
        for (_, sent, change) in applied {
            let behind = sent.latency + Samples::new(1);
            let graph_end = sent.has_graph.then_some(since + behind);
            let whole = sent.first_block_after.map_or(since, |from| since.max(from));
            let interrupts_from = sent.interrupts_sound.then_some(since);
            transport.complete_when_heard(whole + behind, graph_end, interrupts_from, change);
        }
    }

    /// Sends the graph to the renderer, with `change` waiting for it, or nobody. Returns the
    /// change that ended with that, to finish once no lock is held. It returns `None` if there is
    /// no `change`.
    ///
    /// It calls `after_send` right after the send, also where nothing could be sent, and before
    /// what the send displaced is dropped, which runs code of the app. `after_send` returns
    /// whether it changed anything that sounds.
    fn send(
        &mut self,
        change: Option<PendingChange>,
        transport: &SessionTransport,
        after_send: impl FnOnce() -> bool,
    ) -> Option<(PendingChange, Result<ChangeResult, ApplyError>)> {
        if self.is_closed {
            after_send();
            return change.map(|change| (change, Err(ApplyError::Closed)));
        }
        self.stamp_applied(transport);
        let mut latency = Samples::ZERO;
        // Built before the transport is locked, which holds it up for the send alone: the build
        // takes long, and drops processors, whose drops may call the transport.
        let sent = loop {
            let prepared = match self.graph.prepare_commit() {
                Ok(prepared) => prepared,
                Err(CommitError::Disconnected) => break Err(ApplyError::Closed),
                Err(error) => break Err(ApplyError::Commit(error)),
            };
            latency = prepared.output_latency().get();
            match transport.change_latency(latency, || prepared.send()) {
                Ok(commit) => break Ok(commit),
                // The renderer took the graph this one was to replace: build it to follow that.
                Err(SendError::Overtaken) => {}
                Err(_) => break Err(ApplyError::Closed),
            }
        };
        let is_changed_after = after_send();
        // Read after `after_send`: a block that began before it may not have what it changed.
        // Nobody can stamp the change in between, as the graph is locked.
        let next_frame = transport.next_frame();
        // What the send displaced, with the transport unlocked.
        self.graph.reclaim();
        let commit = match sent {
            Ok(commit) => commit,
            Err(error) => return change.map(|change| (change, Err(error))),
        };
        let has_graph = commit.replaced.is_some() || self.newest_sent != Some(commit.generation);
        self.newest_sent = Some(commit.generation);
        let sent = Sent {
            latency,
            has_graph,
            first_block_after: (is_changed_after || !has_graph).then_some(next_frame),
            // What the session sends by itself adds and removes taps, which no sound goes
            // through, so it ends nobody's change.
            interrupts_sound: change.is_some() && commit.interrupts_sound,
        };
        // Its place is that of the change whose graph this one replaced before the renderer took
        // it. A commit that changes nothing sends nothing, and keeps the generation on its way.
        let graph = &self.graph;
        let earlier = self.sent_changes.iter_mut().find(|(sent, _, _)| {
            Some(*sent) == commit.replaced
                || (*sent == commit.generation && !graph.is_running(*sent))
        });
        match (earlier, change) {
            (Some(earlier), Some(change)) => {
                // Where nothing is sent, the graph of the earlier one is still on its way.
                // The graph's answer for a graph that replaces one is against what runs. Where
                // nothing is sent, it has none, and the earlier one's stays.
                let interrupts_sound = if has_graph {
                    sent.interrupts_sound
                } else {
                    earlier.1.interrupts_sound
                };
                let sent = Sent {
                    has_graph: has_graph || earlier.1.has_graph,
                    interrupts_sound,
                    ..sent
                };
                let new = (commit.generation, sent, change);
                let (_, _, replaced) = std::mem::replace(earlier, new);
                return Some((replaced, Ok(ChangeResult::Replaced)));
            }
            // Nobody waits for this graph, so who waited for the last still does.
            (Some(earlier), None) => {
                earlier.0 = commit.generation;
                earlier.1.latency = latency;
            }
            (None, change) => {
                let change = change.map(|change| (commit.generation, sent, change));
                self.sent_changes.extend(change);
            }
        }
        None
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Session<u32>>();
};

#[cfg(test)]
mod failure_tests {
    use super::*;

    /// The speakers and the taps of recordings are nodes of the session, which the app has no id
    /// for.
    #[test]
    fn a_failure_of_no_node_of_the_app_has_no_id() {
        let (session, _offline) = Session::builder().offline::<u32>().unwrap();
        let mut events = session.events();
        for key in [None, Some(NodeKey::new(0))] {
            session
                .0
                .tell_failure(key, WorkError::new("gone"), || false);
            let event = events.try_next();
            assert!(
                matches!(event, Some(Event::NodeFailed { id: None, .. })),
                "{event:?}"
            );
        }
    }
}
