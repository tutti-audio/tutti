# Extension `tutti.ext.au.buffer-allocation`

Status: draft. Short
name: `ext-au-buffer-allocation`. AU only: `kAudioUnitProperty_ShouldAllocateBuffer` (51),
`AUAudioUnitBus.shouldAllocateBuffer` (macOS 10.13+), `kAudioUnitProperty_InPlaceProcessing`
(29), `AUAudioUnit.canProcessInPlace`. No other format lets the host choose who allocates a
bus's buffer: CLAP, VST3 and VST2 always have the host supply every buffer (`ports.vst3#1`;
`ports` §5 rows "in-place" and "silence flags"). Whether a host shares input and output
buffers is neutral (`ports.inplace#1`), and CLAP's `IN_PLACE_PAIR` is **Missing** in that
row; only the AU unit's own statement of in-place capability is specific to AU. Promoted to
a `ports` operation if a second format gains a buffer-ownership choice; the in-place reading
joins `ports.inplace#1` when CLAP's pair is read.

## 1. Model

```wit
variant buffers-error {
  refused(buffers-refused), unreached(unreached), declined,   // declined: the unit refused
}
enum buffers-refused { no-such-bus, not-loaded, lost }

resource au-buffers {                  // the facet; `supported` when the unit answers the property
  // does the unit allocate the bus's buffer
  allocation: func(direction: direction, bus: u32) -> result<reading<bool>, buffers-error>;
  set-allocation: func(direction: direction, bus: u32, allocate: bool)
                    -> result<_, buffers-error>;
  // what the unit says: it can process input in the buffer it is given (a reading)
  can-process-in-place: func() -> future<result<bool, buffers-error>>;
}
```

1. The facet is offered for an AU instance whose unit answers the property (authoritative:
   the property's info, read at load); otherwise it is absent as `declined`. For any other
   format it is absent as `not-expressible`. `ext-au-buffer-allocation.model#1`
2. A bus's allocation starts as `true`, the header's default, and the host writes nothing
   until the app does. `ext-au-buffer-allocation.model#2`
3. `set-allocation` is a level: wanted is the app's value; applied is the value after the
   unit's property write returned. A write the unit declines is given up with
   `fund.level-declined` (`fund.wanted#5`). `ext-au-buffer-allocation.model#3`
4. `can-process-in-place` is a reading of the unit, never written by the host. A unit that
   does not implement the property answers it as `declined`, never as `false`.
   `ext-au-buffer-allocation.model#4`

## 2. Operations

```
set-allocation       [app -> host, control & loaded]
allocation           [app -> host, any]            // answers from the host's record
can-process-in-place [app -> host, control & loaded]   // answered when the unit has been asked
```

control:
1. `set-allocation` on an instance that is not `loaded` is refused as `not-loaded`; an
   input or output bus that does not exist is refused as `no-such-bus`. Nothing changes.
   `ext-au-buffer-allocation.op#1`
2. Otherwise record the value as wanted, write the unit's property for that bus, and publish
   applied when the write returns. `ext-au-buffer-allocation.op#2`
3. A wanted allocation is replayed after a reload and after a restart, before activation.
   `ext-au-buffer-allocation.op#3`
4. The host decides whether to hand a unit shared buffers (`ports.inplace#1`); the host
   uses `can-process-in-place` for that decision and never shares buffers with a unit that
   answered `false`. `ext-au-buffer-allocation.op#4`

## 3. Format obligations

Each statement binds the host's mapping of AU only.

1. On an output bus whose allocation is `false`, every render is given a non-null buffer
   pointer for that bus. (AUAudioUnit.h) `ext-au-buffer-allocation.au#1`
2. On an input bus whose allocation is `false`, the unit pulls with null pointers and the
   host's answer to the pull supplies the pointers; with `true` the unit pulls with non-null
   pointers and the host's answer may replace them with its own. (AUAudioUnit.h)
   `ext-au-buffer-allocation.au#2`
3. A unit that needs a buffer on a bus that has none fails the render; the host therefore
   turns allocation off only on a bus it always supplies. (AudioUnitProperties.h)
   `ext-au-buffer-allocation.au#3`
4. The property is not set on an initialised unit. (AudioUnitProperties.h)
   `ext-au-buffer-allocation.au#4`
5. A host asks for in-place processing by passing null pointers in the output buffer list
   of a unit that can process in place; the unit then processes in its input buffers.
   (AUAudioUnit.h) `ext-au-buffer-allocation.au#5`

### Format text is ambiguous or silent

1. *In-place with a unit that says it cannot:* the header says only that the property
   "determines if the audio unit can process input data on the same data as is provided".
   The host never shares buffers then. (practice, not in the header)
   `ext-au-buffer-allocation.amb#1`
2. *v3 stage:* `shouldAllocateBuffer` carries no stage rule. It follows the v2 rule
   (`au#4`). (practice, not in the header) `ext-au-buffer-allocation.amb#2`
3. *v2 write of `InPlaceProcessing`:* the header says it "can be turned off if the host has
   a particular buffer management strategy" and gives no duty. The host does not write it.
   (practice, not in the header) `ext-au-buffer-allocation.amb#3`

## 4. Hosting

1. The value is applied in the process where the unit lives (the app's or the server's);
   out of process the wanted value crosses as a level and the reading crosses as an answer.
   The stage rule and the replay are the same in both hostings.
   `ext-au-buffer-allocation.hosting#1`

## 5. Notices and counters

This extension has no notice and no counter of its own. A write the unit
declines is `fund.level-declined` (`fund.notice#5`).

## 6. Differences from the code today

- `ShouldAllocateBuffer`: **absent** (no property type in tutti-au-ffi, no use).
- `InPlaceProcessing`: bound in tutti-au-ffi and read by tutti-au-host's
  `supports_in_place_processing`; nothing above tutti-au-host and nothing in the render
  path calls it (bound but unused). `ports` §5's cell "Mapped `InPlaceProcessing`" is
  therefore not what the code does.
- The facet is **Missing**.
