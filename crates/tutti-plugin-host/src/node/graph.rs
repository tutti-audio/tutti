//! The in-process plugin as a graph node, over any [`InProcess`] format: MIDI
//! arrives on an event input, on its frame, and the plugin's MIDI-out leaves
//! on an event output (a plugin that declared `Features::MIDI_OUT`), each
//! event on the frame the plugin gave it.
//!
//! **Parameters** arrive on the same event input: a ramp or a curve segment
//! (a control lane addressed by id, `ForeignLaneConfig`), addressed by
//! the plugin's own parameter id.
//! They go through the out-of-process node's delivery (`host::node`'s
//! `param_delivery` and `param_input`): a slot per parameter declared at
//! load, **changes only** against the value last delivered to the instance,
//! and the same segment points. The block is the chunk: before the plugin
//! processes it, each parameter that moved is set to its latest value in the
//! block is handed to the Processor as [`ProcessContext::params`](tutti_plugin_types::ProcessContext::params), which
//! consumes it as its format does (VST2 sets each queue's last point, as the
//! out-of-process VST2 loader sets a chunk's). The two hosts differ only in
//! that the out-of-process one's chunk is the pipeline's, this one's the
//! graph's block. A block with no Processor in hand (silence, counted in
//! [`BlockLosses::unlent`](crate::BlockLosses::unlent), or in
//! [`BlockLosses::restart_silent`](crate::BlockLosses::restart_silent) while the
//! plugin restarts) or one the Processor
//! failed ([`BlockLosses::failed`](crate::BlockLosses::failed), its cause
//! logged through [`Io::log_plugin`]) delivers nothing, and its values are
//! owed to the next block. Counted in [`NodeControls::param_delivery`].
//!
//! Forkable by state transfer (see its `IntoNode` below, and `fork.rs`). The
//! live node and its fork read the transport the same way: from the block's
//! `Cx`, the transport its input was rendered at (`TransportFeed`).

use std::num::NonZeroUsize;

use arrayvec::ArrayVec;
use tutti_buffers::Float;
use tutti_graph_node::{
    BusOutput, Cx, Event, EventKind, Harmony, HarmonyKind, InBus, IntoNode, Io, MAX_BUSES, Node,
    NodeParts, Offset, OutBus, Prepare, Shape, Status,
};
use tutti_units::{Latency, Samples, Tail};

use super::client::{
    InProcessClient, Inputs, NoteCut, PluginNode, Rendered, poll_processor, render_with,
    take_edits, void_stale_edits,
};
use crate::{NodeControls, param_input};
use tutti_plugin_types::{BlockStatus, ProcessOutput, Processing};
use tutti_plugin_types::{
    Changes, ChannelTable, ChordValue, ExpressiveContext, HostGates, InProcess, Loaded, Processor,
    ScaleValue, TransportInfo, WireMidi, silence,
};

/// A side's handles: one per bus and one for the ports past them.
type Handles<H> = ArrayVec<H, { MAX_BUSES + 1 }>;

/// Every input channel, a bus at a time in port order.
fn channels_in<'s, F: Float>(
    inputs: &tutti_graph_node::Inputs<'s, F>,
    buses: &[InBus],
) -> impl Iterator<Item = &'s [F]> {
    buses.iter().flat_map(|&bus| inputs.bus(bus).channels())
}

impl<L: Loaded + 'static, F: Float> Node<F> for PluginNode<L, F>
where
    L::Processor: 'static,
{
    /// The plugin's channels, one event input (MIDI and parameter events; a
    /// param event scheduled to the node arrives here),
    /// and a MIDI event output for a plugin that declared MIDI out; its
    /// latency and tail as the control side last read them. The plugin reports its tail apart from
    /// its latency, so the tail excludes latency as [`Shape::tail`] asks.
    fn shape(&self) -> Shape {
        let this = &self.client;
        let rate = this.sample_rate;
        // The plugin's figures as the control side last re-read them, whether
        // or not it holds the instance now: nothing is dispatched to the
        // plugin here. In process the instance publishes them at every step; a
        // served plugin's bridge thread re-reports them.
        let (latency, tail) = this.figures.get();
        // The plugin's own latency, and what the Processor adds to it (the
        // served pipeline's chunk).
        let latency = Latency::new(Samples::new(latency.get() + this.pipeline.get()));
        this.declared
            .event_shape(this.features)
            .event_input_capacity(this.event_input)
            .latency(latency)
            // The ceiling: the plugin's claim, raised by what a probe measured
            // (empty until a probe ran with `--measure`), never lowered.
            .tail(Processing::new(tail).ceiling(rate))
    }

    /// The rate (pending for the plugin, dispatched from the main thread; a
    /// fork's dispatched here). Control thread.
    ///
    /// The parameter delivery's point room follows the largest block, and
    /// the segments in flight are dropped (as a re-prepare starts the node
    /// over); what was delivered to the plugin is kept.
    fn prepare(&mut self, p: &Prepare) {
        let this = &mut self.client;
        // What the event input is declared to take in a block: the notes the
        // node delivers (its own intake, at most the Processor's input room,
        // `Processor::event_input`, the last one seen while it is away) and
        // the param-event rate's count for the block a parameter above them. A served plugin has a
        // second cut at its chunk (`Processor::event_input`).
        this.event_input = this.event_bound(p.max_block());
        // The wait of an out-of-process fork follows the graph's mode on every
        // prepare, whether or not the Processor is in hand: the node's only
        // say over it.
        this.drive_wait(p);
        this.follow(p);
        // A chunked Processor's delivery chunk is its own (`Processor::chunk`),
        // and it starts counting from here.
        this.phase = Samples::new(0);
        this.drop_chunk();
        let chunk = this
            .rt
            .held()
            .and_then(|processor| processor.chunk())
            .map(NonZeroUsize::get);
        this.params
            .prepare(chunk.unwrap_or_else(|| p.max_block().get()));
        this.segments.prepare(this.params.room());
    }

    /// A parked node (bypassed) answers its Processor's handoff: a recall the
    /// control side raised (a restart, a commit's relend, a rate change) is
    /// returned, and a Processor on offer is taken. Wait-free; renders nothing.
    fn poll_parked(&mut self) {
        let _ = self.client.rt.poll(Processor::stop);
    }

    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_, F>) -> Status {
        let Self {
            client: this,
            tempo,
        } = self;
        let size = io.frames();
        // The render's helpers for this block's `process` calls, `None` inside a
        // spread block.
        let helpers = io.helpers();
        // The MIDI a reset or a re-prepare dropped with the chunk in flight.
        if this.owed_lost > 0 {
            io.count_lost(std::mem::take(&mut this.owed_lost));
        }
        if this.silenced.holds() {
            // The plugin was not told this node's rate (`Instance::reconcile`), or runs at
            // the rate it kept after refusing it: silence, not audio at another
            // rate. A Processor the control side recalls is still handed back.
            // The node returns `Silent`, never `Idle`, and has an event input,
            // so the executor keeps calling it. A note sounding when the mute
            // begins is cut: the refused change deactivated the plugin and
            // activated it anew (`HostOp::Reconfigure`), and `Processor::reset`
            // is called only by this node's `reset`, so nothing resumes it;
            // the activation that ends the mute starts clear again.
            let _ = this.rt.poll(Processor::stop);
            // The MIDI the block carries is not delivered: counted, and the
            // rest of a SysEx open in it is skipped, as for a block the
            // plugin did not process.
            let midi = io
                .events(this.event_in)
                .as_slice()
                .iter()
                .filter(|e| matches!(e.kind, EventKind::Midi(_)))
                .count() as u64;
            if midi > 0 {
                this.lose_midi(midi);
                io.count_lost(midi);
            }
            return Status::Silent;
        }
        let ports = this.declared.ports;
        let n_in = ports.audio_in().count() as usize;
        let n_out = ports.audio_out().count() as usize;
        // The plugin's channels are a list in its bus order: the graph's
        // buffers are reached a bus at a time, in that order.
        let (ins_by_bus, outs_by_bus): (Handles<InBus>, Handles<OutBus>) = (
            ports.input_handles().collect(),
            ports.output_handles().collect(),
        );
        let gates = this.gates;
        // Between blocks: take a Processor on offer, or hand this one back
        // (stopped) when the control side recalled it. Taken once, here, so
        // its chunk (`Processor::chunk`) is read from the one the block runs.
        let note_bound = this.note_bound();
        let (mut processor, away) = poll_processor(&mut this.rt);
        // The write of the table the last piece a Processor ran lent.
        let mut table_taken: Option<tutti_rt::Generation> = None;
        // A plugin that asked to be processed again is not reported idle by
        // this block, whatever it answers.
        let asked = processor.is_some() && this.requested.take();
        let chunk = processor
            .as_deref()
            .and_then(Processor::chunk)
            .map(NonZeroUsize::get);
        // No clamp and no size check: the Processor splits a block longer than
        // the one the plugin was told.
        let events = io.events(this.event_in);
        let out = this.event_out;
        let sends = out.is_some();
        // One lend of the project's tempo map for the block, ended with it.
        let map = tempo.lend();
        let mut view = map.view(cx.env.sample_rate);
        let mut lost = 0u64;

        if let Some(chunk) = chunk {
            // **A chunked Processor** (`Processor::chunk`): the block is cut at
            // the chunk edges, counted from `prepare` and every `reset`, and
            // each piece is one `process`, with the transport at its first
            // frame and the changes inside it. A piece of a chunk begins the
            // delivery's chunk at the chunk's first frame and ends it at its
            // last: the parameter changes in the context are the chunk's so
            // far, on chunk frames.
            let mut phase = this.phase.get();
            if phase >= chunk {
                // A Processor with another chunk took over.
                phase = 0;
            }
            this.out_events.clear();
            let mut block = this.transport.lend(gates);
            let (inputs, mut outputs) = io.split();
            this.causes.begin();
            let mut harmony_dropped = 0u64;
            let mut out_dropped = 0u64;
            // The block's cut of notes past the bound, across its pieces.
            let mut cut = NoteCut::new(note_bound);
            // Whether every piece of the block was asleep (`asleep`): one that
            // was not, or did not run, keeps the node called.
            let mut slept = true;
            let mut at = 0;
            while at < size {
                let n = (chunk - phase).min(size - at);
                // `at < size` here: the piece has frames.
                let start =
                    Offset::new(Samples::new(at), Samples::new(size)).expect("inside the block");
                if phase == 0 {
                    this.params.begin();
                    this.intake.new_chunk();
                }
                // The host's writes since the last piece, on this piece's
                // first frame; a node with no Processor leaves them in their
                // slots.
                if processor.is_some()
                    && let Some(swept) = take_edits(
                        this.edits.as_ref(),
                        &mut this.params,
                        phase,
                        Samples::new(chunk),
                    )
                {
                    this.drained = swept;
                }
                this.midi.clear();
                this.chords.changes.clear();
                this.scales.changes.clear();
                let midi = &mut this.midi;
                let intake = &mut this.intake;
                let (chords, scales) = (&mut this.chords, &mut this.scales);
                let mut midi_dropped = 0u64;
                // The controller map, lent for this piece's walk.
                let mut table = this.midi_map.lend();
                param_input::take(
                    events.as_slice(),
                    events.params(),
                    at,
                    n,
                    phase,
                    Samples::new(chunk),
                    cx,
                    &mut this.segments,
                    &mut this.params,
                    |e, frame, params| match e.kind {
                        EventKind::Midi(ump) => {
                            // A mapped controller is a parameter point, not MIDI.
                            if table.take(params, frame, Samples::new(chunk), ump) {
                                return;
                            }
                            // On the piece's frames; `frame` is the chunk's.
                            let event = WireMidi {
                                offset: (frame - phase) as u32,
                                ump,
                            };
                            if cut.admits(&ump) {
                                midi_dropped += intake.push_displacing(midi, event);
                            }
                        }
                        EventKind::Harmony(h) => {
                            harmony_dropped +=
                                push_harmony(chords, scales, gates, h, frame - phase);
                        }
                        EventKind::Resync => {}
                    },
                );
                let walked = table.finish();
                this.params.count_midi_dropped(midi_dropped);
                lost += midi_dropped;

                // The transport across the chunk, one walk over its pieces as
                // the served node walked it: read at the chunk's first frame,
                // scanned for changes in each piece (on chunk frames), and
                // finished at the piece that completes the chunk, which writes
                // the slope to the chunk's end.
                let completes = phase + n == chunk;
                if phase == 0 {
                    this.changes.clear();
                }
                if gates.transport {
                    let over = this.walk.piece(
                        cx,
                        &mut block,
                        &mut view,
                        &mut this.chunk_info,
                        &mut this.changes,
                        size,
                        at,
                        n,
                        phase,
                        chunk,
                    );
                    this.params.count_transport_dropped(over);
                } else if phase == 0 {
                    this.chunk_info = TransportInfo::new(cx.env.sample_rate);
                }

                let piece_midi = this.midi.len();
                let ins: ChannelTable<&[F]> = channels_in(&inputs, &ins_by_bus)
                    .take(n_in)
                    .map(|ch| &ch[at..at + n])
                    .collect();
                let mut outs: ChannelTable<&mut [F]> = outputs
                    .buses(&outs_by_bus)
                    .flat_map(BusOutput::into_channels)
                    .take(n_out)
                    .map(|out| &mut out[at..at + n])
                    .collect();
                // A load since a write was drained voids it before the chunk goes.
                void_stale_edits(this.edits.as_ref(), &mut this.params);
                let rendered = render_with(
                    processor.as_deref_mut(),
                    away,
                    this.params.losses(),
                    &this.params,
                    &mut this.midi,
                    &mut this.out,
                    Inputs {
                        transport: &this.chunk_info,
                        changes: this.changes.as_slice(),
                        expressive: expressive(gates, &this.chords, &this.scales),
                        helpers,
                    },
                    &ins,
                    &mut outs,
                    n,
                );
                if rendered != Rendered::Ran {
                    silence(&mut outs, n);
                }
                if matches!(rendered, Rendered::Ran | Rendered::Failed(_)) {
                    let why = match rendered {
                        Rendered::Failed(why) => Some(why),
                        _ => None,
                    };
                    this.causes.take(&this.out, why, start);
                    // Counted for a failed piece too: the Processor's cursor
                    // moved when it read them.
                    this.params
                        .losses()
                        .input_pulls_refused
                        .add(this.out.input_pulls_refused() as u64);
                }
                slept &= rendered == Rendered::Ran && asleep(&this.out, &outs);
                if rendered == Rendered::Ran {
                    // The plugin took this piece's table and its points.
                    table_taken = Some(walked.generation);
                    this.midi_map.count(walked.untranslatable);
                    // In the chunk the Processor holds until it ships it.
                    this.chunk_midi += piece_midi as u64;
                    this.params.refused(this.out.params_refused() as u64);
                    let losses = this.params.losses();
                    losses
                        .entries_refused
                        .add(this.out.entries_refused() as u64);
                    losses.inputs_refused.add(this.out.input_refused() as u64);
                    // The chords and scales the chunk's list had no room for.
                    harmony_dropped += this.out.harmony_lost() as u64;
                    // What the Processor shipped in this call, and lost.
                    let reported = this.out.midi_lost() as u64;
                    if reported > 0 {
                        this.params.count_midi_dropped(reported);
                        this.intake.lost();
                        lost += reported;
                    }
                    if completes {
                        let handed = !this.out.params_unsent();
                        this.params.handed_off(handed);
                        // The plugin's call that took the chunk's writes has
                        // returned.
                        if handed && let Some(edits) = &this.edits {
                            edits.publish_applied(this.drained);
                        }
                    }
                    if sends {
                        let out_events = &mut this.out.midi_events;
                        tutti_plugin_types::insertion_sort_by_key(out_events, |e| e.offset);
                        for e in out_events.iter() {
                            let frame = (at + e.offset as usize).min(size - 1);
                            // Past the block's room the event is lost, and counted.
                            let fits = this
                                .out_events
                                .try_push(WireMidi {
                                    offset: frame as u32,
                                    ump: e.ump,
                                })
                                .is_ok();
                            out_dropped += u64::from(!fits);
                        }
                    }
                } else {
                    // The chunk cannot be handed over whole: its values are
                    // owed to the next, its MIDI is lost with the piece, and
                    // the SysEx open in it is not completed.
                    this.params.handed_off(false);
                    this.params.count_midi_dropped(piece_midi as u64);
                    lost += piece_midi as u64;
                    this.intake.lost();
                }
                if completes {
                    this.chunk_midi = 0;
                }
                phase = if completes { 0 } else { phase + n };
                at += n;
            }
            this.phase = Samples::new(phase);
            // The block took the table of the last piece a Processor ran; a
            // block none ran lost its points, which no write reaches.
            if let Some(taken) = table_taken {
                this.midi_map.publish(taken);
            }
            drop(block);
            this.transport.advance(size);
            io.count_lost(lost + cut.cut());
            let losses = this.params.losses();
            losses.harmony.add(harmony_dropped);
            losses.midi_out.add(out_dropped);
            this.causes.finish(&io);
            if let Some(out) = out {
                let writer = io.event_out(out);
                let block = Samples::new(size);
                for e in this.out_events.iter() {
                    let _ = writer.push(Event::midi(Offset::clamped(e.offset, block), e.ump));
                }
            }
            // A block that follows an Idle one reads the answers of chunks
            // shipped before the node parked, so the plugin's word on what
            // this one shipped (a wake's) comes a block later: it is not
            // parked again before then.
            let stale = std::mem::take(&mut this.idled);
            this.idled = slept && this.out_events.is_empty() && !stale && !asked;
            return slept_status(&io, this.idled);
        }

        // The event input: its MIDI, in its (sorted) order, past the cap
        // dropped and counted (the list is inline and cannot grow; a SysEx
        // that lost a packet loses the rest of it, `MidiIntake`); its
        // parameter events
        // into the block's changes (`param_input`, the out-of-process node's
        // walk, with the block as the chunk).
        this.midi.clear();
        this.chords.changes.clear();
        this.scales.changes.clear();
        this.params.begin();
        if processor.is_some()
            && let Some(swept) =
                take_edits(this.edits.as_ref(), &mut this.params, 0, Samples::new(size))
        {
            this.drained = swept;
        }
        let midi = &mut this.midi;
        let intake = &mut this.intake;
        let (chords, scales) = (&mut this.chords, &mut this.scales);
        intake.new_chunk();
        let mut midi_dropped = 0u64;
        let mut harmony_dropped = 0u64;
        let mut cut = NoteCut::new(note_bound);
        // The controller map, lent for this block's walk.
        let mut table = this.midi_map.lend();
        param_input::take(
            events.as_slice(),
            events.params(),
            0,
            size,
            0,
            Samples::new(size),
            cx,
            &mut this.segments,
            &mut this.params,
            |e, frame, params| match e.kind {
                EventKind::Midi(ump) => {
                    // A mapped controller is a parameter point, not MIDI.
                    if table.take(params, frame, Samples::new(size), ump) {
                        return;
                    }
                    let event = WireMidi::at(e.offset, ump);
                    if cut.admits(&ump) {
                        midi_dropped += intake.push_displacing(midi, event);
                    }
                }
                // A chord or scale, for a plugin that takes sequencer context
                // (VST 2.4 has no such event, and declares none).
                EventKind::Harmony(h) => {
                    harmony_dropped += push_harmony(chords, scales, gates, h, frame);
                }
                // The walk keeps parameter events for itself; a plugin
                // re-sends nothing.
                EventKind::Resync => {}
            },
        );
        let walked = table.finish();
        this.params.count_midi_dropped(midi_dropped);
        this.params.losses().harmony.add(harmony_dropped);
        io.count_lost(midi_dropped + cut.cut());
        // Built before the plugin is entered: the Processor publishes it to the
        // cell `audioMasterGetTime` reads, then calls `process`.
        let (transport, over) = this.transport.block(
            cx,
            size,
            gates,
            &mut view,
            &mut this.walk,
            &mut this.changes,
        );
        this.params.count_transport_dropped(over);
        // The graph's buffers go to the plugin as they are: the Processor
        // reads them through the channel tables below. Scoped so the tables
        // release `io` before the event output is taken.
        let block_midi = this.midi.len();
        let rendered = {
            let (inputs, mut outputs) = io.split();
            let ins: ChannelTable<&[F]> = channels_in(&inputs, &ins_by_bus)
                .take(n_in)
                .map(|ch| &ch[..size])
                .collect();
            let mut outs: ChannelTable<&mut [F]> = outputs
                .buses(&outs_by_bus)
                .flat_map(BusOutput::into_channels)
                .take(n_out)
                .map(|out| &mut out[..size])
                .collect();
            // A load since a write was drained or owed voids it before the block goes.
            void_stale_edits(this.edits.as_ref(), &mut this.params);
            let rendered = render_with(
                processor,
                away,
                this.params.losses(),
                &this.params,
                &mut this.midi,
                &mut this.out,
                Inputs {
                    transport: &transport,
                    changes: this.changes.as_slice(),
                    expressive: expressive(gates, &this.chords, &this.scales),
                    helpers,
                },
                &ins,
                &mut outs,
                size,
            );
            if rendered != Rendered::Ran {
                silence(&mut outs, size);
            }
            // Read with the buffers still lent: a sleep claims silent output.
            let slept = rendered == Rendered::Ran && asleep(&this.out, &outs);
            (rendered, slept)
        };
        let (rendered, slept) = rendered;
        let processed = rendered == Rendered::Ran;
        if processed {
            this.midi_map.count(walked.untranslatable);
            this.midi_map.publish(walked.generation);
        }
        this.causes.begin();
        if matches!(rendered, Rendered::Ran | Rendered::Failed(_)) {
            let why = match rendered {
                Rendered::Failed(why) => Some(why),
                _ => None,
            };
            this.causes.take(&this.out, why, Offset::ZERO);
            // Counted for a failed block too: the Processor's cursor moved
            // when it read them.
            this.params
                .losses()
                .input_pulls_refused
                .add(this.out.input_pulls_refused() as u64);
        }
        this.causes.finish(&io);
        if processed {
            // The writes the plugin refused, counted dropped.
            this.params.refused(this.out.params_refused() as u64);
            let losses = this.params.losses();
            losses
                .entries_refused
                .add(this.out.entries_refused() as u64);
            losses.inputs_refused.add(this.out.input_refused() as u64);
            // What a Processor says it lost (none that is not chunked does).
            let reported = this.out.midi_lost() as u64;
            if reported > 0 {
                this.lose_midi(reported);
                io.count_lost(reported);
            }
        }
        // Set on the plugin with the block, or owed to the next one.
        let handed = processed && !this.out.params_unsent();
        // What the graph drove into the block the plugin ran: its edit
        // controller is told by the main thread (a host write's own path
        // tells that one). A block that did not go owes its values to the next.
        if handed && let Some(edits) = &this.edits {
            edits.note_driven(this.params.driven());
        }
        this.params.handed_off(handed);
        // The plugin's call that took the block's writes has returned.
        if handed && let Some(edits) = &this.edits {
            edits.publish_applied(this.drained);
        }
        if !processed {
            // The block's MIDI was dropped with it (`render_with`): counted,
            // and the rest of every SysEx open in it is skipped.
            this.lose_midi(block_midi as u64);
            io.count_lost(block_midi as u64);
        }
        if let (Some(out), true) = (out, processed) {
            let out_events = &mut this.out.midi_events;
            tutti_plugin_types::insertion_sort_by_key(out_events, |e| e.offset);
            let writer = io.event_out(out);
            let block = Samples::new(size);
            for e in out_events.iter() {
                let at = (e.offset as usize).min(size - 1);
                if let Some(at) = Offset::new(Samples::new(at), block) {
                    let _ = writer.push(Event::midi(at, e.ump));
                }
            }
        }
        slept_status(&io, slept && !sends && !asked)
    }

    fn reset(&mut self) {
        let this = &mut self.client;
        // The segments in flight stop, as on the out-of-process node; what
        // was delivered to the plugin is kept (the plugin keeps its
        // parameters), and no block's changes are in flight between blocks.
        this.segments.clear();
        this.params.abandon();
        // The Processor's chunk starts over, so a block is cut from here.
        this.phase = Samples::new(0);
        this.drop_chunk();
        // A SysEx open across the reset is not completed past it: its rest
        // is skipped (the Processor drops its own open message, counted).
        this.intake.lost();
        // The Processor clears its own signal state (`Processor::reset`:
        // per format, what the plugin can be asked, and the host's SysEx
        // reassembly). Between blocks on the audio thread, and only if it
        // holds the Processor: the control side holds it while it is recalled,
        // and a rate change that brings the new one starts it clear.
        if let Some(processor) = this.rt.held() {
            processor.reset();
        }
    }

    /// Binds the node's wake: the instance raises it for a recall that waits
    /// and for the plugin's request to be processed again, which a plugin that
    /// slept makes (CLAP's `request_process`) so that it runs on the next block
    /// though the executor parked the node. Control thread.
    fn bind_wake(&mut self, wake: tutti_graph_node::Wake) {
        // A host parameter write raises it too: the executor parks a node with
        // nothing at its ports, and a write is not at one.
        if let Some(edits) = &self.client.edits {
            edits.bind_wake(wake.clone());
        }
        *self.client.wake.lock() = Some(wake);
    }
}

/// Whether the plugin said it is asleep this block, and its audio and MIDI
/// say so too: CLAP's *sleep* means the output is silent, and the executor
/// writes silence for a node it parks, so a plugin that sleeps over sound is
/// not believed.
fn asleep<F: Float>(out: &ProcessOutput, outs: &[&mut [F]]) -> bool {
    out.status() == BlockStatus::Sleep
        && out.midi_events.is_empty()
        && outs.iter().all(|c| c.iter().all(|&x| x == F::lit(0.0)))
}

/// The status a block ends with. A plugin that slept
/// through the whole block rings out nothing: **no tail, and [`Status::Idle`]**,
/// which is what lets the executor park a node with an event input (every
/// instrument): the executor still calls it the moment a note or any input
/// arrives, at that block, so a sleeping plugin is woken on time. Everything
/// else reports nothing: *continue*, *continue if not quiet* and *tail* all
/// leave the declared ceiling standing (a call that reports nothing restores
/// it, which is what a tail status would report), and a format with no
/// per-block status never says anything.
fn slept_status<F: Float>(io: &Io<'_, F>, slept: bool) -> Status {
    if slept {
        io.report_tail(Tail::None);
        Status::Idle
    } else {
        Status::Modified
    }
}

/// The sequencer context a block carries, for a plugin that declared it.
fn expressive<'a>(
    gates: HostGates,
    chords: &'a Changes<ChordValue>,
    scales: &'a Changes<ScaleValue>,
) -> Option<ExpressiveContext<'a>> {
    gates.sequencer_context.then_some(ExpressiveContext {
        chords: Some(chords),
        scales: Some(scales),
        ..ExpressiveContext::default()
    })
}

/// A chord or scale into the piece's harmony at its frame `frame`, for a plugin
/// that takes sequencer context; nothing for one that does not. Past the cap
/// ([`HARMONY_CAPACITY`](tutti_plugin_types::HARMONY_CAPACITY)) it is dropped:
/// returns how many were (one or none), for the node to count.
/// No display text: the degrees are what a plugin acts on.
fn push_harmony(
    chords: &mut Changes<ChordValue>,
    scales: &mut Changes<ScaleValue>,
    gates: HostGates,
    h: Harmony,
    frame: usize,
) -> u64 {
    if !gates.sequencer_context {
        return 0;
    }
    let sample_offset = i32::try_from(frame).unwrap_or(i32::MAX);
    let (root, bass, mask) = (
        i16::from(h.root()),
        i16::from(h.bass()),
        i16::try_from(h.degrees()).unwrap_or(0),
    );
    let kept = match h.kind() {
        HarmonyKind::Chord => chords.add_change(ChordValue {
            sample_offset,
            root,
            bass_note: bass,
            mask,
            text: String::new(),
        }),
        HarmonyKind::Scale => scales.add_change(ScaleValue {
            sample_offset,
            root,
            mask,
            text: String::new(),
        }),
    };
    u64::from(!kept)
}

/// The plugin, inserted as a graph node. Its controls ([`NodeControls`]) are
/// its meter cell (the same cell as [`NodeControls::set_meter`]), so a host can
/// give it the project meter after it has moved into the graph, and its
/// parameter delivery's counters, as an out-of-process plugin's
/// `PluginControls` are. Its [`ForkSource`] forks it **by state transfer**: a
/// second instance of the plugin from the same library, restored from this
/// one's saved state ([`PluginNode::fork_instance`]). So `Editor::fork` (an
/// offline export) renders a graph holding it.
///
/// [`ForkSource`]: tutti_graph_node::ForkSource
impl<L: InProcess + 'static, F: Float> IntoNode<F> for PluginNode<L, F>
where
    L::Processor: 'static,
{
    type Controls = NodeControls;

    fn into_parts(self) -> NodeParts<NodeControls, F> {
        // A plugin with no origin to load again has no fork.
        let fork = super::fork::Fork::of(&self).map(|fork| Box::new(fork) as _);
        let controls = self.client.controls();
        NodeParts::new(Box::new(self), controls, fork, None)
    }
}

impl<L: InProcess, F: Float> InProcessClient<L, F> {
    /// The file and plugin the load opened: its id is the plugin's, whatever the
    /// load chose. `None` for a client built over a plugin that has no origin.
    #[must_use]
    pub fn origin(&self) -> Option<&tutti_plugin_types::PluginRef> {
        self.reload.as_ref().map(|reload| &reload.origin)
    }

    /// The node's controls: its meter cell and its parameter delivery's
    /// counters, the same [`NodeControls`] inserting it hands back. Its block
    /// is the out-of-process node's chunk: a block's points all count as sent,
    /// though a format may take only each parameter's last one, and a block
    /// the plugin did not run (no Processor in hand, or one that failed it;
    /// see [`BlockLosses`](crate::BlockLosses)) loses its MIDI, counted.
    pub fn controls(&self) -> NodeControls {
        NodeControls::new(
            self.transport.meter(),
            self.params.counters(),
            self.midi_translation(),
            std::sync::Arc::clone(&self.figures),
        )
    }
}

/// The owed path needs a block with no Processor in hand, which only code
/// inside the crate can bring about on cue (a rate change that recalls the
/// Processor, through `InProcessClient::inner`); the rest of the
/// node's parameter delivery is pinned against the public API in
/// `tests/vst2_in_process_params.rs`.
#[cfg(test)]
mod owed_tests {
    use tutti_fixtures::main_thread;
    use tutti_plugin_types::MainThreadMarker;
    use tutti_vst2_host::Vst2Loaded;

    use tutti_graph_node::{Event, Node as _, Offset, ParamEvent, ParamRamp};
    use tutti_node_contract::Direct;
    use tutti_units::SampleRate;

    use crate::InProcessClient;
    use tutti_units::ParamId;

    /// The reference VST2 plugin through the generic loader, with a reader of
    /// its parameters' plugin-side values through the handle.
    fn load_client(
        main: MainThreadMarker,
        path: &std::path::Path,
        rate: SampleRate,
    ) -> tutti_plugin_types::IpcResult<(InProcessClient<Vst2Loaded>, impl Fn(i32) -> Option<f64>)>
    {
        let (client, handle) = crate::load_client::<Vst2Loaded, f32>(
            main,
            &tutti_fixtures::pumped_work(),
            &tutti_plugin_types::PluginRef::file(path),
            rate,
        )
        .map_err(|e| e.into_bridge())?;
        let read = move |i: i32| {
            futures_lite::future::block_on(handle.parameter_value(ParamId::new(i as u32)))
                .and_then(Result::ok)
                .map(|v| v.plugin.get())
        };
        Ok((client, read))
    }

    const BLOCK: usize = 64;

    /// A graph prepare at `rate`.
    fn at(rate: SampleRate) -> tutti_graph_node::Prepare {
        tutti_graph_node::Prepare::new(
            rate,
            tutti_buffers::MaxBlock::new(tutti_units::Samples::new(BLOCK)).expect("a block"),
        )
    }

    /// **A fork told its rate off the main thread is refused, not left at the
    /// wrong rate.** A fork's `prepare` dispatches the rate under the main
    /// thread's proof; off that thread it cannot, so the node records the
    /// refusal, renders silence, and only a `prepare` on the main thread clears it.
    ///
    /// The silence `process` renders while refused is not covered here.
    #[test]
    fn a_fork_prepared_off_the_main_thread_is_refused() {
        let main = main_thread();
        let (client, _handle) = load_client(main, tutti_fixtures::vst2_probe(), SampleRate::SR_48K)
            .unwrap_or_else(|e| panic!("in-process load of the probe: {e:?}"));
        let fork = client
            .bind(tutti_fixtures::tempo())
            .fork_instance(main, tutti_graph_node::RenderMode::Realtime)
            .expect("the fork loads on the main thread");
        let (fork, refused) = std::thread::spawn(move || {
            let mut fork = fork;
            fork.follow(&at(SampleRate::SR_96K));
            let refused = fork.silenced.holds();
            (fork, refused)
        })
        .join()
        .expect("the thread returns");
        assert!(refused, "off the main thread the rate cannot be told");
        // The harness thread is not the process's main thread either, so a second
        // `prepare` is refused too: only the main thread's clears the refusal.
        let mut fork = fork;
        fork.follow(&at(SampleRate::SR_96K));
        assert!(
            fork.silenced.holds(),
            "a prepare off the main thread cannot clear it"
        );
    }

    /// **A render mode a prepare off the main thread could not apply is
    /// reported through the handle's invalidations**, as the rate's refusal is,
    /// and is told by the next prepare on the main thread. The mode change is a
    /// main-thread call on every format.
    #[test]
    fn a_render_mode_prepared_off_the_main_thread_is_reported() {
        let main = main_thread();
        let (client, _handle) = load_client(main, tutti_fixtures::vst2_probe(), SampleRate::SR_48K)
            .unwrap_or_else(|e| panic!("in-process load of the probe: {e:?}"));
        let fork = client
            .bind(tutti_fixtures::tempo())
            .fork_instance(main, tutti_graph_node::RenderMode::Realtime)
            .expect("the fork loads on the main thread");
        let prepare = tutti_graph_node::Prepare::new(
            SampleRate::SR_48K,
            tutti_buffers::MaxBlock::new(tutti_units::Samples::new(BLOCK)).expect("a block"),
        )
        .with_render_mode(tutti_graph_node::RenderMode::Offline);
        let fork = std::thread::spawn(move || {
            let mut fork = fork;
            fork.follow(&prepare);
            fork
        })
        .join()
        .expect("the thread returns");
        let reports = fork.inner.lock().pump(main).reports;
        assert!(
            matches!(
                reports.as_slice(),
                [tutti_plugin_types::PluginInvalidation::RenderModeNotApplied { mode }]
                    if *mode == tutti_graph_node::RenderMode::Offline
            ),
            "the refused mode is reported once: {reports:?}"
        );
        assert!(fork.inner.lock().pump(main).reports.is_empty(), "told once");
    }

    /// **A fork's meter cleared while a block held it is freed by its instance's
    /// pump**: the fork's meter cell is its own (the live node's collector does
    /// not hold it), so the pump of the instance the fork runs on is the tick
    /// that frees what the clear retired, with nothing published again.
    #[test]
    fn a_forks_pump_frees_a_meter_cleared_while_a_block_held_it() {
        use tutti_music::{MeterChange, MeterMap, TimeSignature};
        use tutti_timeline::ProjectMeter;
        let main = main_thread();
        let (client, _handle) = load_client(main, tutti_fixtures::vst2_probe(), SampleRate::SR_48K)
            .unwrap_or_else(|e| panic!("in-process load of the probe: {e:?}"));
        let fork = client
            .bind(tutti_fixtures::tempo())
            .fork_instance(main, tutti_graph_node::RenderMode::Realtime)
            .expect("the fork loads on the main thread");
        let meter = fork.transport.meter();
        let mut block = meter.reader();
        meter.set_meter(ProjectMeter::new(MeterMap::new([MeterChange::new(
            tutti_units::Beat::new(0.0),
            TimeSignature::from_numbers(3, 4).expect("3/4"),
        )])));
        {
            // A block in progress across the clear.
            let _held = block.lend();
            meter.clear_meter();
        }
        assert_eq!(meter.retired_len(), 1, "retired, pinned by the block");
        let _ = fork.inner.lock().pump(main);
        assert_eq!(meter.retired_len(), 0, "freed by the fork's pump");
    }

    /// Starts a rate change the way one pending for the main thread's pump
    /// does: the Processor is recalled, so the node's next block hands it
    /// back and renders without it.
    fn recall(inner: &tutti_rt::Mutex<crate::node::instance::Instance<Vst2Loaded>>) {
        let mut instance = inner.lock();
        instance.want(|w| w.with_rate(SampleRate::SR_44K1));
        instance.rate_asked();
        instance
            .reconcile(Some(main_thread()), None)
            .expect("the change starts");
    }

    /// Finishes it: the pump collects the Processor and lends the new one.
    fn pump(inner: &tutti_rt::Mutex<crate::node::instance::Instance<Vst2Loaded>>) {
        let _ = inner.lock().pump(main_thread());
    }

    /// **A block with no Processor in hand owes its values to the next.** A
    /// rate change recalls the Processor across one block that ramps
    /// parameter 1 to 0.75: the block renders silent (one unlent block), the
    /// plugin keeps its default (`1 / 16`, the probe's), nothing is counted
    /// sent and the block is counted deferred. Once the pump has lent the new
    /// Processor, the next block carries no event, and the owed value reaches
    /// the plugin on it.
    #[test]
    fn an_unlent_block_owes_its_values_to_the_next() {
        let (client, read) = load_client(
            main_thread(),
            tutti_fixtures::vst2_probe(),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| {
            panic!(
                "in-process load of the probe at {:?}: {e:?}",
                tutti_fixtures::vst2_probe()
            )
        });
        let inner = std::sync::Arc::clone(&client.inner);
        let controls = client.controls();
        let mut unit = Direct::new(
            client.bind(tutti_fixtures::tempo()),
            SampleRate::SR_48K,
            BLOCK,
        );
        let unit_in = unit
            .node
            .shape()
            .event_input(0)
            .expect("the node declares an event input");
        assert_eq!(read(1), Some(1.0 / 16.0), "the probe's default");
        // The realtime end takes the Processor it was lent.
        unit.block();

        recall(&inner);
        unit.param_events(
            unit_in,
            &[ParamEvent::ramp(
                Offset::of(
                    tutti_units::Samples::new(0),
                    tutti_units::Samples::new(BLOCK),
                ),
                ParamRamp::by_id(ParamId::new(1), 0.75, tutti_units::Samples::new(0)),
            )],
        );
        unit.block();
        pump(&inner);
        assert_eq!(
            controls.block_losses().unlent,
            tutti_units::Blocks::new(1),
            "the block had no Processor"
        );
        assert_eq!(read(1), Some(1.0 / 16.0), "not yet delivered");
        let stats = controls.param_delivery();
        assert_eq!(stats.chunks_deferred, 1);
        assert_eq!(stats.points_sent, 0);

        unit.block();
        assert_eq!(read(1), Some(0.75), "owed to the next block");
        let stats = controls.param_delivery();
        assert_eq!(stats.points_sent, 1);
        assert_eq!(stats.chunks_deferred, 1);
        assert_eq!(stats.points_dropped, 0);
    }

    /// A 60-byte SysEx's ten packets, then a 12-byte one's two, all on
    /// group 1, as graph events at frame 0.
    fn dumps() -> (Vec<Event>, Vec<Event>) {
        use tutti_ump::MidiGroup;
        let packets = |len: usize| {
            let payload: Vec<u8> = (0..len).map(|i| (i % 0x7F) as u8).collect();
            let mut out = Vec::new();
            out.extend(tutti_ump::Sysex7Packets::from_payload(
                MidiGroup::FIRST,
                tutti_ump::Sysex7Payload::try_from(&payload[..]).expect("a 7-bit payload"),
            ));
            let at = Offset::of(
                tutti_units::Samples::new(0),
                tutti_units::Samples::new(BLOCK),
            );
            out.iter().map(|e| Event::midi(at, *e)).collect::<Vec<_>>()
        };
        (packets(60), packets(12))
    }

    /// **A block with no Processor in hand loses its MIDI, counted, and the
    /// SysEx open in it is not completed by its tail.** The dump's first three
    /// packets reach the plugin; the next three go with a block whose
    /// Processor was recalled; the tail and a second dump follow on the new
    /// Processor. The node skips the cut dump's tail; the plugin's host never
    /// completes the cut dump: it drops it at the second dump's `START`.
    #[test]
    fn an_unlent_block_cuts_the_sysex_open_in_it() {
        let (client, _handle) = load_client(
            main_thread(),
            tutti_fixtures::vst2_probe(),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| {
            panic!(
                "in-process load of the probe at {:?}: {e:?}",
                tutti_fixtures::vst2_probe()
            )
        });
        let inner = std::sync::Arc::clone(&client.inner);
        let controls = client.controls();
        let mut unit = Direct::new(
            client.bind(tutti_fixtures::tempo()),
            SampleRate::SR_48K,
            BLOCK,
        );
        let unit_in = unit
            .node
            .shape()
            .event_input(0)
            .expect("the node declares an event input");
        let (cut, next) = dumps();

        unit.events(unit_in, &cut[..3]);
        unit.block();
        recall(&inner);
        unit.events(unit_in, &cut[3..6]);
        unit.block();
        pump(&inner);
        let tail: Vec<Event> = cut[6..].iter().chain(&next).copied().collect();
        unit.events(unit_in, &tail);
        unit.block();

        // The host keeps one SysEx reassembler across activations, so the
        // cut dump is still open on it, and its second `START` drops it.
        let fresh = unit.node.rt.held().expect("the new Processor");
        assert_eq!(fresh.dropped_sysex().get(), 1, "the cut dump, whole");
        assert_eq!(
            controls.dropped_midi_in(),
            (3 + cut.len() - 6) as u64,
            "the unlent block's, and the cut dump's tail"
        );
    }

    /// **A SysEx open across the node's reset is not completed past it, and the plugin's host
    /// dropping that cut dump does not cut the next one.** The cut dump's tail is skipped and
    /// counted; the plugin's host drops the dump whole at the next dump's `START`, as the CLAP
    /// and VST3 hosts do on a plugin reset. That drop is
    /// the host's, counted in its own unit, and the node's open SysEx (the new dump, here
    /// spanning two blocks) is not skipped for it: its `END` reaches the plugin, and no event
    /// beyond the reset's tail counts as lost.
    #[test]
    fn a_sysex_open_across_a_reset_is_skipped_and_the_hosts_drop_does_not_cut_the_next_dump() {
        use tutti_graph_node::Node as _;
        let (client, _handle) = load_client(
            main_thread(),
            tutti_fixtures::vst2_probe(),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| panic!("in-process load of the probe: {e:?}"));
        let controls = client.controls();
        let mut unit = Direct::new(
            client.bind(tutti_fixtures::tempo()),
            SampleRate::SR_48K,
            BLOCK,
        );
        let unit_in = unit
            .node
            .shape()
            .event_input(0)
            .expect("the node declares an event input");
        let (cut, next) = dumps();
        assert!(next.len() >= 2, "fixture: a START and an END");

        unit.events(unit_in, &cut[..3]);
        unit.block();
        unit.node.reset();
        unit.events(unit_in, &cut[3..]);
        unit.block();
        let lost = controls.dropped_midi_in();
        assert_eq!(lost, (cut.len() - 3) as u64, "the reset's tail only");

        unit.events(unit_in, &next[..1]);
        unit.block();
        unit.events(unit_in, &next[1..]);
        unit.block();

        assert_eq!(
            controls.dropped_midi_in(),
            lost,
            "the new dump's END was not skipped for the host's drop"
        );
        assert_eq!(
            unit.node.controls().block_losses().inputs_refused,
            1,
            "the cut dump, whole"
        );
        assert_eq!(
            unit.node.rt.held().expect("lent").dropped_sysex().get(),
            1,
            "the host's own count"
        );
    }
}

#[cfg(test)]
mod harmony_tests {
    use super::*;
    use tutti_plugin_types::HARMONY_CAPACITY;

    /// **A chord and a scale become the plugin's chord and scale changes**,
    /// at their frames, for a plugin that takes sequencer context; a plugin
    /// that does not gets none. Past the inline capacity the rest are dropped
    /// (no allocation).
    #[test]
    fn a_block_is_sent_only_the_feeds_its_gate_allows() {
        let (mut chords, mut scales) = (
            Changes::<ChordValue>::default(),
            Changes::<ScaleValue>::default(),
        );
        let takes = HostGates {
            sequencer_context: true,
            ..HostGates::default()
        };
        let chord = Harmony::chord(65, 69, 0b1001_0001);
        push_harmony(&mut chords, &mut scales, takes, chord, 12);
        let scale = Harmony::scale(69, 0b0101_1010_1101);
        push_harmony(&mut chords, &mut scales, takes, scale, 30);
        let c = &chords.changes[0];
        assert_eq!(
            (c.sample_offset, c.root, c.bass_note, c.mask),
            (12, 65, 69, 0b1001_0001)
        );
        let s = &scales.changes[0];
        assert_eq!(
            (s.sample_offset, s.root, s.mask),
            (30, 69, 0b0101_1010_1101)
        );

        let (mut none_chords, mut none_scales) = (
            Changes::<ChordValue>::default(),
            Changes::<ScaleValue>::default(),
        );
        let chord = Harmony::chord(60, 60, 1);
        push_harmony(
            &mut none_chords,
            &mut none_scales,
            HostGates::default(),
            chord,
            0,
        );
        assert!(none_chords.changes.is_empty());

        for i in 0..100 {
            push_harmony(
                &mut chords,
                &mut scales,
                takes,
                Harmony::chord(60, 60, 1),
                i,
            );
        }
        assert_eq!(chords.changes.len(), HARMONY_CAPACITY, "kept to the cap");
    }
}

#[cfg(test)]
mod restart_silence_tests {
    use std::sync::Arc;

    use tutti_fixtures::main_thread;
    use tutti_node_contract::Direct;
    use tutti_plugin_types::fake::{FakeLoaded, FakePlugin};
    use tutti_plugin_types::{
        Control, Driven, Loaded, MaxBlock, Prepare, RenderMode, RenderModeSupport, Request, Samples,
    };
    use tutti_units::{Blocks, SampleRate};

    use crate::node::instance::Instance;
    use crate::{BlockLosses, PluginNode, Rebinder};

    const BLOCK: usize = 64;

    /// A node over the fake plugin, with its instance, its plugin and what the
    /// node counts: the Processor is on the node's realtime end after its first
    /// block.
    struct Rig {
        unit: Direct<PluginNode<FakeLoaded>>,
        rebinder: Rebinder<FakeLoaded, f32>,
        inner: Arc<tutti_rt::Mutex<Instance<FakeLoaded>>>,
        fake: FakePlugin,
        controls: crate::NodeControls,
    }

    impl Rig {
        fn new(support: RenderModeSupport) -> Self {
            let (fake, loaded) = FakePlugin::new();
            fake.take_render_mode(support);
            let main = main_thread();
            let wiring = Driven::wiring(&loaded, main);
            let descriptor = loaded.info().clone();
            let prepare = Prepare::new(
                SampleRate::SR_48K,
                MaxBlock::new(Samples::new(BLOCK)).expect("a block"),
            );
            let Ok(activation) = loaded.activate(main, prepare) else {
                panic!("the fake activates");
            };
            let client = crate::client_over::<FakeLoaded, f32>(
                activation,
                prepare,
                descriptor,
                &wiring,
                [],
                0,
                None,
            )
            .expect("the fake is narrow");
            let inner = Arc::clone(&client.inner);
            let controls = client.controls();
            let rebinder = client.rebinder(tutti_fixtures::tempo());
            let mut unit = Direct::new(
                client.bind(tutti_fixtures::tempo()),
                SampleRate::SR_48K,
                BLOCK,
            );
            // The realtime end takes the Processor it was lent.
            unit.block();
            Self {
                unit,
                rebinder,
                inner,
                fake,
                controls,
            }
        }

        fn losses(&self) -> BlockLosses {
            self.controls.block_losses()
        }

        /// The main thread's tick: starts a plan the plugin asked for, or
        /// collects the Processor and finishes the one under way.
        fn pump(&self) {
            let _ = self.inner.lock().pump(main_thread());
        }

        fn blocks(&mut self, n: usize) {
            for _ in 0..n {
                self.unit.block();
            }
        }

        /// The plugin's latency changed, which the plugin's restart rules
        /// restart for.
        fn announce_latency(&self) {
            self.fake.set_latency(Samples::new(128));
            Request::LatencyChanged.raise(self.fake.request_flags());
            self.pump();
        }
    }

    /// **The blocks between a plugin's own restart request and the
    /// Processor's return are counted as restart-silent and never as unlent**,
    /// and the block that takes the new Processor is processed and counted in
    /// neither.
    ///
    /// Spec: tutti.life.restart#2, tutti.life.counter#1, tutti.fund.rt#4, tutti.fund.counter#5, tutti.ports.change#3, tutti.timing.latency#1
    #[test]
    fn a_latency_restart_counts_its_silent_blocks_apart_from_unlent_ones() {
        let mut rig = Rig::new(RenderModeSupport::Unsupported);
        rig.announce_latency();
        rig.blocks(3);
        assert_eq!(rig.losses().restart_silent, Blocks::new(3));
        assert_eq!(rig.losses().unlent, Blocks::ZERO);

        rig.pump();
        let after = rig.losses();
        rig.blocks(1);
        assert_eq!(rig.losses(), after, "the block that takes it runs");
    }

    /// **A rate change is a new activation: its recall's silent blocks are
    /// unlent ones.**
    ///
    /// Spec: tutti.life.restart#1, tutti.life.restart#2
    #[test]
    fn a_rate_change_counts_its_silent_blocks_as_unlent() {
        let mut rig = Rig::new(RenderModeSupport::Unsupported);
        {
            let mut instance = rig.inner.lock();
            instance.want(|w| w.with_rate(SampleRate::SR_44K1));
            instance
                .reconcile(Some(main_thread()), None)
                .expect("the change starts");
        }
        rig.blocks(2);
        assert_eq!(rig.losses().unlent, Blocks::new(2));
        assert_eq!(rig.losses().restart_silent, Blocks::ZERO);
        rig.pump();
        let after = rig.losses();
        rig.blocks(1);
        assert_eq!(rig.losses(), after, "the new Processor renders");
    }

    /// **A render mode only an activation gives is a restart**: the same
    /// activation, deactivated and activated again.
    ///
    /// Spec: tutti.life.restart#1, tutti.life.restart#2
    #[test]
    fn a_mode_read_at_activation_counts_its_silent_blocks_as_restart_silent() {
        let mut rig = Rig::new(RenderModeSupport::OnActivation);
        {
            let mut instance = rig.inner.lock();
            instance.want(|w| w.with_mode(RenderMode::Offline));
            instance
                .reconcile(Some(main_thread()), None)
                .expect("the change starts");
        }
        rig.blocks(2);
        assert_eq!(rig.losses().restart_silent, Blocks::new(2));
        assert_eq!(rig.losses().unlent, Blocks::ZERO);
        rig.pump();
        let after = rig.losses();
        rig.blocks(1);
        assert_eq!(rig.losses(), after, "the reactivated Processor renders");
    }

    /// **A block before any Processor arrived is unlent**, never a restart's.
    ///
    /// Spec: tutti.fund.rt#4, tutti.fund.counter#5
    #[test]
    fn a_block_before_the_processor_arrived_is_unlent() {
        let rig = Rig::new(RenderModeSupport::Unsupported);
        let (successor, _pending) = rig.rebinder.prepare().expect("a successor");
        let mut unit = Direct::new(successor, SampleRate::SR_48K, BLOCK);
        unit.block();
        let losses = unit.node.controls().block_losses();
        assert_eq!(losses.unlent, Blocks::new(1));
        assert_eq!(losses.restart_silent, Blocks::ZERO);
    }
}
