# Extension `tutti.ext.vst2.total-samples`

Status: draft. Short
name: `ext-vst2-total-samples`. VST2 only: `effSetTotalSampleToProcess` (VST 2.3
extensions, `aeffectx.h`; "[value]: number of samples to process, offline only!").
No other format is told the length of an offline render: the `timing` §6 rows give CLAP,
VST3 and AU a render mode and nothing else (CLAP `render.set`, VST3 `processMode`, AU
`OfflineRender`), and no `process` row carries a length. Promoted to `timing` if a second
format gains it (then it joins the render-mode entry, see `model#5`).

## 1. Model

```wit
resource total-frames {                 // the facet
  // the frames the render's start carried; none: not told
  length: func() -> reading<option<frames>>;
}
```

1. The facet is offered for every VST2 instance, certainty `unknown`: the opcode has no
   capability answer (`fund.capability#13`); for any other format it is absent as
   `not-expressible`. `ext-vst2-total-samples.model#1`
2. The length is a count of frames of one channel: the header's "samples" are the frames
   of a block (`sampleFrames`, `deltaFrames`). `ext-vst2-total-samples.model#2`
3. The length is a fact about the render the instance belongs to, never an app setting on
   an instance (`timing.mode#1`): the value is whatever the render says it will process,
   or none when it does not know. `ext-vst2-total-samples.model#3`
4. Applied is published when the dispatcher call returns (`fund.wanted#3`); the value
   is the render's (`model#5`). `ext-vst2-total-samples.model#4`

5. The length enters the host through the render's own start, beside the render mode
   (`timing.mode#1`), as one entry per fact: the facet has no setter and is a reading.
   `ext-vst2-total-samples.model#5`

## 2. Delivery

```
[host -> plugin, audio & active & !processing]    // where the claim is held, before the start
```

audio (the thread holding the claim, `life.model#2`):
1. The host sends the length only in the offline render mode and only when the length is
   some. In the realtime mode it sends nothing, never 0. `ext-vst2-total-samples.deliver#1`
2. It is sent after activation and before `effStartProcess`, so the plugin has it when
   processing starts. A restart (`life.restart`) sends it again before the start, from the
   wanted value. (practice, not in the header) `ext-vst2-total-samples.deliver#2`
3. A new offline render on the same instance with another length sends the new length
   before its start. `ext-vst2-total-samples.deliver#3`
4. A render whose length is not known when it starts sends nothing; the host never sends
   a later correction (the header gives no such call). `ext-vst2-total-samples.deliver#4`

## 3. Format obligations

Each statement binds the host's mapping of VST2 only.

1. The opcode is sent for offline processing only. (aeffectx.h)
   `ext-vst2-total-samples.vst2#1`
2. The value is the number of samples to process. (aeffectx.h)
   `ext-vst2-total-samples.vst2#2`

### Format text is ambiguous or silent

1. *When:* the header gives no stage or thread. The host sends it as `deliver#2` says.
   (practice, not in the header) `ext-vst2-total-samples.amb#1`
2. *Unknown length:* the header says nothing; see `deliver#4`. (practice, not in the
   header) `ext-vst2-total-samples.amb#2`
3. *What "samples" count:* see `model#2`. (practice, not in the header)
   `ext-vst2-total-samples.amb#3`
4. *Seeks and loops inside an offline render:* the header says nothing; the host sends no
   second length. `ext-vst2-total-samples.amb#4`

## 4. Hosting

VST2 is in process only (`fund.hosting#3`), so there is one hosting. `ext-vst2-total-samples.hosting#1`

## 5. Notices and counters

No notice and no counter. The opcode has no answer to count.

## 6. Differences from the code today

- The opcode is bound in tutti-vst2-ffi (`SetTotalSampleToProcess`) and **never called**:
  bound but unused. The render has no length to give: **Missing**.
