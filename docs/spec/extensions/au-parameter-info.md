# Extension `tutti.ext.au.parameter-info`

Status: draft. Short name: `ext-au-parameter-info`. AU only:
`kAudioUnitProperty_ParametersForOverview` (57), `kAudioUnitProperty_DependentParameters`
(45), `kAudioUnitProperty_ParameterHistoryInfo` (53) with the parameter flags
`kAudioUnitParameterFlag_IsGlobalMeta`, `IsElementMeta` and `PlotHistory`. Grouped: all
three are what an AU says about a parameter beyond its declared fields. Not here, because
each fills a neutral field (rows proposed for `params` §8): `ParameterValueStrings` (names
of stepped values), `ParameterClumpName` (group name), `ParameterIDName` (short name).

Why no other format has them, against `params` §8: a meta-parameter (one whose write moves
others) and a plotted history have no counterpart; CLAP's remote controls, VST3's roles and
VST2's display index (`tutti.ext.vst2.param-properties`) are the nearest, and they are
other extensions. The overview shortlist is the one concept with kin in three formats (CLAP
remote controls, AU overview, VST2 display order); it becomes a neutral `params` facet if
the CLAP and VST2 extensions are written to the same shape.

## 1. Model

```wit
enum meta-kind { global, element }       // IsGlobalMeta, IsElementMeta
record history-info { updates-per-second: hertz, duration: seconds }

resource au-parameter-info {             // the facet
  overview:   func(count: u32) -> future<result<list<param-id>, info-error>>;
  dependents: func(meta: param-id) -> future<result<list<param-id>, info-error>>;
  meta:       func(id: param-id) -> result<option<meta-kind>, info-error>;
  history:    func(id: param-id) -> future<result<option<history-info>, info-error>>;
}
variant info-error {
  refused(info-refused), unreached(unreached), declined,    // declined: the unit said no
}
enum info-refused { undeclared-parameter, lost }
```

1. The facet is offered for every AU instance, certainty `unknown`: each property is the
   unit's own answer per question; for any other format it is absent as `not-expressible`.
   `ext-au-parameter-info.model#1`
2. `overview(n)` is the unit's list of its `n` most important parameters, in the unit's
   order, which is not the declaration order. A unit that has none answers an empty list.
   Ids not declared to the host are dropped from the list and counted in
   `ext-au-parameter-info.dropped`. `ext-au-parameter-info.model#2`
3. `meta(id)` is `some` for a parameter flagged as a meta-parameter and is read at load with
   the declaration. `dependents(meta)` is refused as `undeclared-parameter` for a parameter
   that is not one. `ext-au-parameter-info.model#3`
4. `history(id)` is `some` only for a parameter flagged `PlotHistory`; the figures are the
   unit's suggestion for plotting and have no effect on delivery.
   `ext-au-parameter-info.model#4`
5. Only parameters of the global scope are named: a dependent in another scope, or an
   overview entry in one, is **Missing** (`params.au#2`) and is dropped as `#2` says.
   `ext-au-parameter-info.model#5`

## 2. Operations

```
overview, dependents, history   [app -> host, control & loaded]   // asks the unit, an answer
meta                            [app -> host, any]                 // from the host's record
```

control:
1. Each asking call is a question of the plugin: it returns a `future` filled when the
   unit's property read has returned, at the next main pump in process
   (`fund.wait#1`, `#3`). Releasing it changes nothing. `ext-au-parameter-info.op#1`
2. After a write of a meta-parameter (the app's, or the plugin's own edit of it), the host
   re-reads the values of its dependents and raises `params.rescanned` with `values` set
   (`params.notice#1`). The host reads the dependents once, at load, and again at a rescan
   of `info`. (practice, not in the header) `ext-au-parameter-info.op#2`
3. A dependent's re-read value becomes its base (`params.edit#2`); it is reported as a
   plugin change, not as a host write. `ext-au-parameter-info.op#3`

## 3. Format obligations

Each statement binds the host's mapping of AU only.

1. A host may ask for the `N` most important parameters; the size of the array it passes
   sets how many are returned. (AudioUnitProperties.h) `ext-au-parameter-info.au#1`
2. `DependentParameters` is asked of a parameter flagged `IsGlobalMeta` or `IsElementMeta`.
   (AudioUnitProperties.h) `ext-au-parameter-info.au#2`
3. For `IsGlobalMeta`, a dependent that is not global is dependent in every element of its
   scope; for `IsElementMeta`, its dependents are all of one scope and are dependent only
   within one element. (AudioUnitProperties.h) `ext-au-parameter-info.au#3`
4. `ParameterHistoryInfo` is read for a parameter flagged `PlotHistory`; it gives the
   suggested number of reads per second and the duration to plot. (AudioUnitProperties.h)
   `ext-au-parameter-info.au#4`

### Format text is ambiguous or silent

1. *What a host does with dependents:* the header says hosts "can interrogate" the property
   to learn which parameters depend on a meta-parameter and states no duty. The host's
   re-read is `op#2`. (practice, not in the header) `ext-au-parameter-info.amb#1`
2. *Overview count:* the header gives no count. The host asks with the number the app
   gives and never more than the parameter count. (practice, not in the header)
   `ext-au-parameter-info.amb#2`
3. *History reads:* the unit's suggested rate is for the host's UI to poll; the host reads
   no value at that rate. `ext-au-parameter-info.amb#3`

## 4. Hosting

1. Out of process, each asking call is an answer that crosses the process edge with its
   deadline (`fund.wait#3`); `meta` is part of the declaration the server sends at load.
   `ext-au-parameter-info.hosting#1`

## 5. Notices and counters

| id | counter | counts |
|---|---|---|
| `ext-au-parameter-info.counter#1` | `ext-au-parameter-info.dropped` | overview or dependent ids not declared to the host, or in a scope the host does not map |

This extension raises no notice of its own; a dependent's change is `params.notice#1`.

## 6. Differences from the code today

- `ParametersForOverview`: read by tutti-au-host and carried as `ParameterInfo.overview`
  (a flag of the neutral parameter, `params` §11); the facet that lists the overview is
  **Missing**.
- `DependentParameters`: bound; tutti-au-host has `dependent_parameters`; the meta flag is
  read in the declaration. Unused above tutti-au-host, and no re-read follows a meta write:
  **Missing**.
- `ParameterHistoryInfo`: **absent**; the flag `PlotHistory` is not read.
