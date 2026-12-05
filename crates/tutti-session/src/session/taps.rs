//! What the session lets the host listen to: the heard tap, the main output meter, the load meter,
//! and (feature `midi`) the engine's MIDI nodes and the `Session::midi` handle.

use tutti_engine::{BlockCounts, Load};
use tutti_graph::{
    CloseError, EventTapId, EventTapOptions, EventTapReader, MeterId, MeterReader, MissingSource,
    NodeKey, PlanTap, TapAlign, TapId, TapOptions, TapReader,
};
use tutti_rt::{Counter, Gauge};
use tutti_units::Samples;

use crate::patch::{KeyError, Owner, SessionEnd};
use crate::session::Role;
use crate::{
    AppKey, ChannelWire, Clock, EventInputPort, EventOutputPort, EventTapPort, EventWire, InputEnd,
    OutputEnd, OutputPort, Session,
};

/// Why a tap, a meter or an analyzer was not opened on an end. Nothing is
/// opened on either.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TapEndError<K> {
    /// The end's key names no node in the graph: no patch declares it, or its
    /// node was removed by hand.
    #[error(transparent)]
    Key(#[from] KeyError<K>),
    /// The node has no such port.
    #[error(transparent)]
    Missing(#[from] MissingSource),
    /// The end is a node of the session that is closed, retired or not
    /// established.
    #[error("{0:?} names no node of the session: it is closed, retired or not established")]
    NoSuchEnd(SessionEnd),
}

/// The event port an event tap copies: an output or an input end.
#[derive(Clone, Debug)]
pub enum EventTapEnd<K> {
    /// An event output: what the port wrote.
    Output(OutputEnd<K, EventWire>),
    /// An event input: what the node is handed there this block.
    Input(InputEnd<K, EventWire>),
}

impl<K> From<OutputEnd<K, EventWire>> for EventTapEnd<K> {
    fn from(end: OutputEnd<K, EventWire>) -> Self {
        Self::Output(end)
    }
}

impl<K> From<InputEnd<K, EventWire>> for EventTapEnd<K> {
    fn from(end: InputEnd<K, EventWire>) -> Self {
        Self::Input(end)
    }
}

impl<K: AppKey, C: Clock> Session<K, C> {
    /// Opens the tap on **what the engine renders**: every output channel at
    /// the device's width, after the declick fader. It is the engine's f32
    /// output buffer, not the device's bytes: the device layer clamps a long
    /// callback to its `MAX_FRAMES` and converts to the device's sample type
    /// after the engine has written the tap. It is read through the same
    /// [`TapReader`] as a plan tap, and is the default way to record what the
    /// output sounds like. A transport stop fades in it as it does in the
    /// engine's output, so a take has no click there; [`open_main_output_tap`](Self::open_main_output_tap) is the
    /// pre-fader signal of the graph, aligned by the compiler, and steps at a
    /// stop for a transport-gated source.
    ///
    /// It is written by the engine, on every path that renders through it: a
    /// device callback, [`render`](Self::render), and a block the engine
    /// refuses (silence, whole frames, so a take keeps its timing). An export
    /// forks the graph and renders without the engine, so it never writes to
    /// it. There is one at a time, and the latest open wins: opening again
    /// ends the earlier reader: it answers `Pull::Ended` once drained. Its ring holds `capacity`
    /// frames and what the reader does not drain in time is dropped and
    /// counted ([`TapReader::take_lost`](tutti_graph::TapReader::take_lost)).
    ///
    /// The reader is returned at once. The tap is the one pending install,
    /// pushed to the audio thread when it has room, and its writes start at the
    /// first render that begins after the push, as a plan tap's start at its
    /// commit. The push is made by this call, or else by the next
    /// [`Reclaim`](crate::Phase::Reclaim) phase or [`render`](Self::render).
    /// The tap is closed by [`close_heard_tap`](Self::close_heard_tap) or, once
    /// its reader is dropped, by the next [`Reclaim`](crate::Phase::Reclaim)
    /// phase. The width is the device's when the session was built: a restart
    /// onto a device of another width counts the tap's blocks lost until it is
    /// opened again.
    pub fn open_heard_tap(&mut self, capacity: Samples) -> TapReader<C::Float> {
        let (taps, layout) = &mut self.output.taps;
        taps.open(*layout, capacity)
    }

    /// Closes the tap [`open_heard_tap`](Self::open_heard_tap) opened, now
    /// rather than at the [`Reclaim`](crate::Phase::Reclaim) phase that follows a
    /// dropped reader. The reader keeps what it was written, then answers `Pull::Ended`. With no tap open
    /// it does nothing. The writes stop from the first render that begins after
    /// the push, as an open's start.
    pub fn close_heard_tap(&mut self) {
        self.output.taps.0.close();
    }

    /// Claims the reader reopened under `id`
    /// ([`crate::SessionEvent::MainOutputReaderReopened`]): held until then.
    ///
    /// # Errors
    ///
    /// [`NotReopened`](crate::NotReopened) when none is held under `id`.
    pub fn take_reopened(
        &mut self,
        id: crate::MainOutputReader,
    ) -> Result<crate::Reopened<C::Float>, crate::NotReopened> {
        self.graph.take_reopened(id)
    }

    /// Opens a plan tap on `sources`, one lane each: what
    /// [`Taps::open_ports`](crate::Taps::open_ports) opens, with the ends of
    /// the patch in place of ports. An instrument's audio end is its strip.
    ///
    /// # Errors
    ///
    /// [`TapEndError::Key`] for an end whose key no patch declares or whose
    /// node was removed by hand, [`TapEndError::NoSuchEnd`] for an end of the
    /// session that names no node, [`TapEndError::Missing`] for a port its node
    /// does not have. The first end that fails is named and nothing is opened.
    pub fn open_tap(
        &mut self,
        sources: &[OutputEnd<K, ChannelWire>],
        options: TapOptions,
    ) -> Result<PlanTap<C::Float>, TapEndError<K>> {
        let ports = self.output_ports(sources)?;
        Ok(self.graph.taps().open_ports(&ports, options)?)
    }

    /// Closes the tap `id` ([`PlanTap::id`]) now, as
    /// [`Taps::close`](crate::Taps::close) does.
    ///
    /// # Errors
    ///
    /// [`CloseError::Tap`] when no tap `id` is open.
    pub fn close_tap(&mut self, id: TapId) -> Result<(), CloseError> {
        self.graph.taps().close(id)
    }

    /// Opens a tap on the graph's main outputs, `capacity` frames a lane:
    /// [`Taps::open_main_output`](crate::Taps::open_main_output), the signal
    /// of the graph before the device fold and the declick, which is not what
    /// [`open_heard_tap`](Self::open_heard_tap) reads. Closed by
    /// [`close_tap`](Self::close_tap).
    ///
    /// # Errors
    ///
    /// [`MissingSource`] for an output wired to a port its node does not
    /// have.
    pub fn open_main_output_tap(
        &mut self,
        capacity: Samples,
    ) -> Result<PlanTap<C::Float>, MissingSource> {
        self.graph.taps().open_main_output(capacity)
    }

    /// Opens a tap on one event port, an output end or an input end:
    /// [`Taps::open_event`](crate::Taps::open_event) with the end of the
    /// patch in place of the port.
    ///
    /// # Errors
    ///
    /// [`TapEndError::Key`] for a key no patch declares or whose node was
    /// removed by hand, [`TapEndError::NoSuchEnd`] for an end of the session
    /// that names no node, [`TapEndError::Missing`] for a port its node does not
    /// have.
    pub fn open_event_tap(
        &mut self,
        source: impl Into<EventTapEnd<K>>,
        options: EventTapOptions,
    ) -> Result<EventTapReader, TapEndError<K>> {
        let port: EventTapPort = match source.into() {
            EventTapEnd::Output(end) => self.event_output_port(&end)?.into(),
            EventTapEnd::Input(end) => self.event_input_port(&end)?.into(),
        };
        Ok(self.graph.taps().open_event(port, options)?)
    }

    /// Closes the event tap `id` ([`EventTapReader::id`]) now, as
    /// [`Taps::close_event`](crate::Taps::close_event) does.
    ///
    /// # Errors
    ///
    /// [`CloseError::EventTap`] when no event tap `id` is open.
    pub fn close_event_tap(&mut self, id: EventTapId) -> Result<(), CloseError> {
        self.graph.taps().close_event(id)
    }

    /// Declares a level meter on `sources`, one channel each, and returns its
    /// reader, off until [`enable`](MeterReader::enable):
    /// [`Meters::open`](crate::Meters::open) with ends in place of ports.
    ///
    /// # Errors
    ///
    /// As [`open_tap`](Self::open_tap).
    pub fn open_meter(
        &mut self,
        sources: &[OutputEnd<K, ChannelWire>],
        align: TapAlign,
    ) -> Result<MeterReader, TapEndError<K>> {
        let ports = self.output_ports(sources)?;
        Ok(self.graph.meters().open(&ports, align)?)
    }

    /// Closes the meter `id` ([`MeterReader::id`]) now, as
    /// [`Meters::close`](crate::Meters::close) does.
    ///
    /// # Errors
    ///
    /// [`CloseError::Meter`] when no meter `id` is open.
    pub fn close_meter(&mut self, id: MeterId) -> Result<(), CloseError> {
        self.graph.meters().close(id)
    }

    /// Opens a tap on `sources` ([`open_tap`](Self::open_tap)) and an
    /// [`Analyzer`](crate::Analyzer) over it: the meter `analysis` builds, bound
    /// to the graph's rate and the tap's width, fed what the tap holds each
    /// time the app drains it ([`Analyzer::pending`](crate::Analyzer::pending)).
    /// The analysis is bound the way [`Session::analyze`](crate::Session::analyze)
    /// binds it to a wave ([`AudioContext`](crate::AudioContext),
    /// [`AudioInput`](crate::AudioInput)). `options` are the tap's: its capacity
    /// and its alignment. An app that awaits frames awaits
    /// [`Analyzer::notified`](crate::Analyzer::notified). A rate change after
    /// the open is not followed.
    ///
    /// # Errors
    ///
    /// [`AnalyzerError::End`](crate::AnalyzerError::End) as
    /// [`open_tap`](Self::open_tap),
    /// [`Measure`](crate::AnalyzerError::Measure) when the analysis cannot be
    /// bound to the graph's rate and the tap's width, and
    /// [`Bind`](crate::AnalyzerError::Bind) when the tap's width has no view of
    /// the kind the meter takes. Nothing is opened on an error.
    #[cfg(feature = "analyze")]
    pub fn open_analyzer<A>(
        &mut self,
        sources: &[OutputEnd<K, ChannelWire>],
        analysis: A,
        options: TapOptions,
    ) -> Result<crate::Analyzer<A, C::Float>, crate::AnalyzerError<K>>
    where
        A: tutti_measure::Measure<C::Float>,
        A::Context: crate::AudioContext,
        for<'a> <A::Meter as tutti_measure::StreamMeter>::Input<'a>:
            crate::AudioInput<'a, C::Float>,
    {
        let ports = self.output_ports(sources)?;
        self.graph.taps().analyzer_over(&ports, analysis, options)
    }

    /// The node an end names, the way a wire's end names it: under a key, an
    /// instrument's audio leaves its strip and everything else is the node; a
    /// session end is the node the session holds for it.
    ///
    /// # Errors
    ///
    /// [`TapEndError::Key`] as [`declared_any`](Self::declared_any) for a key,
    /// [`TapEndError::NoSuchEnd`] for a session end that names no node.
    fn node_of(&self, owner: &Owner<K>, role: Role) -> Result<NodeKey, TapEndError<K>> {
        match owner {
            Owner::App(key) => {
                self.declared_any(key)?;
                Ok(self.declared.at(key, role))
            }
            Owner::Session(end) => self
                .session_nodes()
                .node(end)
                .ok_or_else(|| TapEndError::NoSuchEnd(end.clone())),
        }
    }

    /// The graph's output port a channel end names.
    fn output_port(&self, end: &OutputEnd<K, ChannelWire>) -> Result<OutputPort, TapEndError<K>> {
        let (owner, role, channel) = end.channel();
        Ok(OutputPort::new(self.node_of(owner, role)?, channel))
    }

    /// The graph's event output port an event end names.
    fn event_output_port(
        &self,
        end: &OutputEnd<K, EventWire>,
    ) -> Result<EventOutputPort, TapEndError<K>> {
        let (owner, port) = (&end.owner, end.port);
        Ok(EventOutputPort::new(self.node_of(owner, Role::Node)?, port))
    }

    /// The graph's event input port an event end names.
    fn event_input_port(
        &self,
        end: &InputEnd<K, EventWire>,
    ) -> Result<EventInputPort, TapEndError<K>> {
        let (owner, port) = (&end.owner, end.port);
        Ok(EventInputPort::new(self.node_of(owner, Role::Node)?, port))
    }

    fn output_ports(
        &self,
        ends: &[OutputEnd<K, ChannelWire>],
    ) -> Result<Vec<crate::OutputPort>, TapEndError<K>> {
        ends.iter().map(|end| self.output_port(end)).collect()
    }

    /// The main output meter: the level of each graph output channel, one
    /// [`Level`](tutti_graph::Level) per channel, with the peak held since
    /// the last read. It is an op of the plan on the outputs, declared and **on**
    /// from the build, so a host that reads it needs to ask for nothing, and every
    /// render feeds it: a device callback,
    /// [`render`](Self::render). It reads before the engine's fold
    /// to the device and its declick, aligned to the outputs' time. A block
    /// the engine refuses (rendered silent because the control side held the
    /// graph for that callback) runs no op, so it does not touch the meter:
    /// the meter holds what it held and counts no frames for it.
    ///
    /// The reader goes to its one consumer, which owns it from here: dropping
    /// it closes the meter at the next [`Reclaim`](crate::Phase::Reclaim)
    /// phase. `None` once taken.
    ///
    /// It follows the outputs as they are re-wired. **A declared main output of
    /// another width replaces it**
    /// ([`Session::declare_main_output_topology`](crate::Session::declare_main_output_topology)):
    /// the reader not yet taken is swapped for the new one, and one taken is
    /// announced by [`SessionEvent::MainOutputReaderReopened`](crate::SessionEvent::MainOutputReaderReopened),
    /// claimed with [`Session::take_reopened`](crate::Session::take_reopened),
    /// and reads closed ([`is_closed`](MeterReader::is_closed)).
    pub fn take_main_output_meter(&mut self) -> Option<MeterReader> {
        self.graph.meters().take_main_output()
    }

    /// The engine's [`Load`]: each block's render time against its
    /// real-time budget, smoothed. Fed by every block the device callback (or,
    /// offline, [`render`](Self::render)) renders. Clones read the one cell.
    pub fn load(&self) -> Gauge<Load> {
        self.output.readings.0.clone()
    }

    /// What the engine's blocks amounted to: blocks timed, blocks over
    /// budget, blocks silenced and events dropped, each cumulative (an app
    /// diffs two readings). Clones read the one cell.
    pub fn blocks(&self) -> Counter<BlockCounts> {
        self.output.readings.1.clone()
    }
}

impl<K: AppKey, C: Clock> Session<K, C> {
    /// The session's MIDI: live inputs, clips, the hardware input's routes
    /// and the outputs.
    #[cfg(feature = "midi")]
    pub fn midi(&mut self) -> crate::Midi<'_, K, C::Float> {
        self.midi_and_ids().0
    }

    /// [`midi`](Self::midi) and, beside it, the source of the ids of the
    /// session's resources: the two borrow disjoint fields, so an open that
    /// mints a peer's id holds both.
    #[cfg(feature = "midi")]
    pub(crate) fn midi_and_ids(
        &mut self,
    ) -> (crate::Midi<'_, K, C::Float>, &mut crate::peer::ResourceIds) {
        let midi = self.midi.open(
            &mut self.graph,
            &self.declared,
            &self.transport,
            self.background.executor().downgrade(),
        );
        (midi, &mut self.resource_ids)
    }
}
