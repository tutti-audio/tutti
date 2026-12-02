# Extension `tutti.ext.vst3.param-remap`

Status: draft. Short name:
`ext-vst3-param-remap`. Format: VST3 (`IRemapParamID`, ivstremapparamid.h; the restart flag
`kParamIDMappingChanged`, ivsteditcontroller.h). No other format lets a plugin map the
parameter ids of another plugin or an older version onto its own: CLAP's draft state-converter
factory and AU have only a state conversion (`load` §6, "replaces"), and VST2 parameters have
no ids but their index. Promoted to `params` or `load` if a second format maps parameter ids.
Related statements: `params.vst3#5`.

## 1. Model

```wit
// on a VST3 instance whose controller answers IRemapParamID:
//   vst3-param-remap: func() -> result<param-remap, absent>
resource param-remap {
  compatible: func(replaced: plugin-id, old: param-id)
                -> future<result<option<param-id>, ask-error>>;
}
```

1. The facet is offered when the controller answers the interface (authoritative
   `queryInterface`, learned at load); otherwise absent as `declined`; other formats
   `not-expressible`. `ext-vst3-param-remap.model#1`
2. `compatible` asks the plugin, for a plugin that is being replaced and a parameter of it,
   which parameter of this plugin plays the same part. The replaced plugin is named by its
   plugin id (a VST3 plugin by its processor class id; the parameters of a VST2 plugin are
   named by index). The answer is `some(new)` (it may equal `old`) or `none` when no
   compatible parameter exists. (ivstremapparamid.h) `ext-vst3-param-remap.model#2`
3. The answer is a pure answer, filled later: it changes no value, and releasing it changes
   nothing (`params.text#1`, `#3`). `ext-vst3-param-remap.model#3`
4. The plugin tells that its ids changed by the restart flag `kParamIDMappingChanged`; it
   raises it from the controller's `setComponentState` or `setState` when it finds the state
   belonged to an older version or to a plugin it replaces. (ivsteditcontroller.h)
   `ext-vst3-param-remap.model#4`

## 2. Operations and notices

```
tags: [app -> host, main]            // compatible
      [plugin -> host, main]         // restartComponent(kParamIDMappingChanged)
```
1. `compatible` is asked on `main` while the instance is initialised; the host answers
   through its answer (`fund.wait#3`). (ivstremapparamid.h) `ext-vst3-param-remap.op#1`
2. When the plugin raises the flag the host reads the parameter declaration again, as for
   `kParamTitlesChanged` (`life.vst3#6`), and raises the notice
   `ext-vst3-param-remap.ids-changed` once the host's own records are remapped
   (`params.vst3#5`); it ends the epoch for `info` (`params.notice#1`).
   `ext-vst3-param-remap.op#2`
3. What the app remaps is its own: the ids it saved in automation lanes, mappings and
   modulation, through `compatible`; the host remaps only its own records (the wanted values,
   the unapplied list). `ext-vst3-param-remap.op#3`
4. The flag arrives from inside a state load; the host does not act until the load's call
   returns, then reads the declaration and raises the notice before the load's answer is
   filled, so a read after the answer sees the new ids. (ivsteditcontroller.h, and
   `state.load#2`) `ext-vst3-param-remap.op#4`
5. The host never remaps on its own: an app that does not call `compatible` keeps its old
   ids and the host answers each by name as undeclared (`fund.error#1`). The host keeps no
   table of `old -> new` ids. `ext-vst3-param-remap.op#5`

## 3. Format obligations

1. When the flag is raised, the host remaps any used parameter, such as automation, by
   asking the interface. (ivsteditcontroller.h) `ext-vst3-param-remap.vst3#1`
2. The remapped id keeps the automation's behaviour: it matches the one it replaces.
   (ivstremapparamid.h) `ext-vst3-param-remap.vst3#2`

*Ambiguous or silent.*
1. What the replaced class id is for a VST2 plugin: the header says "TUID of plug-in
   (processor)" and "paramID (or index for VST 2 plug-ins)" and does not say which TUID a
   VST2 plugin has. The host passes the id the app names, unchanged; the app takes it from
   the `replaces` list of its description (`load.replace#1`). (practice, not in the header)
   `ext-vst3-param-remap.amb#1`

## 4. Hosting

1. The same in both hostings; the question crosses as an answer and the flag as a restart
   request. `ext-vst3-param-remap.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-vst3-param-remap.notice#1` | `ext-vst3-param-remap.ids-changed` | the plugin raised `kParamIDMappingChanged` and the host's records are remapped (`op#2`) | ordered |

This extension has no counter.

## 6. Differences from the code today

- Bound, unused: the format host's `remap_param_id` asks the plugin and is documented as
  caller-driven; nothing calls it. The flag is folded into an info rescan
  (`RescanScope::Info`), the same request as a title change, and raises no notice of its own
  (`params` §11).
- The question is synchronous in the format crate; the answer form is `fund.wait#1`'s.
