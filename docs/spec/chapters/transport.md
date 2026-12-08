# Transport

Status: draft. Chapter short name: `transport`. Requests a plugin makes of the transport
are not in this chapter: only CLAP has them, so they are the extension
`tutti.ext.clap.transport-control` (`fund.capability#19`). Extensions named:
`tutti.ext.clap.transport-control`, `tutti.ext.vst3.harmony` (the chord field).

## 1. Model

The host publishes, for each block an instance processes, the **transport**: where
playback is and how it moves. The app owns the transport (the app's playhead, tempo
map and meter); the host derives each block's transport from it and never takes it from
a plugin.

```wit
record transport {
  playing: bool,
  recording: bool,             // capturing: rolling and recording; armed-but-stopped is false
  armed: bool,                 // a record start is pending: record-enabled, not yet capturing
  tempo: option<bpm>,
  tempo-slope: option<bpm-per-frame>,  // a ramp: tempo change per frame until the next change
  signature: option<time-signature>,   // notated numerator / denominator
  position: position,
  bar-start: quarter-notes,    // position of the current bar's first beat
  bar-index: u32,              // 0-based
  loop-range: option<loop-range>,  // present = looping
  continuous: frame,           // a clock that never jumps while the instance is active
  system-time: option<nanoseconds>, // the host clock at the block's first frame; none offline
}
record position { frames: option<frame>, quarter-notes: option<quarter-notes>,
                  seconds: option<seconds> }
record loop-range { start: quarter-notes, end: quarter-notes,
                    start-seconds: option<seconds>, end-seconds: option<seconds> }
record transport-change { offset: frames, transport: transport }
```

1. A block's transport describes its first frame. `transport.model#1`
2. A block may have no transport (a free-running host, a block outside any timeline);
   that is a stated state, not a default transport. `transport.model#2`
3. Positions are in quarter notes, seconds and frames, each as named; the bar index is
   0-based; a 1-based bar number is the app's display. `transport.model#3`
4. A loop is active exactly when `loop-range` is present. `transport.model#4`
5. `continuous` advances by the block's length every block and never jumps while the
   instance is active; `position` jumps at a seek or a loop wrap. `transport.model#5`
6. A plugin's transport wants (which fields it reads) gate what the host computes and
   sends; they are not a capability the app reads (`fund.capability#17`). `transport.model#6`
7. The tempo, the signature, the quarter-note position and the seconds position are each
   optional. A format's validity flag for a field is set only for a present field, and
   the host never invents a tempo or a meter. `transport.model#7`

## 2. Delivery

### transport.deliver — give a block its transport and in-block changes   [draft]

```
tags:        [host -> plugin, audio & processing]
capability:  none (every instance gets the fields its format carries; §4)
```

steps (audio):
1. Let T be the transport at the block's first frame, and C the changes inside the
   block (jumps, starts and stops, loop wraps, tempo and meter map points), in frame
   order, at most the change capacity set before rendering. `transport.deliver#1`
2. If C has more changes than the capacity, the rest are delivered at the next block's
   first frame, and each is counted in `transport.dropped-changes`. `transport.deliver#2`
3. If the format carries in-block changes (CLAP): hand T with the block and each change
   as a transport event at its offset, ordered with the block's other events.
   `transport.deliver#3`
4. Otherwise (VST3, VST2, AU): split the block at each change's offset; each piece is
   processed with the transport at its first frame. Events and parameter changes go to
   the piece their frame falls in, with offsets relative to that piece. `transport.deliver#4`
5. Where the format can express a ramp (CLAP), the tempo slope is sent; otherwise each
   piece carries the tempo at its first frame. `transport.deliver#5`
6. A format whose plugin pulls the transport (AU host callbacks; VST2 `audioMasterGetTime`
   with a request mask) answers from the value published for the piece being rendered,
   and answers "not available" for a block with no transport. `transport.deliver#6`
7. No step allocates, locks or waits (`fund.rt#1`); the capacity bounds the pieces
   (`fund.rt#3`). `transport.deliver#7`
8. A block with no transport (`transport.model#2`) is given to the format as: CLAP a null
   transport pointer; VST3 a process context with no valid flag set, and not a null
   pointer, for the header calls the process-context pointer "optional, but most welcome"
   and gives a plugin nothing to read through a null one; VST2 a null answer to
   `audioMasterGetTime`; AU "not available". `transport.deliver#8`
9. In that VST3 context `sampleRate` is the activation's sample rate and
   `projectTimeSamples` is 0: the header calls the two fields "always valid", so they hold
   a value though no flag is set. (ivstprocesscontext.h) `transport.deliver#9`

*Note.* Every format allows a block of any length up to the activation's longest block
(CLAP `frames_count`, VST3 `numSamples`, AU frames per slice, VST2 `sampleFrames`), so a
split stays within each format's contract.

## 3. Hosting

1. Out of process, the changes travel with the chunk, and the server splits or sends
   events exactly as in process; a chunk carries at most the change capacity, and the
   rest reach the next chunk's first frame, counted in `transport.dropped-changes`.
   `transport.hosting#1`

## 4. Format mapping

| field | CLAP | VST3 | AU (pulled) | VST2 (pulled) |
|---|---|---|---|---|
| playing, recording | Mapped `clap.event.transport` flags | Mapped `kPlaying`, `kRecording` | Mapped transport state 2 (recording: v2 proc only); its recording flag means "record-enabled" (v2 `outIsRecording`) or "recording, or prepared to record" (v3 `AUHostTransportStateRecording`), told `recording` or `armed`; **Missing** v3 blocks `AUHostMusicalContextBlock` and `AUHostTransportStateBlock`, named beside the v2 callbacks | Mapped `kVstTransportPlaying`, `kVstTransportRecording` |
| tempo | Mapped `tempo` | Mapped `tempo` | Mapped beat-and-tempo proc | Mapped `tempo` |
| tempo-slope | Mapped `tempo_inc` | N/A (`ProcessContext` has `tempo` only, ivstprocesscontext.h) | N/A (the beat-and-tempo callback gives `outCurrentTempo` only, AudioUnitProperties.h) | N/A (`VstTimeInfo` has `tempo` only, aeffectx.h) |
| signature | Mapped `tsig_num/denom` | Mapped `timeSigNumerator/Denominator` | Mapped musical-time-location proc | Mapped `timeSigNumerator/Denominator` |
| position quarter notes | Mapped `song_pos_beats` (fixed point) | Mapped `projectTimeMusic` | Mapped `outCurrentBeat` | Mapped `ppqPos` |
| position seconds | Mapped `song_pos_seconds` | N/A (`ProcessContext` has no seconds field, ivstprocesscontext.h) | N/A (the transport callbacks give beats and samples, no seconds, AudioUnitProperties.h) | N/A (`VstTimeInfo` has `samplePos` and `ppqPos`, no seconds, aeffectx.h) |
| position frames | N/A (`clap_event_transport` has beats and seconds, no sample position, events.h) | Mapped `projectTimeSamples` | Mapped `outCurrentSampleInTimeLine` | Mapped `samplePos` |
| bar-start | Mapped `bar_start` | Mapped `barPositionMusic` | Mapped `outCurrentMeasureDownBeat` | Mapped `barStartPos` |
| bar-index | Mapped `bar_number` | N/A (`barPositionMusic` only, ivstprocesscontext.h) | N/A (`outCurrentMeasureDownBeat` only, AudioUnitProperties.h) | N/A (`barStartPos` only, aeffectx.h) |
| loop-range | Mapped loop flags + beats/seconds | Mapped `kCycleActive`, `cycleStart/EndMusic` | Mapped `outIsCycling`, cycle beats | Mapped `kVstTransportCycleActive`, `cycleStart/EndPos` |
| continuous | N/A (the event has none; `steady_time` is the process call's, process.h) | Mapped `continousTimeSamples` (`transport.amb#3`) | N/A (no output of the transport callbacks, AudioUnitProperties.h) | N/A (`VstTimeInfo` has no such field, aeffectx.h) |
| system-time | N/A (no field of `clap_event_transport`, events.h) | Mapped `systemTime` | N/A (no host time in the transport callbacks, AudioUnitProperties.h) | Mapped `nanoSeconds` |
| MIDI clock grid (derived) | N/A (no field of `clap_event_transport`, events.h) | Mapped `samplesToNextClock` | Mapped next-beat offset (different meaning) | Mapped `samplesToNextClock` |
| SMPTE offset + frame rate | N/A (no field of `clap_event_transport`, events.h) | **Missing** `smpteOffsetSubframes`, `frameRate` (the project timecode, `option<timecode>`, exists; filling this field waits on its encoding) | N/A (no output of the transport callbacks, AudioUnitProperties.h) | **Missing** `smpteOffset`, `smpteFrameRate` (the same project timecode); **Missing** Film 16mm and Film 35mm (aeffectx.h:236-237, the header gives no rate) |
| pre-roll | **Missing** `IS_WITHIN_PRE_ROLL` (`pre-roll`, true while the configured lead before a pending record start runs), until its producer exists | N/A (no flag of `ProcessContext`, ivstprocesscontext.h) | N/A (no output of the transport callbacks, AudioUnitProperties.h) | N/A (no flag of `VstTimeInfo`, aeffectx.h) |
| chord (VST3 context field) | N/A (no field of `clap_event_transport`, events.h) | **Missing** `ProcessContext.chord` | N/A (no output of the transport callbacks, AudioUnitProperties.h) | N/A (no field of `VstTimeInfo`, aeffectx.h) |
| in-block changes | Mapped transport events | split (`transport.deliver#4`) | split | split |
| transport state changed since the last look (start, stop, seek, loop wrap) | N/A (each change is a transport event at its offset, `transport.deliver#3`; events.h) | N/A (each piece carries its own context, `transport.deliver#4`; ivstprocesscontext.h) | Mapped `outTransportStateChanged` (`transport.au#3`); **Missing** v3 `AUHostTransportStateChanged` with its block | Mapped `kVstTransportChanged` (`transport.vst2#2`) |
| validity of a field | Mapped `HAS_TEMPO`, `HAS_BEATS_TIMELINE`, `HAS_SECONDS_TIMELINE`, `HAS_TIME_SIGNATURE` | Mapped `kTempoValid`, `kProjectTimeMusicValid`, `kTimeSigValid`, `kBarPositionValid`, `kCycleValid`, `kContTimeValid`, `kSystemTimeValid`, `kClockValid` (`transport.vst3#2`) | Mapped by the callback's answer per field | Mapped `kVstTempoValid`, `kVstPpqPosValid`, `kVstTimeSigValid`, `kVstBarsValid`, `kVstCyclePosValid`, `kVstNanosValid`, `kVstClockValid` (`transport.vst2#1`, `#3`) |
| a block with no transport | null pointer | a context with no valid flag, the activation's sample rate and a `projectTimeSamples` of 0 (`transport.deliver#8`, `#9`) | "not available" | null answer |
| what the plugin asks for (`transport.model#6`) | N/A (`clap_process` carries no request; the host decides, process.h) | `IProcessContextRequirements` | N/A (the unit pulls each field with its own callback, AudioUnitProperties.h) | the `GetTime` request mask |

*Note.* SMPTE offset and frame rate are the project timecode the app owns (a frame rate and
an offset, `option<timecode>`, lent to every node each block as `ProjectValues::timecode`);
the plugin formats' fields are **Missing** until their encodings fill them from it.

*Note.* Pre-roll is a lead before a pending record start, not the whole approach to the
start. A take's punch carries it (beats before a beat start, seconds before a frame start),
and the graph's `TransportPosition` reads `count_in` from the lead's frame until the take's
start, true while any take counts in. `pre-roll` is **Missing** until the plugin node
forwards it: it reaches no plugin's transport.

*Note.* `armed` is the pending record start, a reading of it and not a second copy: the
graph's `TransportPosition` reads it from the transport's pending commands. CLAP, VST3 and
VST2 flags mean capturing and are told `recording` only; AU's means record-enabled and is
told `recording` or `armed`.

*Note.* The chord field is a rendering of the one
harmony source, `ext-vst3-harmony.deliver#2`.

## 5. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### VST3

1. A plugin's process-context requirements are read once, in the stage the header calls
   Setup Done (after `setupProcessing`, before `setActive`), and never again.
   (ivstaudioprocessor.h) `transport.vst3#1`
2. Every field the host fills has its valid bit set (`kTempoValid`,
   `kProjectTimeMusicValid`, `kBarPositionValid`, `kCycleValid`, `kContTimeValid`,
   `kSystemTimeValid`, `kTimeSigValid`, `kClockValid`); a field the host does not fill has
   none. `sampleRate` and `projectTimeSamples` are always valid, so a context the host
   gives always fills them. (ivstprocesscontext.h) `transport.vst3#2`

### AU

1. A host callback made outside a render answers that it cannot be done in this context.
   (AudioUnitProperties.h) `transport.au#1`
2. Any out pointer of a host callback may be null, and the host writes through none
   unchecked. (AudioUnitProperties.h) `transport.au#2`
3. The changed flag a unit reads (`outTransportStateChanged`) answers true when, since
   that instance's previous call, the transport started, stopped or jumped (a seek, a
   loop wrap), and false otherwise; it is kept per instance. (AudioUnitProperties.h,
   AUAudioUnit.h) `transport.au#3`

### VST2

1. A valid bit is set only for a field filled for this block. (aeffectx.h)
   `transport.vst2#1`
2. `kVstTransportChanged` is set for the first block after a play, cycle or record
   transition. (aeffectx.h) `transport.vst2#2`
3. `samplePos` and `sampleRate` are filled in every time info the host gives, and
   `samplePos` keeps its value while the transport is stopped. (aeffectx.h)
   `transport.vst2#3`

## 6. Format text is ambiguous or silent

1. *VST3.* What a plugin that states no requirements is given: the header says it "may
   not get any information at all of the process function", and that a plugin built with
   an earlier SDK still gets the old information. The host gives such a plugin every
   field the model has. (practice, not in the header) `transport.amb#1`
2. *AU.* The unit of "beat": the header says "the current beat" and names the
   denominator by "4 is a quarter note". The host's beat is a quarter note.
   `transport.amb#2`
3. *VST3.* What `continousTimeSamples` is across a seek or a stop: the header says only
   "project time, without loop (optional)". The host writes the model's `continuous`
   (`transport.model#5`), which advances by each block's length, does not wrap at a loop and
   does not follow a seek. (practice, not in the header) `transport.amb#3`
4. *AU.* The first changed-flag read of an activation: the header says only "generally
   since the callback was last called". The host answers true. (practice, not in the
   header) `transport.amb#4`

## 7. Notices and counters

This chapter raises no notice.

| id | counter | counts |
|---|---|---|
| `transport.counter#1` | `transport.dropped-changes` | in-block changes past the capacity, delivered late |

## 8. Differences from the code today

- CLAP: the tempo and the signature are always present and their flags always set
  (`transport.model#7`).
- AU: a host callback outside a render is unverified (`transport.au#1`).
- VST2 and VST3 are told one transport per piece of a block, cut at each in-block change (`transport.deliver#4`); AU still gets one per chunk.
- `TransportInfo` carries `bar.number` 1-based; the model's `bar-index` is 0-based.
- CLAP pre-roll (`IS_WITHIN_PRE_ROLL`): the graph's `count_in` is set by a take's punch lead and never forwarded; the project timecode exists but VST3/VST2 SMPTE is unfilled, and so is the VST3 chord field.
