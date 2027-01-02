//! Writing a song to a file.

use std::fmt;
use std::io::{Seek, Write};
use std::ops::{Bound, ControlFlow, Range};
use std::sync::Arc;
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
use std::task::Poll;
use std::time::Duration;

use tutti_audio_device::web_time::Instant;
use tutti_buffers::{Planes, SignalSpec};
use tutti_export::{ExportOptions, ExportTail, Exporter, Report, TailTrimmer};
use tutti_graph::{Frame, Samples};
use tutti_nodes_clip::tutti_graph_node::WorkError;
use tutti_rt_panic::catch;
use tutti_timeline::tutti_units::{Beat, Seconds};
use tutti_timeline::{At, BeatRangeTracker, Command, CommandError, Pass, PassEnd, StopMode};

use crate::applied::Applied;
use crate::key::NodeId;
use crate::offline::Offline;
use crate::sample::SessionSample;
use crate::session::NodeFailure;
#[cfg(not(all(feature = "plugin", not(target_family = "wasm"))))]
use crate::session::SessionState;
use crate::task::{Task, TaskReporter};
use crate::worker::{Job, Worker};

/// How long a step of the work takes at most, so that a web page stays responsive.
const TIME_PER_STEP: Duration = Duration::from_millis(8);

/// How long an export waits before it looks again at a plugin that loads or moves.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
const PLUGIN_WAIT: Duration = Duration::from_millis(1);

/// How long the song waits for clips to get ready before it plays.
const MAX_PREPARATION: Seconds = Seconds::new(2.0);

/// Which part of a song [`Offline::export`] writes, and how.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct ExportConfig {
    /// The format of the file, its channels and sample rate, and changes to the sound such as its
    /// gain.
    pub options: ExportOptions,
    /// The first beat, and the one that is no longer in the file.
    pub beats: Range<Beat>,
    /// What the file has after the last beat, where the song has stopped but reverbs and echoes
    /// still sound. [`ExportTail::until_quiet`] keeps them until there are two seconds of silence,
    /// and at most 30 seconds.
    pub tail: ExportTail,
}

impl ExportConfig {
    /// Creates the configuration of a file that has exactly these `beats` of the song.
    #[must_use]
    pub const fn new(options: ExportOptions, beats: Range<Beat>) -> Self {
        Self {
            options,
            beats,
            tail: ExportTail::Cut,
        }
    }

    /// Sets what the file has after the last beat.
    #[must_use]
    pub const fn tail(mut self, tail: ExportTail) -> Self {
        self.tail = tail;
        self
    }
}

/// Why a song could not be exported.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ExportError<Id: fmt::Debug> {
    /// The end is not after the start.
    #[error("there is nothing from beat {} to beat {}", .0.start.get(), .0.end.get())]
    EmptyRange(Range<Beat>),
    /// The transport refused to go to the first beat or to play to the last one.
    #[error("the song cannot be played")]
    Transport(#[from] CommandError),
    /// The app stopped the song during the export, moved it, put it in a loop or played it on in
    /// the tail, so the file would not have the beats in order.
    #[error("the song was stopped or moved during the export")]
    Interrupted,
    /// The background work of a node failed, such as reading the file of a clip, or a node
    /// reported an error. It is what [`Event::NodeFailed`](crate::Event::NodeFailed) tells, of a
    /// failure during the export, or else of a clip that failed before it.
    #[error("{} failed", .id.as_ref().map_or_else(
        || "a node of the session".to_owned(),
        |id| format!("the node {id:?}"),
    ))]
    Node {
        /// The node, or `None` if it is none of the app's.
        id: Option<Id>,
        /// What went wrong.
        #[source]
        error: WorkError,
    },
    /// The file could not be written, or cannot store this sound.
    #[error("the file could not be written")]
    File(#[from] tutti_export::ExportError),
    /// The code of the writer panicked, with this message. In a web page, a panic ends the program
    /// instead.
    #[error("the export panicked: {0}")]
    Panicked(String),
    /// The system gave the export no thread, or the web page has not the feature `wasm-bindgen`.
    #[error("the export could not be run")]
    NotRun,
}

/// The task of an export: the writer, and what was written.
type ExportTask<W, Id> = Task<(W, Report), ExportError<Id>>;

impl<Id: NodeId + Send + Sync, F: SessionSample> Offline<Id, F> {
    /// Plays a part of the song into a file, on one of the threads that load the sounds of the
    /// session.
    ///
    /// The [`Task`] ends with `writer` and a [`Report`]. If it is dropped, the export stops, and
    /// what it has written is not a whole file.
    ///
    /// The export goes to the first beat, waits until all clips are ready, plays, and stops on the
    /// last beat. It plays no loop. What began before the first beat is not heard, other than a
    /// clip that still goes on there. An [`input`](crate::input) is silent.
    ///
    /// Use a session that has rendered nothing before. In another one, a reverb or an echo can
    /// still sound from what it played, and that is in the file.
    ///
    /// If a node fails while the export runs, such as a clip whose sound cannot be read, the export
    /// fails with the first failure. It also fails for a clip that failed before and still has its
    /// [`fault`](tutti_nodes_clip::ClipControls::fault), and if, before the last
    /// beat, the app stops the song, moves it, or puts it in a loop that is played, and if it plays
    /// it on in the [tail](ExportConfig::tail).
    ///
    /// # Exporting what is playing
    ///
    /// Patch the same description into a session of its own, with the values of the other, and give
    /// its transport the [tempo](crate::TransportControls::tempo) and the
    /// [meter](crate::TransportControls::meter) of the other, as in the example below. An export
    /// plays no loop, so the loop of the other is not needed. Then the song plays on while it is
    /// exported. Build the description from the new session if a node follows [its
    /// transport](crate::TransportControls::source).
    ///
    /// They are those of the next block, also in a session without a sound card, which renders
    /// nothing. A change that waits for a later beat or bar is not in them. While the other
    /// follows a device, its tempo is that of the device, and the app's own is in
    /// `FollowedDevice::app_transport`, with the feature `midi`.
    ///
    /// # Plugins
    ///
    /// With the feature `plugin`, the export plays the plugins that its own session loaded. It
    /// renders nothing while one of them loads or restarts, so the file has every plugin as it is
    /// going to be from the first frame. It starts the restarts that were kept for later too. A
    /// plugin that asks for a restart with each activation has the next one kept again, and the
    /// export goes on with the plugin as it is. It fails with [`ExportError::Node`] for a plugin
    /// that is missing, failed to load or ended. It asks once more after the last block, so that
    /// a plugin that ends within the export does not leave its silence in a file that is `Ok`.
    ///
    /// A CLAP plugin asks for a restart only once a block has given it a knob, as after a knob
    /// turned right before an export. The export gives the plugins their knobs before the song,
    /// and has the restarts asked for by then done there. A plugin runs in a process of its own,
    /// though: where its request is still on its way when the song begins, the restart is done
    /// within the export. The export waits for it and goes on with the new latency. Which block
    /// that is depends on timing, and the file has a break there: the plugin's sound stops for
    /// the restart, and the notes it has down end.
    ///
    /// # Samples that are too loud
    ///
    /// Where the sum of the nodes is louder than the file can store, it is clipped.
    /// [`Report::clipped_samples`] counts that, and
    /// [`max_true_peak`](tutti_export::ExportOptions::max_true_peak) avoids it.
    ///
    /// # Errors
    ///
    /// The task ends with an [`ExportError`].
    ///
    /// # Examples
    ///
    /// Two bars, with what rings on after them:
    ///
    /// ```
    /// # use std::io::Cursor;
    /// # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
    /// use tutti_session::tutti_export::{ExportOptions, WavOptions, WavSampleFormat};
    /// use tutti_session::tutti_graph::Seconds;
    /// use tutti_session::tutti_timeline::At;
    /// use tutti_session::tutti_timeline::tutti_units::{Beat, Db};
    /// use tutti_session::{
    ///     ExportConfig, ExportTail, IntoPatch, Key, Session, Speakers, node, wire,
    /// };
    /// # use tutti_units::{Amplitude, Hz};
    ///
    /// const TONE: Key<OscillatorControls> = Key::new(1);
    ///
    /// fn song() -> impl IntoPatch<u32> {
    ///     // The nodes and wires of the song.
    /// #   let tone = node(TONE, OscillatorWave::Sine, |wave| {
    /// #       Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
    /// #   });
    /// #   (tone, wire(TONE, Speakers))
    /// }
    ///
    /// # futures_lite::future::block_on(async {
    /// # let (playing, _offline) = Session::builder().offline()?;
    /// # playing.patch(song())?;
    /// let (session, offline) = Session::builder().offline()?;
    /// session.patch((song(), playing.values()))?;
    /// let (from, to) = (playing.transport(), session.transport());
    /// to.set_tempo(from.tempo(), At::NextBlock)?;
    /// to.set_meter(from.meter(), At::NextBlock)?;
    ///
    /// let options = ExportOptions::new(WavOptions::new(WavSampleFormat::I24));
    /// // The sound after the last beat until it is quiet, but no more than a second of it.
    /// let config = ExportConfig::new(options, Beat::ZERO..Beat::new(8.0)).tail(
    ///     ExportTail::UntilQuiet {
    ///         below: Db::new(-90.0),
    ///         max_silence: Seconds::new(2.0),
    ///         max_length: Seconds::new(1.0),
    ///     },
    /// );
    /// let file = Cursor::new(Vec::new()); // or a `std::fs::File`
    /// let (file, report) = offline.export(config, file).await?;
    /// assert_eq!(report.clipped_samples, 0);
    /// # assert_eq!(report.output_frames.get(), 5 * 48_000);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// # })?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn export<W>(self, config: ExportConfig, writer: W) -> ExportTask<W, Id>
    where
        W: Write + Seek + Send + 'static,
    {
        let (reporter, task) = Task::new(|| ExportError::NotRun);
        let session_state = Arc::clone(&self.session_state);
        let job = export_job(self, config, writer, reporter);
        run_job(&session_state.worker, job);
        task
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn run_job(worker: &Worker, job: Job) {
    worker.add(job);
}

/// Without the timers of the page, nothing could call the job.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn run_job(_: &Worker, job: Job) {
    #[cfg(feature = "wasm-bindgen")]
    crate::web::run_job_in_page(job);
    #[cfg(not(feature = "wasm-bindgen"))]
    drop(job);
}

/// Returns the work of exporting the song of `offline`, which reports to `reporter`.
fn export_job<Id, F: SessionSample, W>(
    offline: Offline<Id, F>,
    config: ExportConfig,
    writer: W,
    mut reporter: TaskReporter<(W, Report), ExportError<Id>>,
) -> Job
where
    Id: NodeId + Send + Sync,
    W: Write + Seek + Send + 'static,
{
    let mut export = Export::New(Box::new((offline, config, writer)));
    Box::new(move || {
        if reporter.is_task_dropped() {
            return ControlFlow::Break(());
        }
        // The code of the writer is the app's.
        let step = catch(|| export.step());
        let step =
            step.unwrap_or_else(|panic| Err(ExportError::Panicked(panic.message().to_owned())));
        match step {
            Ok(Step::Played(progress)) => {
                reporter.set_progress(progress);
                ControlFlow::Continue(())
            }
            Ok(Step::Done(written)) => {
                reporter.set_progress(1.0);
                reporter.finish(Ok(written));
                ControlFlow::Break(())
            }
            Err(error) => {
                reporter.finish(Err(error));
                ControlFlow::Break(())
            }
        }
    })
}

enum Export<Id, F: SessionSample, W> {
    New(Box<(Offline<Id, F>, ExportConfig, W)>),
    Running(Box<RunningExport<Id, F, W>>),
    Ended,
}

enum Step<W> {
    /// How much of the beats is played, from 0 to 1.
    Played(f32),
    Done((W, Report)),
}

impl<Id: NodeId, F: SessionSample, W: Write + Seek> Export<Id, F, W> {
    fn step(&mut self) -> Result<Step<W>, ExportError<Id>> {
        let mut running = match std::mem::replace(self, Self::Ended) {
            Self::New(new) => {
                if is_waiting_for_plugins(&new.0)? {
                    *self = Self::New(new);
                    return Ok(Step::Played(0.0));
                }
                let (offline, config, writer) = *new;
                Box::new(RunningExport::start(offline, config, writer)?)
            }
            Self::Running(running) => running,
            Self::Ended => unreachable!("a job is not called after its end"),
        };
        let end = Instant::now() + TIME_PER_STEP;
        let mut is_finished = Ok(false);
        while !running.is_rendered && matches!(is_finished, Ok(false)) && Instant::now() < end {
            match is_waiting_for_plugins(&running.offline) {
                Ok(false) => is_finished = running.render_block(),
                Ok(true) => break,
                Err(error) => is_finished = Err(error),
            }
        }
        // Also after an error, so that a clip that failed in the same block is told of.
        let failure = running.offline.finish_blocks();
        running.is_rendered |= is_finished?;
        running.check_nodes(failure)?;
        // Asked once more after the last block: a plugin can have ended within it, and the file
        // would have its silence.
        if running.is_rendered && !is_waiting_for_plugins(&running.offline)? {
            return Ok(Step::Done(running.file.exporter.finish()?));
        }
        let progress = running.progress();
        *self = Self::Running(running);
        Ok(Step::Played(progress))
    }
}

/// Returns whether the export has to wait for a plugin, after a short while of waiting, and an
/// error for one that does not play.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
fn is_waiting_for_plugins<Id: NodeId, F: SessionSample>(
    offline: &Offline<Id, F>,
) -> Result<bool, ExportError<Id>> {
    match offline.session_state.poll_plugins_for_export() {
        Poll::Pending => {
            std::thread::sleep(PLUGIN_WAIT);
            Ok(true)
        }
        Poll::Ready(Ok(())) => Ok(false),
        Poll::Ready(Err((id, error))) => Err(ExportError::Node { id, error }),
    }
}

#[cfg(not(all(feature = "plugin", not(target_family = "wasm"))))]
impl<Id: NodeId, F: SessionSample> SessionState<Id, F> {
    /// There are no plugins to restart.
    #[expect(
        clippy::unused_self,
        reason = "the method of a build with plugins uses it"
    )]
    fn restart_plugins_for_export_again(&self) {}
}

#[cfg(not(all(feature = "plugin", not(target_family = "wasm"))))]
fn is_waiting_for_plugins<Id: NodeId, F: SessionSample>(
    _: &Offline<Id, F>,
) -> Result<bool, ExportError<Id>> {
    Ok(false)
}

struct RunningExport<Id, F: SessionSample, W> {
    offline: Offline<Id, F>,
    beats: Range<Beat>,
    tracker: BeatRangeTracker,
    stage: Stage,
    file: SongFile<W, F>,
    /// Whether the last block of the file is rendered.
    is_rendered: bool,
}

/// How far an export is.
enum Stage {
    /// The song has been told to go to the first beat. Until it is there, it can still play.
    Seeking(Applied),
    /// The song stands on the first beat until the clips are ready, or for this many frames.
    Preparing(Samples),
    /// The plugins are restarting, those that asked for it while the song was prepared.
    Restarting,
    /// The song has been told to play.
    Starting(Applied),
    /// The song plays, and has jumped this often before.
    Playing,
    /// The song has stopped on the last beat.
    Ringing,
}

impl<Id: NodeId, F: SessionSample, W: Write + Seek> RunningExport<Id, F, W> {
    fn start(
        offline: Offline<Id, F>,
        config: ExportConfig,
        writer: W,
    ) -> Result<Self, ExportError<Id>> {
        let ExportConfig {
            options,
            beats,
            tail,
        } = config;
        // An end at infinity is refused with the command that is timed at it.
        let end = if beats.end.get() != f64::INFINITY {
            Bound::Excluded(beats.end)
        } else {
            Bound::Unbounded
        };
        let Some(tracker) = BeatRangeTracker::new((Bound::Included(beats.start), end)) else {
            return Err(ExportError::EmptyRange(beats));
        };
        let at = At::NextBlock;
        let to_start = [
            Command::Loop { region: None, at },
            Command::Stop {
                at,
                mode: StopMode::Pause,
            },
            Command::Seek {
                to: beats.start,
                at,
            },
        ];
        let transport = offline.session_state.transport();
        let [stop_loop, stop, seek] = to_start.map(|command| transport.command(command));
        stop_loop?;
        stop?;
        let seek = seek?;
        let sample_rate = offline.renderer.config().sample_rate();
        let spec = SignalSpec::new(offline.speakers, sample_rate);
        Ok(Self {
            offline,
            beats,
            tracker,
            stage: Stage::Seeking(seek),
            is_rendered: false,
            file: SongFile {
                exporter: options.create(writer, spec)?,
                tail: TailTrimmer::new(spec, tail),
            },
        })
    }

    /// Renders the next block, and writes what belongs into the file. Returns whether that was the
    /// last one.
    fn render_block(&mut self) -> Result<bool, ExportError<Id>> {
        let max_block = self.offline.renderer.config().max_block().samples();
        let (frames, failure) = self.offline.start_block(max_block);
        if let Some((id, error)) = failure {
            return Err(ExportError::Node { id, error });
        }
        let song = self.find_song(frames)?;
        let file = &mut self.file;
        let mut written = Ok(());
        self.offline.renderer.render(max_block, |_, _, planes| {
            if let Some(song) = &song {
                written = file.write(planes, song);
            }
        });
        written?;
        match &mut self.stage {
            Stage::Seeking(seek) if seek.is_finished() => {
                let sample_rate = self.offline.renderer.config().sample_rate();
                self.stage = Stage::Preparing(MAX_PREPARATION.to_samples(sample_rate));
            }
            Stage::Preparing(frames_left) => {
                *frames_left = frames_left.saturating_sub(max_block);
                if frames_left.is_zero() || self.offline.session_state.is_ready() {
                    // The blocks so far gave each plugin its knobs, which it can ask to be
                    // restarted for. The next block waits for those restarts.
                    self.offline
                        .session_state
                        .restart_plugins_for_export_again();
                    self.stage = Stage::Restarting;
                }
            }
            Stage::Restarting => self.stage = Stage::Starting(self.play()?),
            _ => {}
        }
        Ok(matches!(self.stage, Stage::Ringing) && self.file.tail.is_finished())
    }

    /// Returns which frames of the block are of the range.
    fn find_song(&mut self, frames: Range<Frame>) -> Result<Option<Range<usize>>, ExportError<Id>> {
        let transport = self.offline.session_state.transport();
        match &self.stage {
            Stage::Seeking(_) => return Ok(None),
            Stage::Preparing(_) | Stage::Restarting if transport.plays_in(frames.clone()) => {
                return Err(ExportError::Interrupted);
            }
            Stage::Preparing(_) | Stage::Restarting => return Ok(None),
            // Another command took the place of `play` if it has ended by now.
            Stage::Starting(play) if !transport.plays_in(frames.clone()) => {
                return if play.is_finished() {
                    Err(ExportError::Interrupted)
                } else {
                    Ok(None)
                };
            }
            Stage::Ringing if transport.plays_in(frames.clone()) => {
                return Err(ExportError::Interrupted);
            }
            Stage::Ringing => return Ok(Some(0..0)),
            Stage::Starting(_) | Stage::Playing => {}
        }
        let mut start = self.tracker.is_inside().then_some(frames.start);
        let mut end = frames.end;
        for pass in transport.follow_range(&mut self.tracker, frames.clone()) {
            match pass {
                Pass::Began { frame } if start.is_none() => start = Some(frame),
                Pass::Ended {
                    frame,
                    end: PassEnd::Reached,
                } => {
                    // The song was to stop here.
                    if frame < frames.end && transport.plays_in(frame..frames.end) {
                        return Err(ExportError::Interrupted);
                    }
                    end = frame;
                    self.stage = Stage::Ringing;
                    break;
                }
                _ => return Err(ExportError::Interrupted),
            }
        }
        // The song plays, so it was to be in the range.
        let Some(start) = start else {
            return Err(ExportError::Interrupted);
        };
        if matches!(self.stage, Stage::Starting(_)) {
            self.stage = Stage::Playing;
        }
        let to_offset = |frame: Frame| frame.saturating_samples_since(frames.start).get();
        Ok(Some(to_offset(start)..to_offset(end)))
    }

    /// Returns an error if a node has failed.
    fn check_nodes(&self, failure: Option<NodeFailure<Id>>) -> Result<(), ExportError<Id>> {
        if let Some((id, error)) = failure {
            return Err(ExportError::Node { id, error });
        }
        // A clip can have failed before the export began.
        for (id, controls) in self.offline.session_state.clips() {
            if let Some(error) = controls.fault() {
                let id = Some(id);
                return Err(ExportError::Node { id, error });
            }
        }
        Ok(())
    }

    fn play(&self) -> Result<Applied, CommandError> {
        let transport = self.offline.session_state.transport();
        let play = transport.command(Command::Play { at: At::NextBlock })?;
        transport.command(Command::Stop {
            at: At::Beat(self.beats.end),
            mode: StopMode::Pause,
        })?;
        Ok(play)
    }

    /// Returns how much of the beats is played, from 0 to 1.
    fn progress(&self) -> f32 {
        let transport = self.offline.session_state.transport();
        match self.stage {
            Stage::Seeking(_) | Stage::Preparing(_) | Stage::Restarting | Stage::Starting(_) => 0.0,
            Stage::Playing => {
                let (start, end) = (self.beats.start.get(), self.beats.end.get());
                let beat = transport.position_at(transport.rendered()).beat.get();
                ((beat - start) / (end - start)).clamp(0.0, 1.0) as f32
            }
            Stage::Ringing => 1.0,
        }
    }
}

struct SongFile<W, F: SessionSample> {
    exporter: Exporter<W, F>,
    tail: TailTrimmer<F>,
}

impl<W: Write + Seek, F: SessionSample> SongFile<W, F> {
    /// Writes the frames `song` of `block`. What comes after them, if anything, is the tail.
    fn write(
        &mut self,
        block: Planes<'_, F>,
        song: &Range<usize>,
    ) -> Result<(), tutti_export::ExportError> {
        self.exporter.write(block.slice(song.clone()))?;
        let rest = block.slice(song.end..);
        self.exporter.write(self.tail.process(rest)?)
    }
}
