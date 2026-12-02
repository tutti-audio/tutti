# Extension `tutti.ext.au.diagnostics`

Status: draft. Short name: `ext-au-diagnostics`. AU only: `kAudioUnitProperty_CPULoad` (6)
and `kAudioUnitProperty_LastRenderError` (22). Grouped: both are a unit's own statement
about its render, read for display and diagnosis, and neither changes what the host does.

Why no other format has them, against `process` §4 and `timing` §6: `process` row "a block
the plugin failed" maps CLAP's `CLAP_PROCESS_ERROR`, VST3's result and AU's render status
and carries no cause (`block-status` is an enum); no format reports its own CPU use (the
host measures its own). Promoted to `process` as a cause on `failed`, and to `timing` as a
reading, if a second format gains either; the AU's status code is then the model for the
cause.

## 1. Model

```wit
resource au-diagnostics {                 // the facet
  cpu-load: func() -> future<result<normalized, diagnostics-error>>;   // duty cycle, 0 to 1
}
variant diagnostics-error {
  refused(diagnostics-refused), unreached(unreached), declined,
}
enum diagnostics-refused { not-active, lost }
record render-error { status: s32 }       // the unit's OSStatus, verbatim
// notice: au.render-error { render-error }
```

1. The facet is offered for an AU instance; certainty `unknown`, each property being the
   unit's answer per question. For any other format it is absent as `not-expressible`. A
   unit without `CPULoad` answers `declined`. `ext-au-diagnostics.model#1`
2. `cpu-load` is the share of the render time the unit spends in its render call, as the
   unit reports it: a reading, never a level, and never used by the host for any decision
   (skipping, compensation). The unit is the source; the value is `normalized` in the sense
   of the glossary, a value in [0, 1]. A value outside it is *failed*.
   `ext-au-diagnostics.model#2`
3. `au.render-error` is a notice carrying the status the unit gives for a render that
   failed. It is the cause of a block counted in `fund.failed-blocks` (`process.block#6`),
   never a second count. `ext-au-diagnostics.model#3`

## 2. Operations

```
cpu-load            [app -> host, control & active]   // asks the unit, an answer
status of the failed block   [host -> plugin, audio & active]   // the status AudioUnitRender returned
```

control:
1. `cpu-load` is refused as `not-active` when the instance is `loaded` (the unit has not
   rendered), and as lost (`fund.error#13`) when it is `lost`. `ext-au-diagnostics.op#1`
2. After the host counted a failed block for an AU instance, raise `au.render-error` on
   `control` with the status the render call returned for that block (`op#4`), unless it is
   `noErr`. The notice follows the block, not at once. `ext-au-diagnostics.op#2`
3. Failed blocks of one run raise one notice per status; a block whose status equals the
   last raised raises none, which keeps the notices bounded. (practice, not in the
   header) `ext-au-diagnostics.op#3`

4. The cause of a failed block is the status `AudioUnitRender` returned for that block,
   which the host holds from the call: one reading per fact. `LastRenderError` is not read
   for the cause and no listener is registered for it. `ext-au-diagnostics.op#4`

## 3. Format obligations

Each statement binds the host's mapping of AU only.

1. `CPULoad` is the duty cycle, 0 to 1, of the render time the unit spends in its render
   call. (AudioUnitProperties.h) `ext-au-diagnostics.au#1`
2. `LastRenderError` is set when `AudioUnitRender` errors; the unit then fires a
   property-changed notification to its listeners, and a listener reads the property.
   (AudioUnitProperties.h) `ext-au-diagnostics.au#2`

### Format text is ambiguous or silent

1. *Thread of the listener:* the header says nothing; the host registers no listener
   (`op#4`). `ext-au-diagnostics.amb#1`
2. *Stage of `CPULoad`:* the header gives none. The host asks only of an active instance.
   (practice, not in the header) `ext-au-diagnostics.amb#2`
3. *Whether the property is cleared:* the header does not say that a later good render
   resets `LastRenderError`. The host does not read it (`op#4`).
   `ext-au-diagnostics.amb#3`

## 4. Hosting

1. Out of process, the property reads are made in the server and cross as answers; the
   notice crosses in order with the instance's other notices. Stage rules are the same.
   `ext-au-diagnostics.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-au-diagnostics.notice#1` | `au.render-error` | a failed block was counted and the unit gave a status other than `noErr` (`op#2`) | ordered; dropped ones counted in `fund.notices-dropped` |

No counter of its own: failed blocks are `fund.failed-blocks` (`fund.counter#6`).

## 6. Differences from the code today

- `LastRenderError`: bound and read by tutti-au-ffi (`last_render_error`); tutti-au-host
  reads it after a failed offline render and puts it in the render error. The realtime
  path raises no notice and no listener is registered: **Missing** as a notice.
- `CPULoad`: **absent** (no property type, no reader).
