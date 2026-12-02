# Extension `tutti.ext.clap.param-indication`

Status: draft. Short name: `ext-clap-param-indication`.
Format: CLAP only (`clap.param-indication/4`, compatibility id
`clap.param-indication.draft/4`; stable in CLAP 1.2.10, `ext/`). The automation half has
neutral counterparts (VST3 `IAutomationState`, VST2 `audioMasterGetAutomationState`,
`params` §8); the mapping half (a colour, a label and a tooltip on a control that a
hardware controller owns) has none in any format. Promoted to a neutral chapter if a
second format lets the host mark a parameter's mapping.
Related statements: `params.automation#1`.

## 1. Model

```wit
record mapping-indication {
  color: option<rgba>, label: option<string>, description: option<string>,
}
// facet of a CLAP instance:
resource param-indication {
  set-mapping: func(id: param-id, mapping: option<mapping-indication>)
                 -> result<_, write-error>;       // none: the parameter has no mapping
  mapping: func(id: param-id) -> option<mapping-indication>;   // wanted, else applied
}
```

The automation half is the neutral facet `automation-state` (`params.automation#1`): this
extension is how it reaches a CLAP plugin.

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`.
   `ext-clap-param-indication.model#1`
2. The source of both indications is the app. Each is a level, latest per (parameter,
   half), with wanted and applied (`fund.wanted#1`). `ext-clap-param-indication.model#2`
3. The automation states of the neutral model are the five of the header, one to one:
   `none`, `present`, `playing`, `recording`, `overriding`. No narrowing is needed
   (contrast `params`, where VST2 and AU narrow). `ext-clap-param-indication.model#3`
4. An indication is not part of the plugin's state and is off for a new instance: a
   load, a reload and a duplicate start with none, and the host replays the wanted
   indications to it after the instance is created. After a state or preset load the host
   sends the wanted indications again, because the header does not say a load leaves
   them. `ext-clap-param-indication.model#4`
5. A write for an undeclared parameter is refused by name (`write-error`). An indication
   writes no parameter value. `ext-clap-param-indication.model#5`
6. A `none` mapping and an automation state `none` clear what was set.
   `ext-clap-param-indication.model#6`

## 2. Delivery

```
tags: [host -> plugin, main & loaded]       (set_mapping, set_automation)
```

1. The plugin's call is made on `main`; applied is published after it returns
   (`fund.wanted#3`). The plugin's answer is none: a call cannot be refused, so no level
   is given up. `ext-clap-param-indication.deliver#1`
2. In `loaded` and in `active` alike the call is made on `main` (the header names no
   stage). `ext-clap-param-indication.deliver#2`
3. A new write replaces an older one not yet delivered. `ext-clap-param-indication.deliver#3`
4. After a full parameter rescan (`params.notice#1`, `all`) the wanted indications of
   parameters no longer declared are dropped; the others stay.
   `ext-clap-param-indication.deliver#4`
5. A write made off `main` is held and sent at the next main pump (`fund.context#6`).
   `ext-clap-param-indication.deliver#5`

## 3. Format obligations

1. Parameter indications "should not be saved in the plugin context, and are off by
   default". (param-indication.h) `ext-clap-param-indication.header#1`
2. The colour of a mapping is the colour the plugin shows on the control, the label is
   shown on top of the knob, the description is for a tooltip; each is optional.
   (param-indication.h) `ext-clap-param-indication.header#2`
3. The colour semantic of an indication depends upon the host, "to have a consistent
   experience across all plugins". (param-indication.h)
   `ext-clap-param-indication.header#3`

### Ambiguous or silent

1. *Strings.* The label and the description are null-terminated strings with no stated
   limit. The host passes each as the app gave it. `ext-clap-param-indication.amb#1`
2. *Stage.* The header gives `[main-thread]` and no stage. The host calls it in `loaded`
   and `active` (`deliver#2`). (practice, not in the header)
   `ext-clap-param-indication.amb#2`
3. *Restoring indications.* The header says they are not saved and are off by default; it
   does not say the host restores them. The host replays the wanted indications after
   creating an instance and after a state or preset load (`model#4`). (practice, not in
   the header) `ext-clap-param-indication.amb#3`
4. *Who chooses the colours.* The app chooses them; the host sets none of its own.
   (practice, not in the header) `ext-clap-param-indication.amb#4`

## 4. Hosting

1. The same in both hostings; out of process the indication is carried to the server as a
   level, and applied is published when the server reports the call returned.
   `ext-clap-param-indication.hosting#1`

## 5. Notices and counters

This extension raises no notice of its own and has no counter.

## 6. Differences from the code today

- Automation half, wired: a global automation mode is written through `set_automation`
  to every automatable parameter on an instance whose plugin implements the extension;
  the result is dropped. It is a mode for the instance, not a level per parameter, and is
  not a wanted record (`params` §11).
- Mapping half, bound and unused: the vtable entry is in the plugin handle and nothing
  calls it. **Missing** from the app.
- The plugin is asked for the extension by its stable id and its compatibility id.
