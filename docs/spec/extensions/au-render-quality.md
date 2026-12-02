# Extension `tutti.ext.au.render-quality`

Status: draft. Short
name: `ext-au-render-quality`. AU only: `kAudioUnitProperty_RenderQuality` (26),
`AUAudioUnit.renderQuality`, the enum `kRenderQuality_Max` to `_Min`. No other format has a
host-set quality or CPU trade-off: `timing` §6 has rows for latency, tail, render mode,
reset and prefetch only, and the render mode (`timing.mode`) is two-valued
(`fund.rt#8`). Promoted to a `timing` operation if a second format gains a host-set
quality level.

## 1. Model

```wit
variant quality-error {
  refused(quality-refused), unreached(unreached), declined,   // declined: the unit refused
}
enum quality-refused { lost }

resource au-render-quality {            // the facet
  // `u7` is 0 to 127, the header's range
  quality: func() -> result<reading<u7>, quality-error>;
  set: func(quality: u7) -> result<_, quality-error>;
}
// named values: max 127, high 96, medium 64, low 32, min 0
```

1. The facet is offered for an AU instance whose unit answers the property (authoritative:
   the property's info, read at load); otherwise it is absent as `declined`; for any
   other format it is absent as `not-expressible`. `ext-au-render-quality#1`
2. The value is the app's policy. The host writes nothing until the app sets one, and
   never derives it from the render mode. `ext-au-render-quality#2`
3. A value outside 0 to 127 is unwritable: the argument type refuses it, so the host
   never relies on a unit refusing it. `ext-au-render-quality#3`
4. Quality is a level with wanted and applied (`fund.wanted#1`-`#3`); applied is
   published when the property write returns. A write the unit declines is given up with
   `fund.level-declined` (`fund.wanted#5`). `ext-au-render-quality#4`

## 2. Operations

```
set      [app -> host, control]
quality  [app -> host, any]        // answers from the host's record
```

control:
1. `set` on a `lost` instance is refused as lost (`fund.error#13`). Nothing changes.
   `ext-au-render-quality#5`
2. Record the value as wanted; write the property (`#9` while active); publish applied when
   the write returns. `ext-au-render-quality#6`
3. A wanted quality is replayed after a reload and after a restart, before activation.
   `ext-au-render-quality#7`
4. After a state load (`state.load#2`) the host re-reads the property: the unit's saved
   state carries a render quality, and the reading follows it. The app's earlier write is
   stale after the load (`fund.wanted#6`). `ext-au-render-quality#8`

5. A write made while the instance is active is carried out where a reset is
   (`timing.reset#5`): by the thread holding the claim, between blocks, so it never
   overlaps a render. The header states no thread or stage rule for the property; the host
   takes the safe one. `ext-au-render-quality#9`

## 3. Format obligations

Each statement binds the host's mapping of AU only.

1. The quality is 0 to 127, higher meaning better quality and more CPU.
   (AudioUnitProperties.h) `ext-au-render-quality.au#1`
2. The unit may keep the render quality in its saved state (preset key `render-quality`);
   the host leaves that key to the unit. (AudioUnitProperties.h) `ext-au-render-quality.au#2`

### Format text is ambiguous or silent

1. *Relation to offline render:* the header describes quality as a trade-off between CPU,
   latency and quality, and the offline flag as permission for a costlier algorithm. It
   states no link. The host links neither: quality and render mode are set apart.
   (practice, not in the header) `ext-au-render-quality.amb#1`
2. *Latency:* the header names latency among the things quality trades. The host reads
   latency after every activation and on the unit's notice (`timing.read#1`), and does not
   re-read it for a quality write. (practice, not in the header)
   `ext-au-render-quality.amb#2`
3. *Out of range:* the header gives the range and no behaviour past it; see `#3`.
   `ext-au-render-quality.amb#3`

## 4. Hosting

1. The write is made in the process where the unit lives; out of process the wanted value
   crosses as a level, and the reading and the refusal cross as notices. Stage rule and
   replay are the same in both hostings. `ext-au-render-quality.hosting#1`

## 5. Notices and counters

No notice and no counter of its own; a write the unit declines is `fund.level-declined`
(`fund.notice#5`).

## 6. Differences from the code today

- tutti-au-host reads and writes the property (`render_quality`, `set_render_quality`,
  range-checked to 127; a unit without the property gives an error, 8 of the 12 units of
  its corpus have it). No caller above tutti-au-host: bound but unused.
- No replay after a reload, no re-read after a state load, no facet: **Missing**.
