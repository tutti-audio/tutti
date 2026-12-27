//! Writing a song to a file.

use std::any::Any;
use std::cmp::Ordering;
use std::fmt;
use std::io::{Seek, Write};
use std::ops::{ControlFlow, Range};
use std::sync::Arc;
use std::time::Duration;

use tutti_audio_device::web_time::Instant;
use tutti_buffers::{Planes, SignalSpec};
use tutti_export::{ExportOptions, Exporter, Report, Tail};
use tutti_graph::{Frame, Samples};
use tutti_rt_panic::catch;
use tutti_timeline::tutti_units::{Beat, Db, Seconds};
use tutti_timeline::{At, Command, CommandError, Jumps, Position, StopMode};

use crate::applied::Applied;
use crate::clip::{ClipControls, ClipState};
use crate::key::NodeId;
use crate::offline::Offline;
use crate::streaming::StreamError;
use crate::task::{Task, TaskReporter};
use crate::transport::samples_since;
use crate::worker::{Job, Worker};

/// How long a step of the work takes at most, so that a web page stays responsive.
const TIME_PER_STEP: Duration = Duration::from_millis(8);

/// How long the song waits for clips to get ready before it plays.
const MAX_PREPARATION: Seconds = Seconds::new(2.0);

/// How far the song can be from a beat, in frames, when it starts or stops there. It does both on
/// whole frames, and a beat can be between two. The rest is for rounding.
const TOLERANCE: f64 = 1.5;

/// Which part of a song [`Offline::export`] writes, and how.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ExportConfig {
    /// The format of the file, its channels and sample rate, and changes to the sound such as its
    /// gain. The latency and the range in it are not used.
    pub options: ExportOptions,
    /// The first beat, and the one that is no longer in the file.
    pub beats: Range<Beat>,
    /// What rings on after the last beat.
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

/// What a file has after the last beat of an export, where the song has stopped but reverbs and
/// echoes still sound.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum ExportTail {
    /// Nothing: the file is as long as its beats. This is for loops, and for parts that are joined
    /// again.
    #[default]
    Cut,
    /// The sound until it is quiet.
    UntilQuiet {
        /// The level below which it is quiet. -90 dB is about the smallest of a file with 16 bits.
        ///
        /// The sound ends once it was below this for two seconds, which are not in the file. What
        /// comes after a longer silence is lost, such as a very long echo.
        below: Db,
        /// The time after which the file ends although it is not quiet.
        max_length: Seconds,
    },
    /// The sound of this time, also if it is silent.
    Length(Seconds),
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
    /// The sound of a clip could not be read.
    #[error("the sound of the clip {clip:?} could not be read")]
    Clip {
        /// The id of the clip.
        clip: Id,
        /// What went wrong.
        #[source]
        error: StreamError,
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

impl<Id: NodeId + Send + Sync> Offline<Id> {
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
    /// If the sound of a clip cannot be read, the export fails. It also fails if, before the last
    /// beat, the app stops the song, moves it, or puts it in a loop that is played, and if it plays
    /// it on in the [tail](ExportConfig::tail).
    ///
    /// # Exporting what is playing
    ///
    /// Patch the same description into a session of its own, with the values of the other, and set
    /// the same tempo. Then the song plays on while it is exported. Build the description from the
    /// new session if a node follows [its transport](crate::TransportControls::source).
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
    ///
    /// let options = ExportOptions::new(WavOptions::new(WavSampleFormat::I24));
    /// let config = ExportConfig::new(options, Beat::ZERO..Beat::new(8.0)).tail(
    ///     ExportTail::UntilQuiet {
    ///         below: Db::new(-90.0),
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
fn export_job<Id, W>(
    offline: Offline<Id>,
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

enum Export<Id, W> {
    New(Box<(Offline<Id>, ExportConfig, W)>),
    Running(Box<RunningExport<Id, W>>),
    Ended,
}

enum Step<W> {
    /// How much of the beats is played, from 0 to 1.
    Played(f32),
    Done((W, Report)),
}

impl<Id: NodeId, W: Write + Seek> Export<Id, W> {
    fn step(&mut self) -> Result<Step<W>, ExportError<Id>> {
        let mut running = match std::mem::replace(self, Self::Ended) {
            Self::New(new) => {
                let (offline, config, writer) = *new;
                Box::new(RunningExport::start(offline, config, writer)?)
            }
            Self::Running(running) => running,
            Self::Ended => unreachable!("a job is not called after its end"),
        };
        let end = Instant::now() + TIME_PER_STEP;
        let mut is_finished = false;
        while !is_finished && Instant::now() < end {
            is_finished = running.render_block()?;
        }
        running.offline.finish_blocks();
        running.check_clips()?;
        if is_finished {
            return Ok(Step::Done(running.file.exporter.finish()?));
        }
        let progress = running.progress();
        *self = Self::Running(running);
        Ok(Step::Played(progress))
    }
}

struct RunningExport<Id, W> {
    offline: Offline<Id>,
    beats: Range<Beat>,
    stage: Stage,
    file: SongFile<W>,
}

/// How far an export is.
enum Stage {
    /// The song has been told to go to the first beat. Until it is there, it can still play.
    Seeking(Applied),
    /// The song stands on the first beat until the clips are ready, or for this many frames.
    Preparing(Samples),
    /// The song has been told to play.
    Starting(Applied),
    /// The song plays, and has jumped this often before.
    Playing(Jumps),
    /// The song has stopped on the last beat.
    Ringing,
}

impl<Id: NodeId, W: Write + Seek> RunningExport<Id, W> {
    fn start(
        offline: Offline<Id>,
        config: ExportConfig,
        writer: W,
    ) -> Result<Self, ExportError<Id>> {
        let ExportConfig {
            mut options,
            beats,
            tail,
        } = config;
        // A beat that is not a number is in no order.
        if beats.start.partial_cmp(&beats.end) != Some(Ordering::Less) {
            return Err(ExportError::EmptyRange(beats));
        }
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
        // The graph makes up for the latency of its nodes, and only the range is written.
        options.latency(Samples::ZERO).range(..);
        let sample_rate = offline.renderer.config().sample_rate();
        let spec = SignalSpec::new(offline.speakers, sample_rate);
        Ok(Self {
            offline,
            beats,
            stage: Stage::Seeking(seek),
            file: SongFile {
                exporter: options.create(writer, spec)?,
                tail: RunningTail::new(tail, spec),
            },
        })
    }

    /// Renders the next block, and writes what belongs into the file. Returns whether that was the
    /// last one.
    fn render_block(&mut self) -> Result<bool, ExportError<Id>> {
        let max_block = self.offline.renderer.config().max_block().samples();
        let frames = self.offline.start_block(max_block);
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
                if frames_left.is_zero() || !self.is_preparing() {
                    self.stage = Stage::Starting(self.play()?);
                }
            }
            _ => {}
        }
        Ok(matches!(self.stage, Stage::Ringing) && self.file.tail.is_finished())
    }

    /// Returns where in the block of the next `frames` the song plays, or `None` before its start.
    fn find_song(&mut self, frames: Range<Frame>) -> Result<Option<Range<usize>>, ExportError<Id>> {
        let transport = self.offline.session_state.transport();
        let playing = transport.find_playing(frames.clone());
        let sample_rate = self.offline.renderer.config().sample_rate();
        // Returns how many frames after `beat` the song is.
        let frames_after = |position: &Position, beat: Beat| {
            let beats_per_second = position.tempo.get() / 60.0;
            let beats = position.beat.get() - beat.get();
            beats / beats_per_second * sample_rate.get()
        };
        let jumps = match (&self.stage, &playing) {
            (Stage::Seeking(_), _) | (Stage::Preparing(_), None) => return Ok(None),
            // Another command took the place of `play` if it has ended by now.
            (Stage::Starting(play), None) if !play.is_finished() => return Ok(None),
            (Stage::Starting(_), Some(playing)) => {
                let start = transport.position_at(playing.start);
                if frames_after(&start, self.beats.start).abs() > TOLERANCE {
                    return Err(ExportError::Interrupted);
                }
                start.jumps
            }
            (Stage::Preparing(_) | Stage::Starting(_), _) => return Err(ExportError::Interrupted),
            (Stage::Playing(jumps), _) => *jumps,
            (Stage::Ringing, None) => return Ok(Some(0..0)),
            (Stage::Ringing, Some(_)) => return Err(ExportError::Interrupted),
        };
        let playing = playing.unwrap_or(frames.start..frames.start);
        let end = transport.position_at(playing.end);
        let frames_after_end = frames_after(&end, self.beats.end);
        let has_stopped = playing.end < frames.end;
        if end.jumps != jumps
            || has_stopped && frames_after_end < -TOLERANCE
            || frames_after_end > TOLERANCE
        {
            return Err(ExportError::Interrupted);
        }
        self.stage = if has_stopped {
            Stage::Ringing
        } else {
            Stage::Playing(jumps)
        };
        let to_offset = |frame| samples_since(frames.start, frame).get();
        Ok(Some(to_offset(playing.start)..to_offset(playing.end)))
    }

    /// Returns the clips of the song, with their states.
    fn clip_states(&self) -> impl Iterator<Item = (Id, ClipState)> + use<Id, W> {
        let controls = self.offline.session_state.all_controls();
        controls.into_iter().filter_map(|(id, controls)| {
            let controls: &dyn Any = &*controls;
            let clip = controls.downcast_ref::<ClipControls>()?;
            Some((id, clip.state()))
        })
    }

    fn is_preparing(&self) -> bool {
        let mut states = self.clip_states();
        states.any(|(_, state)| matches!(state, ClipState::Preparing))
    }

    /// Returns an error if the sound of a clip could not be read.
    fn check_clips(&self) -> Result<(), ExportError<Id>> {
        for (clip, state) in self.clip_states() {
            if let ClipState::Failed(error) = state {
                return Err(ExportError::Clip { clip, error });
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
            Stage::Seeking(_) | Stage::Preparing(_) | Stage::Starting(_) => 0.0,
            Stage::Playing(_) => {
                let (start, end) = (self.beats.start.get(), self.beats.end.get());
                let beat = transport.position_at(transport.rendered()).beat.get();
                ((beat - start) / (end - start)).clamp(0.0, 1.0) as f32
            }
            Stage::Ringing => 1.0,
        }
    }
}

struct SongFile<W> {
    exporter: Exporter<W, f32>,
    tail: RunningTail,
}

enum RunningTail {
    UntilQuiet(Box<Tail<f32>>),
    /// The frames that are left.
    Length(Samples),
}

impl RunningTail {
    fn new(tail: ExportTail, spec: SignalSpec) -> Self {
        match tail {
            ExportTail::Cut => Self::Length(Samples::ZERO),
            ExportTail::UntilQuiet { below, max_length } => {
                let max_length = max_length.to_samples(spec.sample_rate);
                Self::UntilQuiet(Box::new(Tail::new(spec, below).max_len(max_length)))
            }
            ExportTail::Length(length) => Self::Length(length.to_samples(spec.sample_rate)),
        }
    }

    fn is_finished(&self) -> bool {
        match self {
            Self::UntilQuiet(tail) => tail.is_finished(),
            Self::Length(frames_left) => frames_left.is_zero(),
        }
    }
}

impl<W: Write + Seek> SongFile<W> {
    /// Writes the frames `song` of `block`. What comes after them, if anything, is the tail.
    fn write(
        &mut self,
        block: Planes<'_, f32>,
        song: &Range<usize>,
    ) -> Result<(), tutti_export::ExportError> {
        self.exporter.write(block.slice(song.clone()))?;
        let rest = block.slice(song.end..);
        match &mut self.tail {
            RunningTail::UntilQuiet(tail) => self.exporter.write(tail.process(rest)?),
            RunningTail::Length(frames_left) => {
                let length = rest.frames().min(*frames_left);
                *frames_left = frames_left.saturating_sub(length);
                self.exporter.write(rest.slice(..length.get()))
            }
        }
    }
}
