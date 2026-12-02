# Extension `tutti.ext.vst3.function-roles`

Status: draft. Short name:
`ext-vst3-function-roles`. Format: VST3 (`IParameterFunctionName`, `FunctionNameType`;
ivstparameterfunctionname.h). No other format names the meaning of a parameter: CLAP's
`param-indication` is a mapping the host tells the plugin (`tutti.ext.clap.param-indication`),
the opposite direction; AU and VST2 declare none (`params` §8). Promoted to `params` if a
second format lets a plugin say what a parameter is for.

## 1. Model

```wit
enum function-role {
  gain-reduction, gain-reduction-max, gain-reduction-peak-hold,   // "Comp:GainReduction", ...
  reset-gain-reduction-max,                                       // "Comp:ResetGainReductionMax"
  low-latency-mode,                                               // 0 off, 1 on
  dry-wet-mix,                                                    // 0 dry, 0.5 half, 1 wet
  randomize,
  pan-x, pan-y, pan-z,                       // "PanPosCenterX/Y/Z", [0, 1]
}
record role-binding { unit: group-id, role: function-role, param: param-id }
// on a VST3 instance whose controller answers IParameterFunctionName:
//   vst3-function-roles: func() -> result<function-roles, absent>
resource function-roles { list: func() -> list<role-binding>; }
```

1. The facet is offered when the controller answers the interface (authoritative
   `queryInterface`, learned at load); otherwise absent as `declined`; other formats
   `not-expressible`. `ext-vst3-function-roles.model#1`
2. A role names one parameter in one unit; a parameter may have several roles and a role has
   at most one parameter per unit. The root unit is unit 0. (ivstparameterfunctionname.h)
   `ext-vst3-function-roles.model#2`
3. The roles are a reading the plugin gives. It is read at load, after every activation and
   again whenever `params.rescanned` with `info` is raised; it is never written.
   `ext-vst3-function-roles.model#3`
4. A role is the plugin's own statement of meaning: the app may bind a control (a meter, a
   dry-wet knob, a randomize button, a panner) to the parameter, and the value is read and
   written through `params.set`, `params.read` and `params.to-plain`, never through this
   facet. (ivstparameterfunctionname.h) `ext-vst3-function-roles.model#4`
5. A gain-reduction role names a reading: its plain value is the plugin's own
   (`normalizedParamToPlain`, for example -6 dB) and is asked through `params.to-plain`.
   `reset-gain-reduction-max` and `randomize` name parameters that act as buttons.
   (ivstparameterfunctionname.h) `ext-vst3-function-roles.model#5`

## 2. Operations

```
tags: [host -> plugin, main]       // the question, while initialised or connected
      [app -> host, any]           // list
```
1. For every unit the plugin declares and for every role, the host asks
   `getParameterIDFromFunctionName`; `kResultFalse` with `kNoParamId` means the unit has no
   such role. The host asks every role of the list above and no other name.
   (ivstparameterfunctionname.h) `ext-vst3-function-roles.op#1`
2. `list` answers from the host's record and asks the plugin nothing.
   `ext-vst3-function-roles.op#2`

## 3. Format obligations

1. The question names the unit; the answer is for that unit only. (ivstparameterfunctionname.h)
   `ext-vst3-function-roles.vst3#1`
2. The plain value of a role's parameter is asked through the controller's
   `normalizedParamToPlain`. (ivstparameterfunctionname.h) `ext-vst3-function-roles.vst3#2`

*Ambiguous or silent.*
1. A function name the plugin answers that this list does not carry: the header's list is
   the set of constants (`FunctionNameType`); a name outside it is not asked.
   `ext-vst3-function-roles.amb#1`
2. When the roles change: the header names no restart flag for them. The host re-asks after
   an info rescan (`kParamTitlesChanged`, `kParamIDMappingChanged`). (practice, not in the
   header) `ext-vst3-function-roles.amb#2`

## 4. Hosting

1. The same in both hostings; the list is a reading the server hands over with the
   parameter list. `ext-vst3-function-roles.hosting#1`

## 5. Notices and counters

This extension raises no notice (a change is `params.rescanned`) and has no counter.

## 6. Differences from the code today

- Wired for five of the ten roles: the format host asks `DryWetMix`, `PanPosCenterX/Y/Z` and
  `LowLatencyMode` per unit and gives each answered parameter a `ControlRole` in the neutral
  parameter type (`apply_function_roles`; a parameter two functions point at keeps the first).
- Absent: `Comp:GainReduction`, `Comp:GainReductionMax`, `Comp:GainReductionPeakHold`,
  `Comp:ResetGainReductionMax` and `Randomize` are not asked (`model#5`, `op#1`).
- The roles ride the neutral parameter type, not a facet.
