//! Shared, zero-alloc interpolation for the sampler playback units.
//!
//! Both the in-memory [`MemorySource`](super::memory_source::MemorySource) and the
//! disk-streaming [`DiskVoice`](super::disk_voice::DiskVoice)
//! read fractional sample positions, so both must interpolate the same way or
//! the same source sounds different on the two tiers. Both call one kernel,
//! [`tutti_dsp::cubic_hermite`]; shared here are its block form and one
//! transport-placement gate.
//!
//! `read_frame` is the in-memory reader only — the streaming tier pulls from the
//! streamer ring rather than an indexable `Wave`, so it feeds the same kernel from
//! its own 4-tap history. Same interpolation, different fetch.
//!
//! `read_frame` also owns the crate's channel policy (see its docs); the
//! streamer's planar unpack in `wave_io` follows the same rule. Two
//! implementations of a channel policy is how the two tiers drift apart — the
//! same failure mode this module exists to prevent for interpolation.
//!
//! `MemoryWave` is the resident wave a `MemorySource` reads, in the float or an
//! integer format, and dispatches these two readers on its format.
//!
//! Everything here is pure per-sample arithmetic — no allocation, no locks —
//! so it is safe to call from `process`/`tick` hot paths.

use std::any::Any;
use std::ops::Range;
use std::sync::Arc;
use tutti_buffers::{ChannelLayout, ChannelSet, ChannelTopology, Speaker};
use tutti_buffers::{
    Float, Fold, FoldEnd, FoldError, I24, MonoMut, Planes, ReadsAs, Sample, SampleFormat, Wave,
};
use tutti_dsp::cubic_hermite;
use tutti_music::{TimelineSegment, first_frame_at_or_after, snap_to_whole_frame};
use tutti_units::{
    Beat, BeatDuration, Bpm, Frame, ReadPosition, ReadRate, SamplePosition, SampleRate, Samples,
    Seconds,
};

use super::clock::{BlockClock, Run, Wrap};
use super::loop_span::LoopSpan;
use super::memory_source::VoiceWindow;
use crate::PlaceError;

/// Where the playhead sits in source samples, or `None` when it is outside the
/// voice's window.
///
/// The single source of truth for the transport-placement gate, shared by the
/// in-memory [`MemorySource`](super::memory_source::MemorySource) and the
/// disk-streaming [`DiskVoice`](super::disk_voice::DiskVoice), read at the
/// transport a block's `Env` gives (`tutti_graph::Env::transport_at`).
///
/// # A placed voice has no position of its own
///
/// Position is derived from the playhead, never accumulated here — the same
/// model `tutti_timeline`'s transport uses, where the engine's `TransportClock` is
/// the one thing that advances time (it counts frames and derives the beat
/// from them) and every node reads the result from its block's `Env`. A
/// voice that also carried a read cursor would be a second, competing clock,
/// and the two would drift apart the moment the transport looped, seeked, or
/// changed tempo.
///
/// `rate` scales the derived offset rather than stepping a cursor: at 0.5 the
/// voice is half as far into its material for a given playhead position, which is
/// what "half speed" means for something the timeline owns. That is why varispeed
/// belongs *here*, in the beat→sample mapping, and not as a per-unit `+= speed`
/// accumulator.
///
/// # Why both rate arguments are typed
///
/// The two tiers split the sample-rate-conversion factor between these two
/// arguments *differently*: memory passes `(wave.sample_rate(), speed)` while
/// disk passes `(session_rate × src_ratio, speed)`. Those are algebraically
/// equal — both are `seconds × file_rate × speed` — so both are correct, but a
/// caller cannot read which split it is using off the values alone. A third
/// caller combining them the obvious way applies `src_ratio` twice, and the cost
/// is concrete: on a 48 kHz file in a 44.1 kHz session the gate outruns the ring
/// by ~4.2k source samples per second, tripping a seek about once a second,
/// forever.
///
/// [`ReadRate`] is the product's own type, so `rate` can only be built through
/// [`PlaybackRate::read_rate`](tutti_units::PlaybackRate::read_rate) — the one
/// place the two factors compose. A caller holding a bare varispeed cannot pass
/// it here by accident.
///
/// Returns `None` when the transport is stopped, the playhead is before
/// `start_beat`, past `duration`, or the tempo is non-positive.
///
/// # Reached by frame, not by comparing beats
///
/// "Has the playhead reached `start_beat`?" is the engine's one beat→frame
/// rule ([`TimelineSegment::reached_by`]): the voice enters on
/// the first frame at or after its start, within a millionth of a frame. A
/// bare `beat < start` puts a clip whose start is exactly on the playhead's
/// frame, but whose `f64` came out an ulp later than the clock's, a frame
/// late. The window's end is the same rule, so a voice leaves on the frame its
/// successor enters. The frames are the source's own at unit speed
/// (`source_rate`): the gate sees no session rate, and a millionth of either
/// kind of frame is far below anything audible.
///
/// Pure arithmetic: no allocation, no locks — safe on the audio thread.
#[inline]
pub(crate) fn window_position(
    transport: &tutti_graph::TransportPosition,
    start_beat: Beat,
    duration: Option<BeatDuration>,
    source_rate: SampleRate,
    rate: ReadRate,
) -> Option<SamplePosition> {
    if !transport.playing {
        return None;
    }
    let tempo = transport.tempo;
    let now = transport.beat();
    let gate = Gate {
        window: VoiceWindow {
            start: start_beat,
            duration,
        },
        source_rate,
        rate,
    };
    if !gate.reached(now, tempo, start_beat) {
        return None;
    }
    if let Some(dur) = duration
        && gate.reached(now, tempo, start_beat + dur)
    {
        return None;
    }
    Some(gate.origin(now, tempo, None))
}

/// A placed read's gate: its window, the rate the window is measured in
/// (the source's frames at unit speed), and the rate elapsed time maps onto
/// the source at (varispeed and a stretcher's rate; see [`window_position`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Gate {
    pub(crate) window: VoiceWindow,
    pub(crate) source_rate: SampleRate,
    pub(crate) rate: ReadRate,
}

impl Gate {
    /// Whether a playhead at `now` has reached `target`, at `tempo`: the
    /// engine's one rule ([`TimelineSegment::reached_by`]), in the source's
    /// frames.
    #[inline]
    fn reached(&self, now: Beat, tempo: Bpm, target: Beat) -> bool {
        TimelineSegment::new(Frame::ZERO, now, tempo, self.source_rate)
            .reached_by(Frame::ZERO, target)
    }

    /// The source position of a playhead at `now` (inside the window): its
    /// elapsed time since the window's start, in the source's frames at the
    /// gate's rate.
    ///
    /// The time is what the playhead took from the window's start to `now`:
    /// at one tempo, the beats over `tempo`; over a tempo map that changes,
    /// the map's own seconds between the two beats ([`BlockClock::seconds`]),
    /// so a voice that plays through a step or a ramp stays where the map
    /// puts it rather than being re-seated at the new tempo. `clock` is
    /// `None` where no block is in hand ([`window_position`]): the tempo is
    /// the transport's.
    #[inline]
    pub(crate) fn origin(
        &self,
        now: Beat,
        tempo: Bpm,
        clock: Option<&BlockClock<'_>>,
    ) -> SamplePosition {
        // Reached within the tolerance may be a hair before the start: that
        // is the start itself.
        let seconds_offset = match clock {
            Some(clock) => clock.seconds(self.window.start, now, tempo),
            None => (now - self.window.start).get().max(0.0) * 60.0 / tempo.get(),
        };
        let position = seconds_offset * self.source_rate.get() * self.rate.get();
        // The clock's beat is its frame count in closed form; back through
        // seconds it lands a hair off the whole frame it is (frame 128 of a
        // clip at 120 BPM, 48 kHz came out 127.99999999999). Landed on the
        // frame by the engine's one tolerance, a clip on a beat plays its own
        // samples exactly.
        SamplePosition::new(snap_to_whole_frame(position))
    }

    /// Whether the voice was sounding on the loop's last frame, so that a
    /// wrap has a tail to fade out: one that begins at or after the loop's
    /// end never played in the loop, one that ended before it has nothing
    /// to fade.
    pub(crate) fn tail_sounds(&self, run: &Run, wrap: &Wrap) -> bool {
        let Some(fpb) = run.frames_per_beat() else {
            return false;
        };
        let last = run.beat_at(run.start) + wrap.back - fpb.beats_over((wrap.ago + 1) as f64);
        let tempo = run.tempo();
        self.reached(last, tempo, self.window.start)
            && self
                .window
                .duration
                .is_none_or(|d| !self.reached(last, tempo, self.window.start + d))
    }

    /// Whether the voice begins on or after the loop's start, so that at a
    /// wrap its head is the clip's own start rather than the middle of a
    /// sound. Decided from the window alone: a voice that began on the
    /// loop's last frame or before it is mid-sound.
    pub(crate) fn begins_with_loop(&self, run: &Run, wrap: &Wrap) -> bool {
        let Some(fpb) = run.frames_per_beat() else {
            return false;
        };
        let before = run.beat_at(run.start) - fpb.beats_over((wrap.ago + 1) as f64);
        !self.reached(before, run.tempo(), self.window.start)
    }

    /// The first block frame in `from..to` of `run` whose beat has reached
    /// `target`, or `to` when none has. The beat never falls inside a run,
    /// so the answer is found from the closed-form estimate by stepping.
    fn first_reaching(&self, run: &Run, from: usize, to: usize, target: Beat) -> usize {
        let tempo = run.tempo();
        let at = |j: usize| self.reached(run.beat_at(j), tempo, target);
        if from >= to || at(from) {
            return from;
        }
        if to - from == 1 || !at(to - 1) {
            return to;
        }
        let ahead = target - run.beat_at(from);
        // A run with no frames per beat reads the beats as frames.
        let est = first_frame_at_or_after(
            run.frames_per_beat()
                .map_or(ahead.get(), |fpb| fpb.frames_in(ahead)),
        );
        let mut j = if est >= 1 {
            (from + est as usize).min(to - 1)
        } else {
            from + 1
        };
        while j > from + 1 && at(j - 1) {
            j -= 1;
        }
        while !at(j) {
            j += 1;
        }
        j
    }
}

/// The positions a placed read plays over block frames `range`, one per
/// frame into `out` (`out.len() == range.len()`): `None` outside the
/// window, or while the transport stands.
///
/// Frame-exact at the window's edges. Each run of the block
/// ([`BlockClock::runs`]) is gated frame by frame by the one beat→frame
/// rule: the read enters on the first frame whose beat reaches the window's
/// start and leaves on the first that reaches its end, wherever in the block
/// they fall — a clip placed mid-block starts on its frame, not at the next
/// block.
///
/// Seated, then stepped. At the first frame of the range a run sounds
/// on (or its entry frame), the read seats where the gate puts the
/// playhead ([`window_position`]'s origin) and steps from there by `step`
/// per frame: `origin + step × k`. The owner renders a block in one piece
/// (its scratch is sized from `Prepare::max_block`), so the read re-seats on
/// the clock once per block; a seat lands where the step would have put it,
/// so the positions do not depend on how the blocks are cut (to rounding;
/// bit for bit at the clocks `tests/voice/block_length_invariance.rs` pins). The step
/// is the read's own rate (with the conversion to the render rate), the
/// origin the gate's (in the source's frames); they agree to rounding.
///
/// Returns whether any frame has a position: `false` is a range the read
/// is silent over from end to end.
pub(crate) fn place(
    clock: &BlockClock<'_>,
    range: Range<usize>,
    gate: Gate,
    step: ReadRate,
    out: &mut [Option<SamplePosition>],
) -> bool {
    debug_assert_eq!(out.len(), range.len(), "one position per frame");
    let base = range.start;
    let mut sounds = false;
    for run in clock.runs_in(range) {
        let (a, b) = (run.start, run.end);
        let slots = &mut out[a - base..b - base];
        if !run.rolling() || run.frames_per_beat().is_none() {
            slots.fill(None);
            continue;
        }
        let window = gate.window;
        let e = gate.first_reaching(&run, a, b, window.start);
        let x = match window.duration {
            Some(d) => gate.first_reaching(&run, e, b, window.start + d),
            None => b,
        };
        slots[..e - a].fill(None);
        slots[x - a..].fill(None);
        if e < x {
            sounds = true;
            let origin = gate.origin(run.beat_at(e), run.tempo(), Some(clock));
            for (k, p) in slots[e - a..x - a].iter_mut().enumerate() {
                *p = Some(origin + step.advance(Samples::new(k)));
            }
        }
    }
    sounds
}

/// The positions a placed read would play over the wrap crossfades of
/// `range` had the playhead run on past the loop's end, one per frame into
/// `out` (`out.len() == range.len()`): the tail the voice fades out as the
/// loop's start fades in. `None` outside a crossfade and where the tail is
/// outside the window, so a voice that was not sounding there has none.
///
/// Seated and stepped as [`place`] does, a loop's length ahead of the
/// playhead. Returns the frames (relative to `range`) the tail sounds over,
/// `None` when it sounds nowhere.
pub(crate) fn place_tail(
    clock: &BlockClock<'_>,
    range: Range<usize>,
    gate: Gate,
    step: ReadRate,
    out: &mut [Option<SamplePosition>],
) -> Option<Range<usize>> {
    debug_assert_eq!(out.len(), range.len(), "one position per frame");
    out.fill(None);
    let base = range.start;
    let mut span: Option<Range<usize>> = None;
    for run in clock.runs_in(range) {
        let Some(wrap) = run.wrap else { continue };
        let (a, b) = (run.start, run.end.min(run.start + wrap.left()));
        let (window, tempo) = (gate.window, run.tempo());
        if !gate.tail_sounds(&run, &wrap) {
            continue;
        }
        let x = match window.duration {
            Some(d) => gate.first_reaching(&run, a, b, window.start + d - wrap.back),
            None => b,
        };
        if a < x {
            let origin = gate.origin(run.beat_at(a) + wrap.back, tempo, Some(clock));
            for (k, p) in out[a - base..x - base].iter_mut().enumerate() {
                *p = Some(origin + step.advance(Samples::new(k)));
            }
            let seen = span.get_or_insert(a - base..x - base);
            seen.start = seen.start.min(a - base);
            seen.end = seen.end.max(x - base);
        }
    }
    span
}

/// Whether the playhead has left `window` for good by the last frame of
/// `range` (rolling, past its end): a reader holding a file for it may let
/// it go.
pub(crate) fn past_window(clock: &BlockClock<'_>, range: Range<usize>, gate: Gate) -> bool {
    let Some(duration) = gate.window.duration else {
        return false;
    };
    let last = range.end.saturating_sub(1);
    clock.runs_in(range).last().is_some_and(|run| {
        run.rolling() && gate.reached(run.beat_at(last), run.tempo(), gate.window.start + duration)
    })
}

/// [`cubic_hermite`] along time: `out[i]` is the cubic through `y[0][i]` ..
/// `y[3][i]` at `t[i]`, for every `i` of `out`.
///
/// The same expression per element as [`cubic_hermite`] (inlined into the
/// loop, so the compiler vectorises it across frames; Rust never contracts a
/// multiply and an add into an FMA on its own), so each output is bit for bit
/// the scalar kernel's. The slices are cut to `out`'s length first, which
/// keeps the bounds checks out of the loop.
#[inline]
pub(crate) fn hermite_lanes<F: Float>(out: &mut [F], y: [&[F]; 4], t: &[F]) {
    let n = out.len();
    let (y0, y1, y2, y3, t) = (&y[0][..n], &y[1][..n], &y[2][..n], &y[3][..n], &t[..n]);
    for i in 0..n {
        out[i] = cubic_hermite(y0[i], y1[i], y2[i], y3[i], t[i]);
    }
}

/// Reads one `out.len()`-wide frame from `wave` at fractional position
/// `position` using 4-tap cubic Hermite interpolation per channel.
///
/// The four taps are `idx-1, idx, idx+1, idx+2` (where `idx = floor(position)`),
/// each clamped to the wave bounds so edges reuse the nearest valid sample.
/// Pure arithmetic: no allocation, so this is safe on the RT thread.
///
/// Writes every element of `out`, including the silent cases — a caller
/// never has to pre-zero, and a partial write can never leave a stale channel
/// from the previous block in a trailing slot.
///
/// # Channel policy
///
/// One rule, [`Place`]'s, built from the wave's own
/// [`topology`](Wave::topology) and the frame's width on the control side
/// ([`Place::for_wave`]):
///
/// - mono wave → N-wide frame: [`Fold`]'s lone-centre rule, built once as a
///   [`MonoSpread::to`]: the centre channel of a 6, 8 or 12-wide voice
///   (nothing in the others; a 12-wide voice is placed as its first 8 channels,
///   the most a reader writes, and a bare `out` of 12 fans), left and right of a stereo one (as the stereo
///   kernel always did), the one channel of a mono one. A width the engine has
///   no order for (3, 4, 5, 7, 9 to 11, 13 and up) has no centre to name, so
///   the sample fans to every channel, as it did before.
/// - any other wave → a frame of another width or another order: the
///   [`Fold`] from the wave's topology to the frame's
///   ([`Fold::to_channels`]). A wider wave folds by the ITU-R BS.775 matrix at
///   width 2 (front-pair passthrough would silently drop the centre and the
///   surrounds), and by position at the widths between; a narrower one keeps
///   its channels where they are and leaves the rest silent (stereo carries a
///   real L/R image, and fanning it into the centre and surrounds would smear
///   that image and invent phantom centre content); a file that names its
///   channels in another order (7.1 with the rears before the sides) is
///   permuted to the engine's. A wave with a channel no speaker names (a
///   `Speaker::Unknown` in its topology) is refused when the `Place` is
///   built, never played.
/// - a wave already in the frame's order and width is read channel for
///   channel, with no fold.
#[inline]
pub(crate) fn read_frame<F: Float, S: ReadsAs<F>>(
    wave: &Wave<S>,
    place: &Place<F>,
    position: SamplePosition,
    out: &mut [F],
) {
    if out.is_empty() {
        return;
    }
    let len = wave.len().get();
    let src_ch = wave.channels();
    if len == 0 || src_ch == 0 {
        out.fill(F::ZERO);
        return;
    }
    let (taps, frac) = tap_indices(len, position);
    // Every channel index `interpolate_taps` asks for is `< src_ch`, which is
    // what keeps `Wave::at` — an unchecked `self.vec[channel][index]` — from
    // panicking; `tap_indices` keeps the frame index in bounds.
    interpolate_taps(src_ch, place, frac, out, |c, t| {
        wave.at(c, taps[t]).read_as()
    });
}

/// The four frames [`read_frame`] interpolates `position` from, in a source
/// `len` frames long, and the fractional offset between the second and third.
///
/// `idx-1, idx, idx+1, idx+2` (where `idx = floor(position)`), each clamped to
/// the source so its edges reuse the nearest valid frame. Split from
/// `read_frame` so a source that is not a resident [`Wave`] (the offline disk
/// reader, which pages the file in) reads the same four frames and runs them
/// through the same kernel: the two tiers cannot then disagree about which
/// frames a position means.
///
/// `len` must be non-zero.
#[inline]
pub(crate) fn tap_indices<F: Float>(len: usize, position: SamplePosition) -> ([usize; 4], F) {
    let (idx, frac) = split_position(position);
    let last = len - 1;
    ([0, 1, 2, 3].map(|t| tap(idx, last, t)), frac)
}

/// Where a reversed read of a file `len` frames long finds the straight
/// position `position`: the frame `len - 1 - position`, never before the first.
///
/// The one mirror every tier's reverse read goes through, so they cannot
/// disagree about which frame a reversed position means.
#[inline]
pub(crate) fn mirrored(len: Samples, position: SamplePosition) -> SamplePosition {
    SamplePosition::new((len.get() as f64 - 1.0 - position.get()).max(0.0))
}

/// Tap `t` (0..4) of [`tap_indices`]'s four for whole frame `idx` of a
/// source whose last frame is `last`: `idx - 1 + t`, clamped. The block
/// read keeps only `idx` per frame and derives each tap here, so the two
/// cannot disagree about which frames a position means.
#[inline(always)]
pub(crate) fn tap(idx: usize, last: usize, t: usize) -> usize {
    // All four taps clamp to `last`, `im1` included: `saturating_sub` guards
    // only the LOW end, so a `position` past `len` leaves `im1` past the end
    // too, and `Wave::at` is an unchecked index — that is a panic, not a bad
    // sample. The in-tree caller gates on `position >= len` first, but
    // `read_frame` is a `pub` function and must not depend on that.
    (idx + t).saturating_sub(1).min(last)
}

/// A position's whole frame and the fraction past it, as every tap layout
/// ([`tap_indices`], and a loop's, `LoopSpan::taps`) takes them.
///
/// The fraction rounds to the nearest [`ReadPosition`] step (`2^-32` frame) and
/// splits through [`Float::split_position`]: it is that fraction truncated to the
/// width's resolution, so it is below 1 at every position and in every width.
/// So the position is read to within `2^-33` frame in `f64` and `2^-24` in `f32`.
/// A position within half a step of frame `n` is frame `n` at fraction 0, where
/// the kernel returns the tap as it is, so reads agree for positions within half
/// a step of a whole frame, whatever rounding got them there.
#[inline]
pub(crate) fn split_position<F: Float>(position: SamplePosition) -> (usize, F) {
    let mut idx = position.floor().get() as usize;
    // `fract` is below 1, so the rounded count is at most one whole frame.
    let mut count = (position.fract() * ReadPosition::COUNTS_PER_FRAME + 0.5) as u64;
    if count >= 1 << ReadPosition::FRACTION_BITS {
        idx = idx.saturating_add(1);
        count = 0;
    }
    let (_, fraction) = F::split_position(ReadPosition::from_count(count));
    (idx, fraction)
}

/// Read one frame of a looped `wave` at `pos` (placed on the loop, `looped`
/// once it has been round; see [`LoopSpan::taps`]) into `out`, writing every
/// element: the four frames of the looped sequence, each blended toward its
/// lead-in inside the crossfade, through the one kernel and channel policy
/// [`read_frame`] uses.
///
/// Silent for an empty wave, as `read_frame` is.
#[inline]
pub(crate) fn read_looped_frame<F: Float, S: ReadsAs<F>>(
    wave: &Wave<S>,
    place: &Place<F>,
    span: &LoopSpan,
    pos: SamplePosition,
    looped: bool,
    out: &mut [F],
) {
    if out.is_empty() {
        return;
    }
    let len = wave.len().get();
    let src_ch = wave.channels();
    if len == 0 || src_ch == 0 {
        out.fill(F::ZERO);
        return;
    }
    let (taps, frac) = span.taps(len, pos, looped);
    interpolate_taps(src_ch, place, frac, out, |c, t| {
        let tap = taps[t];
        let tail: F = wave.at(c, tap.frame).read_as();
        match tap.fade {
            Some((lead, out, inn)) => tail * out + wave.at(c, lead).read_as() * inn,
            None => tail,
        }
    });
}

/// Where a mono source goes in a frame of some width.
///
/// A mono sample has no channel identity of its own, so the reader asks the
/// engine's one rule ([`Fold`]'s: a lone centre feeds the destination's centre
/// if it has one, else its front left and right) rather than copying it to every
/// channel. Built once per reader, on the control side
/// ([`to`](Self::to) allocates); its per-frame and per-block writes are
/// allocation-free.
///
/// The destination is taken to be what the engine assumes for its width
/// ([`ChannelTopology::default_for`]): a voice's outputs are a count, and the count is
/// all there is to go on. A width with no order (3, 5, 7, 9 to 11, 13 and up)
/// has no centre to name, so the sample goes to every channel, as it always
/// did; so does a width of one or two, where the rule is exactly that, and a
/// frame of any width other than the one the spread was built for. A width past
/// [`MAX_CHANNELS`](tutti_buffers::MAX_CHANNELS) is built for that many, the most a reader writes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MonoSpread<F: Float> {
    /// `None`: to every channel. Otherwise the fold of one channel into the
    /// destination.
    fold: Option<Fold<F>>,
}

impl<F: Float> MonoSpread<F> {
    /// A mono sample to every channel of the frame.
    pub(crate) const FAN: Self = Self { fold: None };

    /// The spread of a mono source into a frame of `width` channels.
    ///
    /// Control side: it allocates.
    #[must_use]
    pub(crate) fn to(width: ChannelLayout) -> Self {
        // A reader never emits past `MAX_CHANNELS` (the channels above
        // it are silent), so the spread is of the frame it does emit.
        let width = ChannelLayout::from_count(width.count().min(crate::MAX_SAMPLER_WIDTH));
        // One and two channels are the fan exactly (the centre of a mono frame
        // is its channel, a stereo frame's front pair is all of it); the
        // `fan_is_the_fold_at_one_and_two` test pins that.
        if width.count() <= 2 {
            return Self::FAN;
        }
        Self {
            fold: ChannelTopology::default_for(width)
                .and_then(|dst| Fold::between(&tutti_buffers::Bed::Mono.topology(), &dst).ok()),
        }
    }

    /// The fold, if `width` is the one it was built for. A frame of another
    /// width has no centre this spread knows, so it fans.
    #[inline]
    fn fold_for(&self, width: usize) -> Option<&Fold<F>> {
        self.fold
            .as_ref()
            .filter(|fold| usize::from(fold.dst_layout().count()) == width)
    }

    /// Writes the mono sample `v` into `out`, every element.
    #[inline]
    pub(crate) fn frame(&self, v: F, out: &mut [F]) {
        match self.fold_for(out.len()) {
            Some(fold) => fold.frame(&[v], out),
            None => out.fill(v),
        }
    }

    /// Spreads the mono block in `lanes[0][range]` over the first `width`
    /// lanes, in place: lane `c`'s `range` is what `frame`
    /// writes at channel `c` for each of the mono samples, bit for bit.
    /// `scratch` (at least `range.len()` long) holds the mono block while lane
    /// 0 is itself rewritten, which a centre-only spread silences.
    ///
    /// # Panics
    ///
    /// If `scratch` is short.
    #[inline]
    pub(crate) fn lanes<L: AsMut<[F]>>(
        &self,
        lanes: &mut [L],
        width: usize,
        range: Range<usize>,
        scratch: &mut [F],
    ) {
        let fold = self.fold_for(width);
        let lanes = &mut lanes[..width];
        match fold {
            None => {
                let (first, rest) = lanes.split_at_mut(1);
                let first = &first[0].as_mut()[range.clone()];
                for lane in rest {
                    lane.as_mut()[range.clone()].copy_from_slice(first);
                }
            }
            Some(fold) => {
                let mono = &mut scratch[..range.len()];
                mono.copy_from_slice(&lanes[0].as_mut()[range.clone()]);
                // The fold reads one channel, the mono block.
                let source = [&*mono];
                for (c, lane) in lanes.iter_mut().enumerate() {
                    let folded = Planes::new(&source).and_then(|planes| {
                        fold.fold_planar_channel(
                            planes,
                            c,
                            MonoMut::new(&mut lane.as_mut()[range.clone()]),
                        )
                    });
                    debug_assert!(
                        folded.is_ok(),
                        "the lane and the mono block are one range long: {folded:?}"
                    );
                    if folded.is_err() {
                        // Not folded: silent, never the lane's previous contents.
                        lane.as_mut()[range.clone()].fill(F::ZERO);
                    }
                }
            }
        }
    }
}

/// The stack a wave's channels are gathered into when a fold reads them: twice
/// [`MAX_CHANNELS`](tutti_buffers::MAX_CHANNELS), and more than the 20 speakers
/// the vocabulary names, so any placed wave fits.
pub(crate) const MAX_WAVE_CHANNELS: usize = 2 * tutti_buffers::MAX_CHANNELS;

/// Where the channels of a wave go in a frame of some width.
///
/// A mono wave is placed by its [`MonoSpread`]; any other is placed by the
/// [`Fold`] from the wave's own [`topology`](Wave::topology) to the frame's
/// ([`Fold::to_channels`]), unless it is already the frame's width and order, in
/// which case it is read channel for channel and there is no fold. Built once
/// per reader, on the control side ([`for_wave`](Self::for_wave) allocates and
/// can refuse); the per-frame and per-block writes are allocation-free.
///
/// The frame is the one a reader writes: its width is the node's, at most
/// [`MAX_CHANNELS`](tutti_buffers::MAX_CHANNELS) (a wider node's remaining channels are silent).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Place<F: Float> {
    /// A mono wave placed by its spread, or a wave read channel for channel.
    Native(MonoSpread<F>),
    /// A wave that is not mono and not already the frame's order and width,
    /// placed by the fold.
    Folded(Fold<F>),
}

/// The spread of a wave that is not mono: never consulted.
impl<F: Float> Place<F> {
    /// A wave read as it stands: every channel of one as wide as the frame in
    /// its own slot, and a mono one to every channel. For the readers whose
    /// frame is the wave's own width (the streamer's ring writers, which carry the file as it is) and for a
    /// test; a wave of another width than the frame is a bug there.
    #[cfg(test)]
    pub(crate) const FAN: Self = Self::Native(MonoSpread::FAN);

    /// A wave read as it stands, a mono one placed by the lone-centre rule for
    /// a frame of `width` ([`MonoSpread::to`]). Control side: it allocates.
    #[must_use]
    pub(crate) fn new(width: ChannelLayout) -> Self {
        Self::Native(MonoSpread::to(width))
    }

    /// The placement of `wave` into a frame of `width` channels.
    ///
    /// Control side: it allocates. `width` is capped at
    /// [`MAX_CHANNELS`](tutti_buffers::MAX_CHANNELS), the most a reader writes.
    ///
    /// # Errors
    ///
    /// - [`PlaceError::Fold`] with [`FoldError::Unnamed`] for a wave with a
    ///   channel no speaker names (a `Speaker::Unknown` in its topology), mono
    ///   or not: there is no telling where it should sound.
    /// - [`PlaceError::Fold`] for any other channel the frame cannot place.
    /// - [`PlaceError::Fold`] with [`FoldError::Unplaced`] for a wave wider
    ///   than the frame where either has no channel order (10 channels into 8,
    ///   a 5.1 file into 5): its extra channels would be dropped.
    pub(crate) fn for_wave<S: Sample>(
        wave: &Wave<S>,
        width: ChannelLayout,
    ) -> Result<Self, PlaceError> {
        Self::for_channels(&wave.channel_set(), width)
    }

    /// The placement of a file of `channels` into a frame of `width` channels:
    /// [`for_wave`](Self::for_wave) for a source that is not a resident wave
    /// (the streaming tier's ring). Refuses and places as `for_wave` does;
    /// control side, it allocates. A file wider than a topology holds is
    /// unassigned channels, which only widen.
    ///
    /// # Errors
    ///
    /// As [`for_wave`](Self::for_wave).
    pub(crate) fn for_channels(
        channels: &ChannelSet,
        width: ChannelLayout,
    ) -> Result<Self, PlaceError> {
        let frame = ChannelLayout::from_count(width.count().min(crate::MAX_SAMPLER_WIDTH));
        let Some(topology) = channels.topology() else {
            return Self::folded(Fold::by_index(channels.width(), frame)?, frame);
        };
        if let Some(channel) = topology
            .positions()
            .and_then(|list| list.iter().position(|p| matches!(p, Speaker::Unknown(_))))
        {
            return Err(FoldError::Unnamed {
                end: FoldEnd::Source,
                channel,
            }
            .into());
        }
        if topology.width() == ChannelLayout::MONO {
            return Ok(Self::new(frame));
        }
        // A file that names no speakers is read in the engine's order for its
        // width.
        let named = if topology.is_unassigned() {
            ChannelTopology::default_for(topology.width()).unwrap_or(*topology)
        } else {
            *topology
        };
        let fold =
            Fold::to_channels(&ChannelSet::from(named), &ChannelSet::default_for(frame)).build()?;
        Self::folded(fold, frame)
    }

    /// The placement a fold into `frame` is: the identity is native.
    fn folded(fold: Fold<F>, frame: ChannelLayout) -> Result<Self, PlaceError> {
        if fold.is_identity() {
            return Ok(Self::new(frame));
        }
        // A fold that is not the identity reads at most the widest named
        // source: a wider source than `MAX_WAVE_CHANNELS` would need more
        // distinct speakers than there are, and an unassigned one only widens.
        debug_assert!(usize::from(fold.src_layout().count()) <= MAX_WAVE_CHANNELS);
        Ok(Self::Folded(fold))
    }

    /// Whether the wave's channels are read straight into the frame's
    /// (a block reader may then read a whole channel at a time).
    #[inline]
    pub(crate) fn is_direct(&self) -> bool {
        matches!(self, Self::Native(_))
    }

    /// The mono rule, for a reader that spreads a block in place.
    #[inline]
    pub(crate) fn mono(&self) -> &MonoSpread<F> {
        match self {
            Self::Native(spread) => spread,
            Self::Folded(_) => &MonoSpread::<F>::FAN,
        }
    }

    /// Writes one frame of a `src_ch`-wide wave into `out`, every element:
    /// channel `c` of the wave is `sample(c)`.
    #[inline]
    pub(crate) fn frame(&self, src_ch: usize, sample: impl Fn(usize) -> F, out: &mut [F]) {
        let fold = match self {
            Self::Native(spread) => {
                // Mono is placed by the spread. Bound: only channel 0 is read.
                if src_ch == 1 {
                    spread.frame(sample(0), out);
                    return;
                }
                // Already the frame's order and width, the common case,
                // including plain stereo. Bound: `src_ch == out.len()`, so
                // `0..out.len()` is in range. A distinct path rather than a
                // fold, so the hot case stays a straight per-channel read.
                debug_assert_eq!(
                    src_ch,
                    out.len(),
                    "a wave of {src_ch} channels read into {} with no fold",
                    out.len()
                );
                for (c, o) in out.iter_mut().enumerate() {
                    *o = if c < src_ch { sample(c) } else { F::ZERO };
                }
                return;
            }
            Self::Folded(fold) => fold,
        };
        // Gather the wave's channels into a bounded stack frame and let the
        // fold place them. Bound: `for_wave` refused a wave past the scratch.
        debug_assert!(
            src_ch <= MAX_WAVE_CHANNELS && usize::from(fold.src_layout().count()) == src_ch,
            "a wave of {src_ch} channels read with a fold of {:?}",
            fold.src_layout()
        );
        let mut src = [F::ZERO; MAX_WAVE_CHANNELS];
        for (c, s) in src.iter_mut().enumerate().take(src_ch) {
            *s = sample(c);
        }
        fold.frame(&src[..src_ch], out);
    }
}

/// Interpolate one frame into `out` from four taps of a `src_ch`-wide source
/// (`sample(c, t)` is channel `c` of tap `t`, `t` in `0..4` as
/// [`tap_indices`] orders them), applying the crate's channel policy (see
/// [`read_frame`]).
///
/// Writes every element of `out`. `src_ch` must be non-zero.
#[inline]
pub(crate) fn interpolate_taps<F: Float>(
    src_ch: usize,
    place: &Place<F>,
    frac: F,
    out: &mut [F],
    sample: impl Fn(usize, usize) -> F,
) {
    // One interpolated sample from channel `c`. Every caller below derives `c`
    // from a bound that is `<= src_ch`.
    let tap =
        |c: usize| cubic_hermite(sample(c, 0), sample(c, 1), sample(c, 2), sample(c, 3), frac);
    place.frame(src_ch, tap, out);
}

/// A resident wave held in memory: at the voice's own float width `F`, or in
/// an integer format (`i16`, [`I24`], `i32`) that the voice reads into `F` one
/// value at a time, so a 16-bit file takes the memory of a 16-bit file.
///
/// The variants are exactly the formats [`ReadsAs<F>`](tutti_buffers::ReadsAs)
/// names, and [`of`](Self::of) maps a wave's format to its variant. It compares
/// by the identity of the allocation, so two configs over one wave are one
/// structure.
pub(crate) enum MemoryWave<F: Float> {
    /// A wave at the voice's own width.
    Float(Arc<Wave<F>>),
    /// A 16-bit integer wave.
    I16(Arc<Wave<i16>>),
    /// A 24-bit integer wave.
    I24(Arc<Wave<I24>>),
    /// A 32-bit integer wave. It reads into `f32` rounded to nearest even.
    I32(Arc<Wave<i32>>),
}

/// The wave of whichever format `$held` is, as `$w`.
macro_rules! each {
    ($held:expr, $w:ident => $body:expr) => {
        match $held {
            MemoryWave::Float($w) => $body,
            MemoryWave::I16($w) => $body,
            MemoryWave::I24($w) => $body,
            MemoryWave::I32($w) => $body,
        }
    };
}

impl<F: Float> MemoryWave<F> {
    /// `wave`, in the variant of its format.
    ///
    /// Control side: the format is matched once and the `Arc` is downcast
    /// to the wave type that format names.
    pub(crate) fn of<S: ReadsAs<F>>(wave: Arc<Wave<S>>) -> Self {
        /// `wave` as the `Arc<Wave<T>>` its format names; `T` is the type of
        /// the format the caller matched, so the downcast holds.
        fn cast<S: Sample, T: Sample>(wave: Arc<Wave<S>>) -> Arc<Wave<T>> {
            let any: Arc<dyn Any + Send + Sync> = wave;
            any.downcast::<Wave<T>>()
                .expect("the matched format names the wave's own sample type")
        }
        if S::FORMAT == F::FORMAT {
            return Self::Float(cast(wave));
        }
        match S::FORMAT {
            SampleFormat::I16 => Self::I16(cast(wave)),
            SampleFormat::I24 => Self::I24(cast(wave)),
            SampleFormat::I32 => Self::I32(cast(wave)),
            // `S: ReadsAs<F>` admits only `F` and these three integer formats.
            _ => unreachable!("ReadsAs<F> is implemented for F, i16, I24 and i32 only"),
        }
    }

    /// The wave's length in frames.
    #[inline]
    pub(crate) fn len(&self) -> Samples {
        each!(self, w => w.len())
    }

    /// The wave's own sample rate.
    #[inline]
    pub(crate) fn sample_rate(&self) -> SampleRate {
        each!(self, w => w.sample_rate())
    }

    /// The wave's length in seconds at its own rate.
    pub(crate) fn duration(&self) -> Seconds {
        each!(self, w => w.duration())
    }

    /// Where the wave's channels go in a frame of `width`:
    /// [`Place::for_wave`] of whichever format this is.
    pub(crate) fn place(&self, width: ChannelLayout) -> Result<Place<F>, PlaceError> {
        each!(self, w => Place::for_wave(w, width))
    }

    /// [`read_frame`] of whichever format this is.
    #[inline]
    pub(crate) fn read_frame(&self, place: &Place<F>, position: SamplePosition, out: &mut [F]) {
        each!(self, w => read_frame(w, place, position, out));
    }

    /// [`read_looped_frame`] of whichever format this is.
    #[inline]
    pub(crate) fn read_looped_frame(
        &self,
        place: &Place<F>,
        span: &LoopSpan,
        pos: SamplePosition,
        looped: bool,
        out: &mut [F],
    ) {
        each!(self, w => read_looped_frame(w, place, span, pos, looped, out));
    }
}

impl<F: Float> Clone for MemoryWave<F> {
    fn clone(&self) -> Self {
        match self {
            Self::Float(w) => Self::Float(Arc::clone(w)),
            Self::I16(w) => Self::I16(Arc::clone(w)),
            Self::I24(w) => Self::I24(Arc::clone(w)),
            Self::I32(w) => Self::I32(Arc::clone(w)),
        }
    }
}

impl<F: Float> PartialEq for MemoryWave<F> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Float(a), Self::Float(b)) => Arc::ptr_eq(a, b),
            (Self::I16(a), Self::I16(b)) => Arc::ptr_eq(a, b),
            (Self::I24(a), Self::I24(b)) => Arc::ptr_eq(a, b),
            (Self::I32(a), Self::I32(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl<F: Float> std::fmt::Debug for MemoryWave<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let format = match self {
            Self::Float(_) => F::FORMAT,
            Self::I16(_) => <i16 as tutti_buffers::Sample>::FORMAT,
            Self::I24(_) => <I24 as tutti_buffers::Sample>::FORMAT,
            Self::I32(_) => <i32 as tutti_buffers::Sample>::FORMAT,
        };
        f.debug_struct("MemoryWave")
            .field("format", &format)
            .field("frames", &self.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemorySourceConfig;
    use std::sync::Arc;
    use tutti_buffers::Interleaved;
    use tutti_buffers::MAX_CHANNELS;
    use tutti_graph::{Env, Offset, TransportChanges, TransportPosition};
    use tutti_music::LoopRange;
    use tutti_units::{PlaybackRate, Seconds, SrcRatio};

    /// [`super::read_frame`] with the placement a reader of `out`'s width has.
    fn read_frame(wave: &Arc<Wave>, position: f64, out: &mut [f32]) {
        let place = if out.is_empty() {
            Place::FAN
        } else {
            Place::for_wave(
                wave,
                ChannelLayout::try_from(out.len()).expect("a test width is small"),
            )
            .expect("a placeable wave")
        };
        super::read_frame(wave, &place, SamplePosition::new(position), out);
    }

    /// The `(left, right)` of a two-channel read.
    fn read_stereo_frame(wave: &Arc<Wave>, position: f64) -> (f32, f32) {
        let mut out = [0.0f32; 2];
        read_frame(wave, position, &mut out);
        (out[0], out[1])
    }

    /// A position whole frames in is those whole frames and its own fraction,
    /// at any whole frame a ring position can hold (up to 2^40) and in both
    /// widths. The fractions are multiples of 2^-12, which `f64` still holds at
    /// 2^40 whole frames and `f32` holds at any whole frame (it is only the
    /// fraction, a 12-bit number), so the figure is exact.
    #[test]
    fn a_far_position_splits_into_its_whole_frame_and_its_exact_fraction() {
        for whole in [0usize, 1 << 23, 1 << 31, 1 << 40] {
            for k in [1u32, 2048, 4095] {
                let fraction = f64::from(k) / 4096.0;
                let position = SamplePosition::new(whole as f64 + fraction);
                let (idx, f) = split_position::<f32>(position);
                assert_eq!((idx, f64::from(f)), (whole, fraction), "f32, {position:?}");
                let (idx, f) = split_position::<f64>(position);
                assert_eq!((idx, f), (whole, fraction), "f64, {position:?}");
            }
        }
    }

    /// A fraction the width cannot hold is the position's, within the width's
    /// step: the position rounds to a `2^-32` step (half a step off at most,
    /// `2^-33`, either way) and the split truncates it to 24 bits for `f32`
    /// (down by under `2^-24`). Swept over positions at 1e5 frames, where `f64` itself
    /// holds a fraction to `2^-36`, so the fraction `f64` reports is the position's.
    #[test]
    fn a_fraction_the_width_cannot_hold_is_within_its_step() {
        let (below, above) = (2.0_f64.powi(-33), 2.0_f64.powi(-24) + 2.0_f64.powi(-33));
        let mut worst = 0.0f64;
        for i in 0..4000u32 {
            let position = SamplePosition::new(100_000.0 + f64::from(i) * 0.000_731);
            let want = position.fract();
            let (_, f) = split_position::<f32>(position);
            let error = want - f64::from(f);
            assert!((-below..above).contains(&error), "{position:?}: {error:e}");
            worst = worst.max(error);
            let (_, f) = split_position::<f64>(position);
            assert!((want - f).abs() <= 2.0_f64.powi(-33), "{position:?}");
        }
        assert!(
            worst > 2.0_f64.powi(-26),
            "the sweep reaches the truncation: {worst:e}"
        );
    }

    /// A ramp of `0.25` per frame read at a fractional position is the ramp's
    /// closed form `0.25 * position`: the cubic reproduces a line, so the figure is
    /// the position's, not the kernel's. The error is bounded by four steps of the
    /// width at the value (the taps' sum and the blend each round, and the
    /// fraction is the position's to its step).
    fn a_ramp_read_at_a_fraction_is_the_closed_form<S: Sample + Float>(step: f64) {
        let mut wave = Wave::<S>::new(1, SampleRate::SR_48K);
        for i in 0..8192 {
            wave.append(
                Interleaved::new(&[S::from_design(0.25 * i as f64)], wave.layout()).unwrap(),
            )
            .unwrap();
        }
        let wave = Arc::new(wave);
        let place = Place::<S>::for_wave(&wave, ChannelLayout::try_from(1usize).unwrap())
            .expect("a placeable wave");
        let position = 5000.3125;
        let mut out = [S::ZERO];
        super::read_frame(&wave, &place, SamplePosition::new(position), &mut out);
        let want = 0.25 * position;
        let got: f64 = out[0].into();
        assert!(
            (got - want).abs() <= 4.0 * step * want,
            "{got} against {want}"
        );
    }

    #[test]
    fn a_resident_f32_ramp_read_at_a_fraction_is_the_closed_form() {
        a_ramp_read_at_a_fraction_is_the_closed_form::<f32>(2.0_f64.powi(-24));
    }

    #[test]
    fn a_resident_f64_ramp_read_at_a_fraction_is_the_closed_form() {
        a_ramp_read_at_a_fraction_is_the_closed_form::<f64>(2.0_f64.powi(-53));
    }

    /// A mono `f32` wave of `samples` read at the position `at` into an `f32` voice.
    fn read_mono_at(samples: &[f32], at: f64) -> f32 {
        let wave = Arc::new(Wave::from_interleaved(
            SampleRate::SR_48K,
            Interleaved::new(samples, ChannelLayout::MONO).unwrap(),
        ));
        let place = Place::<f32>::for_wave(&wave, ChannelLayout::MONO).expect("a placeable wave");
        let mut out = [0.0f32];
        super::read_frame(&wave, &place, SamplePosition::new(at), &mut out);
        out[0]
    }

    /// An `f32` wave in an `f32` voice reads its samples bit for bit at whole
    /// frames.
    #[test]
    fn an_f32_wave_in_an_f32_voice_reads_its_samples_bit_for_bit() {
        let samples: Vec<f32> = (0..8).map(|i| 0.1 * i as f32 - 0.3).collect();
        for (i, &want) in samples.iter().enumerate().take(6).skip(1) {
            let got = read_mono_at(&samples, i as f64);
            assert_eq!(got.to_bits(), want.to_bits(), "frame {i}");
        }
    }

    /// A position a hair under a whole frame reads that frame exactly.
    /// Its fraction rounds to 1.0 in `f32`; the kernel at `t` = 1.0 returns
    /// the next tap only to within an ulp, so the read lands on the next frame
    /// at `t` = 0 instead, where the tap is returned as it is.
    #[test]
    fn a_position_a_hair_under_a_frame_reads_that_frame() {
        let below = 5.0 - 1e-12;
        assert_eq!(
            tap_indices::<f32>(100, SamplePosition::new(below)),
            ([4, 5, 6, 7], 0.0)
        );
        let mut wave = Wave::new(1, SampleRate::SR_48K);
        for i in 0..16 {
            wave.append(Interleaved::new(&[(i as f32 + 1.0) * 0.1234567], wave.layout()).unwrap())
                .unwrap();
        }
        let wave = Arc::new(wave);
        let mut out = [0.0f32; 1];
        read_frame(&wave, below, &mut out);
        assert_eq!(out[0], wave.at(0, 5));
    }

    /// Gate parity. Both tiers must derive the SAME source position from the
    /// same transport reading — asserted on the value, not on liveness.
    ///
    /// Both tiers reach the gate with a rate argument that is already the *file*
    /// rate — memory from `wave.sample_rate()`, disk from `session_rate ×
    /// src_ratio` — so the beat→sample conversion is complete and the rate
    /// argument must carry varispeed ALONE. Passing a full `read_rate` here
    /// applies `src_ratio` a second time and lands 8.8% deep on a 48 kHz file in
    /// a 44.1 kHz session.
    ///
    /// A doubled factor is invisible at matched rates, where `src_ratio` is
    /// `UNITY` and the extra multiply is exactly 1.0. Hence the table below: the
    /// mismatched rows are the whole point, and the matched row is there to show
    /// it is not what distinguishes them.
    ///
    /// Driven at the kernel rather than through the two units, because that is
    /// where the splits meet — the units differ in how they *fetch*, which is a
    /// separate question from where they think the playhead is.
    #[test]
    fn both_tier_splits_agree_on_the_same_position() {
        let session = 44_100.0;
        for (file_rate, speed) in [
            (44_100.0f64, 1.0f64),
            (48_000.0, 1.0),
            (48_000.0, 0.5),
            (22_050.0, 2.0),
            (96_000.0, 0.25),
        ] {
            let src = SrcRatio::for_rates(SampleRate::of(file_rate), SampleRate::of(session));
            let rate = PlaybackRate::of(speed);
            let transport = TransportPosition::new(true, Bpm::of(120.0), Beat::new(4.0), None);

            // Memory's split: the wave's own rate, times varispeed alone.
            let memory = window_position(
                &transport,
                Beat::new(0.0),
                None,
                SampleRate::of(file_rate),
                rate.read_rate(SrcRatio::UNITY),
            )
            .expect("inside the window");

            // Disk's split: a rate that already carries the conversion, times
            // varispeed alone.
            let disk = window_position(
                &transport,
                Beat::new(0.0),
                None,
                SampleRate::of(session * src.get()),
                rate.read_rate(SrcRatio::UNITY),
            )
            .expect("inside the window");

            // Beat 4 at 120 BPM is 2 seconds.
            let expected = 2.0 * file_rate * speed;
            assert!(
                (memory.get() - expected).abs() < 1.0,
                "memory split at {file_rate} Hz x{speed}: want ~{expected}, got {}",
                memory.get()
            );
            assert!(
                (memory.get() - disk.get()).abs() < 1.0,
                "the two tiers disagree at {file_rate} Hz x{speed}: \
                 memory {} vs disk {}",
                memory.get(),
                disk.get()
            );
        }
    }

    /// The gate is a *gate*: outside the window it reports nothing, so a caller
    /// cannot read stale material by ignoring a `None`.
    #[test]
    fn window_position_is_none_outside_the_window() {
        let stopped = TransportPosition::new(false, Bpm::of(120.0), Beat::new(4.0), None);
        assert!(
            window_position(
                &stopped,
                Beat::new(0.0),
                None,
                SampleRate::SR_44K1,
                ReadRate::UNITY
            )
            .is_none(),
            "a stopped transport has no position"
        );

        let rolling = TransportPosition::new(true, Bpm::of(120.0), Beat::new(2.0), None);
        assert!(
            window_position(
                &rolling,
                Beat::new(8.0),
                None,
                SampleRate::SR_44K1,
                ReadRate::UNITY
            )
            .is_none(),
            "before the window start"
        );
        assert!(
            window_position(
                &rolling,
                Beat::new(0.0),
                Some(BeatDuration::new(1.0)),
                SampleRate::SR_44K1,
                ReadRate::UNITY
            )
            .is_none(),
            "past the window duration"
        );
        // The boundary is half-open: beat 2 with duration 2 is already outside.
        assert!(
            window_position(
                &rolling,
                Beat::new(0.0),
                Some(BeatDuration::new(2.0)),
                SampleRate::SR_44K1,
                ReadRate::UNITY
            )
            .is_none(),
            "the window end is exclusive"
        );
    }

    /// ch0 = (i+1)*0.01, ch1 = -(i+1)*0.01 — every sample distinct and the two
    /// channels distinguishable by sign, so a channel swap is visible.
    fn stereo_ramp() -> Arc<Wave> {
        let mut w = Wave::zero(2, SampleRate::SR_44K1, Seconds::new(64.0) / 44_100.0);
        for i in 0..w.len().get() {
            w.set(0, i, (i as f32 + 1.0) * 0.01);
            w.set(1, i, -((i as f32 + 1.0) * 0.01));
        }
        Arc::new(w)
    }

    fn mono_ramp() -> Arc<Wave> {
        let mut w = Wave::zero(1, SampleRate::SR_44K1, Seconds::new(64.0) / 44_100.0);
        for i in 0..w.len().get() {
            w.set(0, i, (i as f32 + 1.0) * 0.01);
        }
        Arc::new(w)
    }

    /// `channel c` carries the constant `c + 1`, so a wrong-channel read yields a
    /// wrong *value* rather than a plausible one.
    fn indexed_wave(channels: usize) -> Arc<Wave> {
        let mut w = Wave::zero(channels, SampleRate::SR_44K1, Seconds::new(32.0) / 44_100.0);
        for i in 0..w.len().get() {
            for c in 0..channels {
                w.set(c, i, (c + 1) as f32);
            }
        }
        Arc::new(w)
    }

    /// The cubic Hermite kernel reproduces a straight line, so a ramp read at a
    /// fractional position is the ramp's value there: channel 0 of `stereo_ramp`
    /// is `(p + 1) * 0.01` at position `p`, and channel 1 is its negation (a
    /// channel swap or a sign slip shows).
    #[test]
    fn a_stereo_ramp_reads_back_as_the_line_it_is() {
        let w = stereo_ramp();
        // From the second frame: the first has no tap before it.
        for k in 1..16 {
            let p = k as f64 * 2.5 + 0.3;
            let (l, r) = read_stereo_frame(&w, p);
            let line = ((p + 1.0) * 0.01) as f32;
            assert!((l - line).abs() < 1e-5, "left at {p}: {l}, line {line}");
            assert!((r + line).abs() < 1e-5, "right at {p}: {r}, line {}", -line);
        }
    }

    /// A mono wave read as a stereo frame is its line on both sides: the one
    /// policy arm that fans out and does not zero-fill.
    #[test]
    fn a_mono_ramp_fans_out_as_the_line_it_is() {
        let w = mono_ramp();
        for k in 1..8 {
            let p = k as f64 * 3.25 + 0.7;
            let (l, r) = read_stereo_frame(&w, p);
            let line = ((p + 1.0) * 0.01) as f32;
            assert!((l - line).abs() < 1e-5, "left at {p}: {l}, line {line}");
            assert!((r - line).abs() < 1e-5, "right at {p}: {r}, line {line}");
        }
    }

    /// A 6-channel wave must deliver all six channels, each to its own slot —
    /// not channel 0 fanned, not the front pair with four zeros. A width match
    /// arm collapsing to `(at(0), at(1))` truncates exactly that way, and every
    /// stereo fixture in the crate passes over it.
    #[test]
    fn six_channel_wave_reaches_all_six_outputs() {
        let w = indexed_wave(6);
        let mut out = [0.0f32; 6];
        read_frame(&w, 4.0, &mut out);
        for (c, &got) in out.iter().enumerate() {
            assert!(
                (got - (c + 1) as f32).abs() < 1e-4,
                "channel {c} should carry {}, got {got} — full frame {out:?}",
                c + 1
            );
        }
        assert!(
            out[2..].iter().all(|&s| s.abs() > 0.5),
            "channels 2..6 were dropped: {out:?}"
        );
    }

    /// Mono has no channel identity, so `Fold`'s lone-centre rule places it: the
    /// centre of a 6 or 8-wide frame and nowhere else (the 12-wide node's is the
    /// 8-wide spread, in `memory_source`'s test), both sides of a stereo one, and
    /// every channel where the engine has no order (3, 4, 5, 7), where there is
    /// no centre to name.
    #[test]
    fn a_mono_wave_is_the_centre_of_a_wide_frame_and_a_fan_where_there_is_none() {
        let w = mono_ramp();
        let mut mono = [0.0f32; 1];
        read_frame(&w, 8.0, &mut mono);
        assert!(mono[0].abs() > 0.0, "mono read produced silence");
        for width in 1usize..=MAX_CHANNELS {
            let mut out = vec![9.0f32; width];
            read_frame(&w, 8.0, &mut out);
            // The default layout for the width: a centre where it has one
            // (5.1, 7.1, 7.1.4), the front pair of a quad, and no order
            // elsewhere (a fan; mono and stereo are the fan exactly).
            for (c, &s) in out.iter().enumerate() {
                let carries = match width {
                    4 => c < 2,
                    6 | 8 | 12 => c == 2,
                    _ => true,
                };
                assert_eq!(
                    s,
                    if carries { mono[0] } else { 0.0 },
                    "width {width}, channel {c}: {out:?}"
                );
            }
        }
    }

    /// The spread is `Fold`'s rule and not a copy of it: for every width the
    /// engine has an order for, `frame` writes what the fold of a lone centre
    /// into that order writes, and `lanes` writes the same bits block-wise.
    /// The widths below three (where the spread is the fan, to save the
    /// fold's dispatch) are in the comparison.
    #[test]
    fn the_spread_is_the_fold_of_a_lone_centre() {
        let v = 0.3f32;
        for width in [1u16, 2, 6, 8] {
            let layout = ChannelLayout::from(width);
            let fold = Fold::between(
                &tutti_buffers::Bed::Mono.topology(),
                &ChannelTopology::default_for(layout).unwrap(),
            )
            .unwrap();
            let spread = MonoSpread::to(layout);
            let mut by_fold = vec![0.0f32; usize::from(width)];
            fold.frame(&[v], &mut by_fold);
            let mut by_spread = vec![9.0f32; usize::from(width)];
            spread.frame(v, &mut by_spread);
            assert_eq!(by_fold, by_spread, "width {width}: frame");

            // The block form: three frames, lane 0 holding the mono block.
            let mono = [v, -v, 2.0 * v];
            let mut lanes: Vec<Vec<f32>> = (0..width)
                .map(|c| if c == 0 { mono.to_vec() } else { vec![9.0; 3] })
                .collect();
            let mut scratch = [0.0f32; 3];
            spread.lanes(&mut lanes, usize::from(width), 0..3, &mut scratch);
            for (i, &m) in mono.iter().enumerate() {
                let mut want = vec![0.0f32; usize::from(width)];
                fold.frame(&[m], &mut want);
                let got: Vec<f32> = lanes.iter().map(|l| l[i]).collect();
                assert_eq!(got, want, "width {width}, frame {i}: lanes");
            }
        }
        // A width with no order is the fan.
        assert_eq!(
            MonoSpread::<f32>::to(ChannelLayout::from(5u16)),
            MonoSpread::FAN
        );
    }

    /// Stereo *does* have a channel identity, so it occupies the front pair and
    /// leaves the rest silent. Pinned because the asymmetry with mono is
    /// deliberate: fanning L into the centre and surrounds would smear the image
    /// and invent phantom centre content.
    #[test]
    fn stereo_wave_on_a_six_wide_frame_zero_fills_the_surrounds() {
        let w = indexed_wave(2);
        let mut out = [9.0f32; 6];
        read_frame(&w, 4.0, &mut out);
        assert!((out[0] - 1.0).abs() < 1e-4);
        assert!((out[1] - 2.0).abs() < 1e-4);
        for (c, &s) in out.iter().enumerate().skip(2) {
            assert_eq!(s, 0.0, "channel {c} must be exactly silent, got {s}");
        }
    }

    /// Narrowing goes through the engine's ITU-R BS.775 matrix, not a front-pair
    /// truncation: a centre-only 5.1 source must reach both stereo outputs at
    /// −3 dB ([`MINUS_3_DB`](Float::MINUS_3_DB)), the ITU figure.
    #[test]
    fn six_channel_wave_on_a_stereo_frame_folds_through_the_itu_matrix() {
        // 5.1 order: L R C LFE Ls Rs — centre only.
        let mut w = Wave::zero(6, SampleRate::SR_44K1, Seconds::new(32.0) / 44_100.0);
        for i in 0..w.len().get() {
            w.set(2, i, 1.0);
        }
        let w = Arc::new(w);

        let mut out = [0.0f32; 2];
        read_frame(&w, 4.0, &mut out);

        assert_eq!(
            out,
            [<f32 as Float>::MINUS_3_DB; 2],
            "the ITU centre figure"
        );
        assert!(
            out[0] > 0.5 && out[1] > 0.5,
            "centre was dropped — this is front-pair truncation, not a fold: {out:?}"
        );
    }

    /// A wave of `topology` with `frames` copies of `frame`, so an interpolated
    /// read at any position is the frame itself (a cubic through equal taps).
    fn constant_wave(topology: tutti_buffers::ChannelTopology, frame: &[f32]) -> Wave {
        let mut w = Wave::with_topology(topology, SampleRate::SR_48K);
        for _ in 0..16 {
            w.append(Interleaved::new(frame, w.layout()).unwrap())
                .unwrap();
        }
        w
    }

    /// A file with a channel no speaker names (`Speaker::Unknown`) is refused when
    /// the placement is built, whatever width it goes to, mono or not; a
    /// source and a voice over it are refused too.
    #[test]
    fn a_file_with_an_unnamed_channel_is_refused() {
        use tutti_buffers::{ChannelTopology, Speaker::*};
        let lfe2 =
            ChannelTopology::new([FrontLeft, FrontRight, FrontCenter, LowFrequency, Unknown(5)])
                .unwrap();
        let wave = constant_wave(lfe2, &[0.0; 5]);
        let refused = FoldError::Unnamed {
            end: FoldEnd::Source,
            channel: 4,
        };
        for width in [1u16, 2, 5, 6, 8] {
            assert_eq!(
                Place::<f32>::for_wave(&wave, ChannelLayout::from(width)),
                Err(PlaceError::Fold(refused)),
                "into {width}"
            );
        }
        let mono = constant_wave(ChannelTopology::new([Unknown(1)]).unwrap(), &[0.0]);
        assert!(Place::<f32>::for_wave(&mono, ChannelLayout::STEREO).is_err());
        let wave = Arc::new(wave);
        assert_eq!(
            MemorySourceConfig::new(Arc::clone(&wave), ChannelLayout::STEREO).err(),
            Some(PlaceError::Fold(refused))
        );
        let voice = crate::memory_voice(
            wave,
            ChannelLayout::STEREO,
            crate::Playback::default(),
            Default::default(),
        );
        assert_eq!(voice.err(), Some(PlaceError::Fold(refused)));
    }

    /// A file that lists its channels in WAV order (7.1 with the rears before
    /// the sides) lands in the engine's order, and one already in it is read
    /// straight.
    #[test]
    fn a_wav_seven_one_is_permuted_to_the_engines_order() {
        use tutti_buffers::{ChannelTopology, Speaker::*};
        let wav = ChannelTopology::new([
            FrontLeft,
            FrontRight,
            FrontCenter,
            LowFrequency,
            BackLeft,
            BackRight,
            SideLeft,
            SideRight,
        ])
        .unwrap();
        let frame = [0.0f32, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
        let w = Arc::new(constant_wave(wav, &frame));
        let place = Place::for_wave(&w, ChannelLayout::from(8u16)).unwrap();
        assert!(!place.is_direct());
        let mut out = [9.0f32; 8];
        super::read_frame(&w, &place, SamplePosition::new(4.0), &mut out);
        assert_eq!(out, [0.0, 1.0, 2.0, 3.0, 6.0, 7.0, 4.0, 5.0]);
        // The engine's own order needs no fold.
        let own = constant_wave(tutti_buffers::Bed::Surround71.topology(), &frame);
        assert!(
            Place::<f32>::for_wave(&own, ChannelLayout::from(8u16))
                .unwrap()
                .is_direct()
        );
    }

    /// A file wider than the cap is refused, not truncated: twenty channels (no
    /// topology holds them, so they are unassigned and read by index) into a
    /// frame of `MAX_CHANNELS` would drop four, and is `Unplaced`.
    #[test]
    fn a_file_wider_than_the_cap_is_refused() {
        let twenty = ChannelLayout::from(20u16);
        let frame = ChannelLayout::try_from(MAX_CHANNELS).unwrap();
        assert!(matches!(
            Place::<f32>::for_channels(&ChannelSet::unassigned(twenty), frame),
            Err(crate::PlaceError::Fold(FoldError::Unplaced { .. }))
        ));
    }

    /// A wave wider than its frame (12 channels into a frame of 8) is folded,
    /// not cut to its first 8: a 7.1.4 file's top-front-left reaches front left
    /// at -3 dB. And a count-built 4-wide wave is a quad into stereo.
    #[test]
    fn a_wide_wave_is_placed_not_cut() {
        let mut frame = [0.0f32; 12];
        frame[8] = 1.0; // top front left
        let w = Arc::new(constant_wave(
            tutti_buffers::Bed::Surround714.topology(),
            &frame,
        ));
        let place = Place::for_wave(&w, ChannelLayout::from(8u16)).unwrap();
        let mut out = [9.0f32; 8];
        super::read_frame(&w, &place, SamplePosition::new(4.0), &mut out);
        assert!(
            (out[0] - <f32 as Float>::MINUS_3_DB).abs() < 1e-6,
            "{out:?}"
        );
        assert!(out[1..].iter().all(|&s| s.abs() < 1e-6), "{out:?}");

        let mut quad = Wave::new(4, SampleRate::SR_48K);
        for _ in 0..16 {
            quad.append(Interleaved::new(&[1.0, 2.0, 4.0, 8.0], quad.layout()).unwrap())
                .unwrap();
        }
        let quad = Arc::new(quad);
        let mut out = [0.0f32; 2];
        super::read_frame(
            &quad,
            &Place::for_wave(&quad, ChannelLayout::STEREO).unwrap(),
            SamplePosition::new(4.0),
            &mut out,
        );
        let m = <f32 as Float>::MINUS_3_DB;
        assert!((out[0] - (1.0 + m * 4.0)).abs() < 1e-5 && (out[1] - (2.0 + m * 8.0)).abs() < 1e-5);
    }

    /// A wave wider than the frame with an unordered end has no place for its
    /// extra channels, and is refused rather than cut: ten channels into a
    /// frame of eight, a 5.1 file into five.
    #[test]
    fn a_wave_with_no_place_for_its_extra_channels_is_refused() {
        let ten = Wave::<f32>::new(10, SampleRate::SR_48K);
        assert!(matches!(
            Place::<f32>::for_wave(&ten, ChannelLayout::from(8u16)),
            Err(PlaceError::Fold(FoldError::Unplaced { channel: 8, .. }))
        ));
        let mut six = Wave::new(6, SampleRate::SR_48K);
        six.append(Interleaved::new(&[0.0; 6], six.layout()).unwrap())
            .unwrap();
        assert!(matches!(
            Place::<f32>::for_wave(&six, ChannelLayout::from(5u16)),
            Err(PlaceError::Fold(FoldError::Unplaced { channel: 5, .. }))
        ));
        let w = Arc::new(six);
        assert_eq!(
            MemorySourceConfig::new(Arc::clone(&w), ChannelLayout::from(5u16)).err(),
            Some(PlaceError::Fold(FoldError::Unplaced {
                channel: 5,
                speaker: tutti_buffers::Speaker::Unassigned
            }))
        );
        assert!(
            crate::memory_voice(
                w,
                ChannelLayout::from(5u16),
                crate::Playback::default(),
                Default::default()
            )
            .is_err()
        );
    }

    /// A wave narrower than the frame must not read past its own channel count.
    /// `Wave::at` is an unchecked index, so getting this wrong panics rather than
    /// producing bad audio.
    #[test]
    fn narrow_wave_on_a_wide_frame_does_not_read_out_of_bounds() {
        let w = indexed_wave(2);
        let mut out = [0.0f32; MAX_CHANNELS];
        read_frame(&w, 4.0, &mut out); // must not panic
    }

    #[test]
    fn empty_wave_and_zero_width_frame_are_silent() {
        let w = Arc::new(Wave::zero(2, SampleRate::SR_44K1, Seconds::new(0.0)));
        let mut out = [7.0f32; 2];
        read_frame(&w, 0.0, &mut out);
        assert_eq!(out, [0.0, 0.0], "empty wave must produce silence");

        let w = stereo_ramp();
        read_frame(&w, 1.0, &mut []); // zero-width: must not panic
    }

    /// `read_frame` is `pub`, so it must survive a position past the end of the
    /// wave rather than relying on its caller to gate first.
    ///
    /// `Wave::at` is an unchecked `self.vec[c][i]`, so an unclamped tap panics
    /// instead of returning a wrong sample. The trap is `im1`: `saturating_sub(1)`
    /// guards only the LOW end, so it needs `.min(last)` exactly as the other
    /// three taps do.
    #[test]
    fn position_past_the_end_does_not_panic() {
        let w = stereo_ramp();
        let len = w.len().get() as f64;
        let mut out = [0.0f32; 2];
        for pos in [len - 0.5, len, len + 1.0, len * 4.0, 1e9] {
            read_frame(&w, pos, &mut out); // must not panic
        }
    }

    /// A block of `len` frames at 48 kHz under `transport`, with `changes`.
    fn env(
        len: usize,
        transport: TransportPosition,
        changes: &[(usize, TransportPosition)],
    ) -> Env {
        let mut c = TransportChanges::NONE;
        for &(at, to) in changes {
            c.push(Offset::of(Samples::new(at), Samples::new(len)), to)
                .unwrap();
        }
        Env {
            frame: Frame::new(0),
            sample_rate: SampleRate::SR_48K,
            block_len: Samples::new(len),
            transport,
            changes: c,
            play: tutti_graph::PlayClock::ZERO,
        }
    }

    /// 120 BPM at 48 kHz: 24 000 frames a beat.
    const FPB: f64 = 24_000.0;

    fn rolling(beat: f64) -> TransportPosition {
        TransportPosition::new(true, Bpm::of(120.0), Beat::new(beat), None)
    }

    /// A gate over a 48 kHz source at unit rate, for `window`.
    fn gate(window: VoiceWindow) -> Gate {
        Gate {
            window,
            source_rate: SampleRate::SR_48K,
            rate: ReadRate::UNITY,
        }
    }

    fn placed(env: &Env, gate: Gate) -> Vec<Option<f64>> {
        let block = super::super::clock::Clock::new().observe(env);
        let mut out = vec![None; env.block_len.get()];
        place(&block, 0..out.len(), gate, ReadRate::UNITY, &mut out);
        out.into_iter().map(|p| p.map(|p| p.get())).collect()
    }

    /// `place` reports a sound iff some frame has a position: the
    /// slot skips the read of a range it calls silent, so a `false` with a
    /// position in it drops audio and a `true` over silence wastes the skip.
    /// Over a window before, across and after the block, entered and left
    /// mid-block, a stopped transport, a stop and a seek inside the block.
    #[test]
    fn place_sounds_iff_a_frame_has_a_position() {
        let stopped = TransportPosition::new(false, Bpm::of(120.0), Beat::new(1.0), None);
        let span = |start: f64, frames: f64| {
            gate(VoiceWindow::span(
                Beat::new(start),
                BeatDuration::new(frames / FPB),
            ))
        };
        let rows: [(Env, Gate); 7] = [
            (env(64, rolling(1.0), &[]), gate(VoiceWindow::default())),
            (env(64, rolling(1.0), &[]), span(2.0, 100.0)),
            (env(64, rolling(1.0), &[]), span(0.0, 100.0)),
            (env(64, rolling(1.0 - 10.0 / FPB), &[]), span(1.0, 30.0)),
            (env(64, stopped, &[]), gate(VoiceWindow::default())),
            (
                env(64, rolling(1.0), &[(5, stopped)]),
                span(1.0 + 5.0 / FPB, 100.0),
            ),
            (
                env(64, rolling(1.0), &[(40, rolling(3.0))]),
                span(3.0, 100.0),
            ),
        ];
        let mut sounding = 0;
        for (i, (env, gate)) in rows.iter().enumerate() {
            let block = super::super::clock::Clock::new().observe(env);
            let mut out = vec![None; 64];
            let sounds = place(&block, 0..64, *gate, ReadRate::UNITY, &mut out);
            assert_eq!(sounds, out.iter().any(Option::is_some), "row {i}");
            sounding += usize::from(sounds);
        }
        assert!(
            (1..rows.len()).contains(&sounding),
            "both answers are pinned"
        );
    }

    /// A window that opens and closes inside a block does so on its
    /// frames: a clip placed 10 frames into a 64-frame block reads its
    /// frame 0 there, and one lasting 30 frames is silent from frame 40 on. A
    /// gate asked once per 64-frame chunk would let it enter at the next
    /// chunk instead.
    #[test]
    fn a_window_opens_and_closes_on_its_frames() {
        let start = 1.0;
        let env = env(64, rolling(start - 10.0 / FPB), &[]);
        let got = placed(
            &env,
            gate(VoiceWindow::span(
                Beat::new(start),
                BeatDuration::new(30.0 / FPB),
            )),
        );
        for (i, p) in got.iter().enumerate() {
            let want = (10..40).contains(&i).then(|| (i - 10) as f64);
            assert_eq!(*p, want, "frame {i}");
        }
    }

    /// A seek inside a block moves the read on its frame, re-seated at
    /// the gate there: a clip playing from beat 0 is at source frame
    /// `24 000 + i` at frame `i` of a block at beat 1, and after a seek to
    /// beat 2 on frame 32, at `48 000 + (i - 32)`. A stop on frame 48 silences
    /// it there.
    #[test]
    fn a_seek_and_a_stop_inside_a_block_land_on_their_frames() {
        let stopped = TransportPosition::new(false, Bpm::of(120.0), Beat::new(2.5), None);
        let env = env(64, rolling(1.0), &[(32, rolling(2.0)), (48, stopped)]);
        let got = placed(&env, gate(VoiceWindow::default()));
        for (i, p) in got.iter().enumerate() {
            let want = match i {
                0..32 => Some(24_000.0 + i as f64),
                32..48 => Some(48_000.0 + (i - 32) as f64),
                _ => None,
            };
            assert_eq!(*p, want, "frame {i}");
        }
    }

    /// A loop wrap inside a block re-seats the read at the loop's start on
    /// the wrap's frame, and the clock reports it as a jump (a new
    /// generation): the buffered state behind a read — a stretch vocoder, the
    /// live disk reader — is flushed or crossfaded there.
    #[test]
    fn a_loop_wrap_inside_a_block_reseats_at_the_loop_start() {
        let looping = Some(LoopRange::new(Beat::new(0.0), Beat::new(1.0)).expect("a loop"));
        let t = TransportPosition::new(true, Bpm::of(120.0), Beat::new(1.0 - 20.0 / FPB), looping);
        let env = env(64, t, &[]);
        let got = placed(&env, gate(VoiceWindow::default()));
        for (i, p) in got.iter().enumerate() {
            let want = if i < 20 {
                FPB - 20.0 + i as f64
            } else {
                (i - 20) as f64
            };
            assert_eq!(*p, Some(want), "frame {i}");
        }
        let mut clock = super::super::clock::Clock::new();
        let block = clock.observe(&env);
        let runs: Vec<_> = block.runs().collect();
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[1].start, runs[1].jump), (20, true));
        assert_eq!(runs[1].generation, runs[0].generation + 1);
    }
}
