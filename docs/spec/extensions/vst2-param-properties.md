# Extension `tutti.ext.vst2.param-properties`

Status: draft. Short
name: `ext-vst2-param-properties`. VST2 only: `effGetParameterProperties` with
`VstParameterProperties` and `VstParameterFlags` (`aeffectx.h`), and `effCanBeAutomated`
(`aeffectx.h`). No other format describes a parameter by one optional record whose
fields are valid flag by flag: `params` §8 maps CLAP flags, VST3 `ParameterInfo` and AU
parameter info into the neutral fields directly, and `params.model#3` gives the neutral
answer for what a format does not say. What this record holds that the neutral
`param-info` does not (display order, step sizes, the plugin's ramp claim, category counts)
has no counterpart: CLAP's remote controls and VST3's roles are other extensions.
Promoted to `params` if a second format gains display order or step sizes.

## 1. Model

```wit
record vst2-param-properties {            // each option is some only where its flag is set
  switch: bool,                            // kVstParameterIsSwitch
  integer-range: option<tuple<s32, s32>>,  // UsesIntegerMinMax: minInteger, maxInteger
  integer-step: option<tuple<s32, s32>>,   // UsesIntStep: stepInteger, largeStepInteger
  float-step: option<float-steps>,         // UsesFloatStep
  display-index: option<u16>,              // SupportsDisplayIndex, from 0
  category: option<vst2-category>,         // SupportsDisplayCategory
  can-ramp: bool,                          // kVstParameterCanRamp
  label: string, short-label: string,      // up to 63 and 7 bytes
}
record float-steps { step: normalized, small: normalized, large: normalized }
record vst2-category { index: u16, count: u16, label: string }   // index: group index + 1

resource vst2-parameters {                 // the facet; certainty `unknown`
  properties: func(id: param-id) -> result<option<vst2-param-properties>, ask-error>;
}
```

1. The facet is offered for every VST2 instance, certainty `unknown`: whether a parameter
   has properties is the plugin's per-parameter answer ("1 if supported"). For another
   format it is absent as `not-expressible`. `ext-vst2-param-properties.model#1`
2. A parameter the plugin does not describe answers `none`. A field whose flag is not set
   is none; the host never reads the bytes of a field its flag does not guard.
   `ext-vst2-param-properties.model#2`
3. The host decides absence from the opcode's return value, never from the buffer, which
   an unimplemented opcode leaves as the zeros the host put there.
   `ext-vst2-param-properties.model#3`
4. The properties feed the neutral declaration at load, once, and the facet answers from
   the host's record, asking the plugin nothing:
   `switch` gives `steps` as `toggle`; an integer range with an integer step gives
   `stepped(n)` for a range that can be stepped through, and a range that cannot (a
   non-positive step, an inverted range, a span past `s32`) gives `steps` as `unknown`;
   `short-label` gives `short-name`; `category` gives `group` (`params.model#4`, one
   level deep). `ext-vst2-param-properties.model#4`
5. `can-ramp` is a reading only. VST2 takes no ramp (`params` §8, row "ramp": N/A), so it
   changes no delivery. `ext-vst2-param-properties.model#5`
6. `effCanBeAutomated` answers the neutral `automatable` flag as `yes` or `no`, per
   parameter and authoritative: the header gives 1 for true and 0 for false and no "don't
   know". `read-only` and `hidden` stay `not-reported` (`params.model#3`).
   `ext-vst2-param-properties.model#6`

7. Where the flag gives an integer range, the range is the parameter's declared plain range,
   and `params.to-plain` and `from-plain` for VST2 map the normalized value onto it; a
   parameter without one answers `to-plain` as *declined*. It is the only range the format
   states; the format has no plain-value call (`params.text#1`).
   `ext-vst2-param-properties.model#7`

## 2. Operations

```
properties   [app -> host, any]                 // answers from the host's record
read at load [host -> plugin, main & loaded]    // effGetParameterProperties, effCanBeAutomated
```

main:
1. After the instance is opened, for each parameter in declaration order, ask
   `effCanBeAutomated` and `effGetParameterProperties` with a zeroed record and the
   parameter's index, which is checked against the parameter count first.
   `ext-vst2-param-properties.op#1`
2. Decode the record flag by flag (`model#2`); a label is read at most as far as its
   field is long (64, 8 and 24 bytes), whether or not it ends in a terminator.
   `ext-vst2-param-properties.op#2`
3. When a rescan of `info` is raised for the instance, repeat steps 1 and 2 and keep the
   neutral declaration's ids stable (`fund.identity#3`). `ext-vst2-param-properties.op#3`

## 3. Format obligations

Each statement binds the host's mapping of VST2 only.

1. A group of fields is valid only when its flag is set: `minInteger`/`maxInteger` under
   `UsesIntegerMinMax`, `stepInteger`/`largeStepInteger` under `UsesIntStep`,
   the three float steps under `UsesFloatStep`, `displayIndex` under
   `SupportsDisplayIndex`, the category fields under `SupportsDisplayCategory`.
   (aeffectx.h) `ext-vst2-param-properties.vst2#1`
2. A category of 0 means no category; any other value is the group index plus 1.
   (aeffectx.h) `ext-vst2-param-properties.vst2#2`
3. The display index is where the parameter is to be shown, from 0; a host scans all
   parameters to learn the order. (aeffectx.h) `ext-vst2-param-properties.vst2#3`
4. A short label is at most 8 bytes, "recommended: 6 + delimiter". (aeffectx.h)
   `ext-vst2-param-properties.vst2#4`
5. `effCanBeAutomated` takes the parameter index and returns 1 for true and 0 for false.
   (aeffectx.h) `ext-vst2-param-properties.vst2#5`

### Format text is ambiguous or silent

1. *`label`:* the header says "parameter label", which VST2 uses both for the name and for
   the unit text (`effGetParamName`, `effGetParamLabel`). The host takes the neutral name
   from `effGetParamName` and `unit-text` from `effGetParamLabel`, and keeps this field
   as read. (practice, not in the header) `ext-vst2-param-properties.amb#1`
2. *When read:* the header names no stage; the host reads after `effOpen`, when the
   parameter count is valid. (practice, not in the header) `ext-vst2-param-properties.amb#2`
3. *Category lists:* there is no call that lists categories, only the fields repeated on
   each parameter. The host forms one group per distinct index, naming it from the first
   parameter's label that has it. (practice, not in the header)
   `ext-vst2-param-properties.amb#3`
4. *An unimplemented `effCanBeAutomated`:* the dispatcher's 0 reads as `no`. The header has
   no value for "not implemented". (practice, not in the header)
   `ext-vst2-param-properties.amb#4`
5. *Re-read:* the header names no trigger for a change of properties.
   `op#3` follows the plugin's rescan request. `ext-vst2-param-properties.amb#5`

## 4. Hosting

VST2 is in process only (`fund.hosting#3`). `ext-vst2-param-properties.hosting#1`

## 5. Notices and counters

No notice and no counter of its own. A re-read is announced by `params.notice#1`
(`params.rescanned`).

## 6. Differences from the code today

- `effGetParameterProperties`: wired into the neutral declaration in tutti-vst2-host
  (`parameter_properties`: integer range and steps, short label, category), and decoded
  flag by flag. Display index, the float steps and `can-ramp` are decoded and **unused**.
  No facet reaches the app: **Missing**.
- `effCanBeAutomated`: wired, asked per parameter into the `automatable` flag; a 0 answer is
  `no` (`amb#4`).
- The rescan re-read (`op#3`) is unverified.
