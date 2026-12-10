# Processing

Status: draft. Chapter short name: `process`.
Extensions named: none.
The one operation by which the app's render gives an instance a block and takes its
output. Transport, Notes, Parameters and Ports state what each part means.

## 1. Model

```wit
record block-input {
  frames: frames,
  audio: list<audio-bus-input>,          // one per input bus, in bus order
  events: list<list<timed-event>>,       // one list per event bus, each in frame order
  params: list<param-point>,             // in frame order
  transport: option<transport>, changes: list<transport-change>,
}
variant audio-bus-input { fed(channels), unfed }
record param-point { offset: frames, id: param-id, part: param-part, value: f64, ramp-to: option<frames> }
enum param-part { base, offset }
record block-output {
  audio: list<channels>, events: list<list<timed-event>>,
  edits: list<edit>, status: block-status,
}
enum block-status { processed, idle, silent-lost, deferred, failed, refused }
```

1. An instance's inputs for a block come only through this operation: its audio, its
   events (notes, and harmony where the format carries it), its parameter points and
   its transport. The app's render is their source. `process.model#1`
2. What a plugin emits reaches the app only through this operation's output (audio,
   events) and through notices (edits, `params.edit#1`). `process.model#2`

## 2. Operation

### process.block   [draft]
```
tags:      [app -> host, audio & active]
signature: block(processor: borrow<processor>, input: block-input, output: borrow<block-output>)
```
1. `frames` is within the activation's shortest and longest block; a block outside them
   is refused before the plugin is called: its output is silence and its status is
   `refused` (`process.block#9`). A render that cannot keep the shortest block gives the activation a shortest block of 1.
   `process.block#1`
2. The first block after activation, and the first after a wake or a reset that left the
   instance not processing, starts processing where the format has a start (`life` §4),
   on this thread. A block after a reset that left the instance processing starts
   nothing: the host calls start only on an instance that is not processing
   (`fund.lifecycle#9`). `process.block#2`
3. The host turns the input into the format's call or calls (`transport.deliver`,
   `notes.deliver`, `params.deliver`, `ports.unfed#1`), in one frame order across
   events, parameter points and transport changes; at equal frames, transport first,
   then parameter points, then events, each in the order given. `process.block#3`
4. Where the block is split (`transport.deliver#4`) each piece is one call of the
   format; the output is the pieces in order, and its offsets are the block's.
   `process.block#4`
5. A non-finite output sample is replaced by silence; the block is counted once in
   `fund.non-finite-blocks` (`fund.rt#5`). `process.block#5`
6. `idle`: the plugin reported quiet (it reported nothing to do; this is not the
   sub-stage `idle`) and the output is silent (`timing.skip#1`). `silent-lost`: the
   instance is lost or restarting and the output is silence; the block is counted in
   `fund.silent-blocks`, or, when the instance is restarting, only in
   `life.restart-silent-blocks` (`life.restart#2`). `deferred`: the format said it could
   not render now and could later (`process.au#7`); the output is silence, and the block
   is counted in `process.deferred-blocks`. `failed`: the plugin reported an error for
   the block; its output is silence, and the block is counted in `fund.failed-blocks`
   (`fund.rt#4`). `process.block#6`
7. No step allocates, locks or waits (`fund.rt#1`). Out of process the block crosses in
   chunks; a chunk not answered by the block's deadline renders silence and is counted in
   `process.late-chunks` (`fund.hosting#6`). `process.block#7`
8. A count of "blocks" in this spec counts calls of this operation, not pieces.
   `process.block#8`
9. `refused`: the block does not fit the activation: its `frames` is outside the
   activation's range (`process.block#1`), or its channel table or width differs from
   the activation's; the plugin is not called, the output is silence, and the block is
   counted in `process.refused-blocks`. The operation returns no error: the render
   never takes an error path of its own. `process.block#9`
10. A block that starts while an operation holds the processor's claim (`life.model#2`)
    renders silence and is counted in `process.claim-busy-blocks`; the audio thread never
    waits for the claim. `process.block#10`

## 3. Notices and counters

This chapter raises no notice.

| id | name | counts |
|---|---|---|
| `process.counter#2` | `process.late-chunks` | chunks not answered in time |
| `process.counter#3` | `process.deferred-blocks` | blocks the format said it could not render now (`process.au#7`) |
| `process.counter#4` | `process.refused-blocks` | blocks refused for not fitting the activation: frames, channel table or width (`process.block#9`) |
| `process.counter#5` | `process.claim-busy-blocks` | blocks rendered silent because an operation held the processor's claim as the block started (`process.block#10`) |

`process.counter#1` (`process.non-finite`) is *Retired*: the one counter of non-finite
output is `fund.non-finite-blocks` (`fund.counter#9`).

## 4. Format mapping

| concept | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| block call | Mapped `process`, `frames_count` | Mapped `process`, `numSamples` | Mapped `AudioUnitRender`, frames | Mapped `processReplacing`, `sampleFrames` |
| shortest, longest block | Mapped `activate(min, max)` | N/A (no shortest: `ProcessSetup` has `maxSamplesPerBlock` only, ivstaudioprocessor.h); longest Mapped in `setupProcessing` | N/A (no shortest: `MaximumFramesPerSlice` is a maximum, AudioUnitProperties.h); longest Mapped `MaximumFramesPerSlice` | N/A (no shortest: `effSetBlockSize` is the "new maximum block size", aeffect.h); longest Mapped `effSetBlockSize` |
| a block the plugin failed | Mapped `CLAP_PROCESS_ERROR` | Mapped the result of `process` (`process.amb#5`) | Mapped the render's error status (`process.au#7`) | N/A (`processReplacing` returns `void`, aeffect.h) |
| time of the call | Mapped `steady_time` | N/A (`ProcessData` has no call counter; `continousTimeSamples` is the transport's, ivstaudioprocessor.h, ivstprocesscontext.h) | Mapped the sample time of the time stamp | N/A (the process call has no call time; `VstTimeInfo` is the transport's, aeffectx.h) |
| variable I/O | N/A (`process` takes one `frames_count`, process.h) | N/A (`ProcessData` has one `numSamples`, ivstaudioprocessor.h) | N/A (`AudioUnitRender` takes one frame count, AUComponent.h) | **Missing** `effProcessVarIo` (`aeffectx.h`: "[ptr]: #VstVariableIo*") |
| input source | pushed with the call | pushed with the call | pulled by the unit | pushed with the call |

## 5. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### CLAP

1. The steady time given to an instance counts that instance's own frames: it is at
   least 0 and rises by at least the previous block's frames at every call. (process.h)
   `process.clap#1`
2. The steady time moves backward only at a reset. (plugin.h) `process.clap#2`
3. `reset` is `[audio-thread & active]`: it leaves the instance in the stage it found, so
   the host starts processing after it only where the instance is not processing; a
   `start_processing` on a processing instance is never made. (plugin.h) `process.clap#3`
4. A block the host skips for a sleeping instance (`timing.skip#1`) advances the steady
   time by its frames too, since the plugin may compute its sleep duration "between two
   process calls" from it. (process.h) `process.clap#4`
5. In every call exactly one of `data32` and `data64` is set in each audio buffer; the
   host's input and output buffer counts equal the plugin's audio port counts, and each
   buffer's `channel_count` equals its port's. (audio-buffer.h, process.h)
   `process.clap#5`

### AU

1. The unit pulls its input; the host answers each pull for the bus, the sample time
   and the frame count the unit asks, from the block's staged input. (AUAudioUnit.h)
   `process.au#1`
2. The host answers any number of pulls in one render, in pieces no longer than the
   longest block. (AudioUnitProperties.h) `process.au#2`
3. A pull for a bus with no input is answered with silence, flagged as silence.
   (AudioUnitProperties.h, AUComponent.h) `process.au#3`
4. After a render the host reads each output from the pointer the unit left in the
   buffer list, where the host gave a null pointer; the unit keeps that buffer valid for
   the duration of the calling thread's I/O cycle, so the host copies or reads it before
   it makes the next render of that unit or `AudioUnitUninitialize`, and never keeps the
   pointer. (AUComponent.h, AUAudioUnit.h) `process.au#4`
5. The buffers the host gives are aligned to 16 bytes. (AUComponent.h) `process.au#5`
6. The sample time given to a render advances by exactly the frames of every block,
   skipped blocks included, and the time stamp has its sample-time-valid flag set; any
   other change is a discontinuity the host meant, which the unit infers from a sample
   time that does not follow its previous call. (AUComponent.h) `process.au#6`
7. A render's status decides the block: `kAudioUnitErr_CannotDoInCurrentContext` (the
   unit "can't perform the requested action now - but it could later") makes a *deferred*
   block, retried at the next block and counted in `process.deferred-blocks`, not in
   `fund.failed-blocks`; `kAudioComponentErr_InstanceInvalidated` makes the instance lost
   (`life.au#2`); `kAudioUnitErr_RenderTimeout` ("did not satisfy the render request in
   time") makes a failed block, the late block of the liveness reading
   (`fund.failure#5`); any other error status makes a failed block. (AUComponent.h)
   `process.au#7`
8. The host installs a render callback on every active input element before
   `AudioUnitInitialize`; an input element with none fails the render with
   `kAudioUnitErr_NoConnection`. (AudioUnitProperties.h, AUComponent.h) `process.au#8`

### VST3

1. In every `process` call, each `AudioBusBuffers.numChannels` equals the bus's current
   arrangement, for an inactive bus too, and the host supplies an array of buffers for
   every bus, active or not; `numInputs` and `numOutputs` are the counts of audio buses;
   `processMode` is the mode of the setup, apart from the realtime and prefetch switch
   (`timing.vst3#1`); `symbolicSampleSize` is the width the setup named. An idle flush is
   the one call whose `numChannels` is 0 (`life.vst3#17`). (ivstaudioprocessor.h)
   `process.vst3#1`

## 6. Format text is ambiguous or silent

1. *CLAP.* Whether a block's output is silent after the plugin answered `SLEEP`: the
   header says only "no more processing is required". The host does not assume it: it
   checks the output (`timing.skip#1`). `process.amb#1`
2. *CLAP.* Whether the steady time may restart after a stop and a start: the header
   allows a backward jump only at `reset`. The host restarts it only at a reset.
   `process.amb#2`
3. *VST2.* Whether inputs may alias outputs: the header says nothing. The host gives
   separate buffers. (practice, not in the header) `process.amb#3`
4. *VST2.* Event memory given by `effProcessEvents` stays valid through the process call
   that follows, and events are in frame order, with `deltaFrames` from the block's
   start: the header says only "sample frames related to the current block start". The
   host keeps the memory and sorts. (practice, not in the header) `process.amb#4`
5. *VST3.* The result of `process`: the header gives no meaning to any result. The host
   treats `kResultOk` (which `kResultTrue` equals) as success and every other result as a
   failed block. (practice, not in the header) `process.amb#5`

## 7. Hosting

1. `process.block` is the same in both hostings. `process.hosting#1`
2. Out of process the block crosses in chunks and the latency the hosting adds is reported
   beside the plugin's (`fund.hosting#6`); a chunk not answered by its block's deadline
   renders silence and is counted in `process.late-chunks` (`process.block#7`).
   `process.hosting#2`
3. Out of process the block's output is the server's render of the chunk; in process the
   plugin runs on the thread that holds the claim (`life.model#1`). `process.hosting#3`

## 8. Differences from the code today

- CLAP: the shortest block is passed to `activate` as 1, which is `process.block#1`'s
  allowance for a render that cannot keep a shortest block. A block outside the
  activation's range, shorter or longer (CLAP `BlockTooSmall`, `BlockTooLarge`; AU
  `BlockTooLarge`), is counted as a failed block and not as a refused one
  (`process.block#9`).
- CLAP: the steady time restarts at zero at a stop (`process.amb#2`).
- AU: the sample time does not advance across a skipped block and restarts at 0 at every reset (`process.au#6`).
- AU: the host reports every input element as a bus, stages each element's own channels and answers each element's pulls from them (`process.au#1`, `#8`), and a pull on an element the unit does not have is answered with flagged silence (`process.au#3`); a unit whose elements total more than a block serves is refused at load (`PluginTooWide`), as the system's AUSpatialMixer (32 input channels) is until the width limit rises (row `plugin-wider-than-sixteen`). Tested by `AUMultiChannelMixer` in `tests/render/au_input_elements.rs` and, for the refusal, `a_unit_wider_than_a_block_is_refused_at_load` and `a_system_unit_wider_than_a_block_is_refused_at_load` in `tests/au_multibus.rs`.
