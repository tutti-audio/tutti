# Extension `tutti.ext.clap.param-hovered`

Status: draft. Short name: `ext-clap-param-hovered`.
Format: CLAP only (`clap.param-hovered/1`; draft in CLAP 1.2.10, `ext/draft/`). No other
format tells the host which control the pointer is over: VST3's `IParameterFinder` is the
opposite direction (the host asks the plugin which parameter is at a point;
`appendix-b-unplaced.md`), AU and VST2 have none. Promoted to the Parameters chapter if a
second format reports a hover.

## 1. Model

```wit
// notice of the instance:
// ext-clap-param-hovered.hovered(option<param-id>)   // none: no parameter is hovered
```

1. There is no facet: the extension is a plugin-to-host report. The app reads the notice.
   `ext-clap-param-hovered.model#1`
2. The notice is a level, latest wins, coalesced: only one parameter is hovered at a time,
   and the value is the parameter, or none when none is hovered. The same value as last
   raised is not raised again. `ext-clap-param-hovered.model#2`
3. An id the instance does not declare is read as none and counted in
   `ext-clap-param-hovered.unknown`. `ext-clap-param-hovered.model#3`
4. When an instance leaves `active`, or is lost, or its editor closes, the host raises the
   notice with none (as `params.edit#5` ends gestures). (practice, not in the header)
   `ext-clap-param-hovered.model#4`

## 2. Delivery

```
tags: [plugin -> host, main]
```

1. A call made off `main` is counted in `fund.off-context-calls`; the report is a level and
   is kept (`fund.context#9`). `ext-clap-param-hovered.deliver#1`
2. The host raises the notice after it checks the id against the instance's declaration.
   `ext-clap-param-hovered.deliver#2`
3. A hover is a reading of the plugin's editor only: it changes no parameter and starts no
   gesture. `ext-clap-param-hovered.deliver#3`

## 3. Format obligations

1. The plugin reports the id of the last hovered UI control and whether it is currently
   hovered; the host reads the one argument as the id, with the invalid id for none.
   (param-hovered.h) `ext-clap-param-hovered.header#1`
2. `update` is called when the hovered parameter's id changes and when it goes from
   hovered to not hovered; only one parameter is hovered at a time. (param-hovered.h)
   `ext-clap-param-hovered.header#2`

### Ambiguous or silent

1. *"Last hovered" and "currently hovered".* The header's first sentence says the report
   holds the last hovered control and whether it is hovered, and the call carries only an
   id. The host takes the call as the whole report, so the notice is the id or none and
   the last hovered control, once the pointer left, is not kept.
   `ext-clap-param-hovered.amb#1`
2. *Editors.* The header does not tie a report to an open editor. A report with no editor
   open is kept as any other. `ext-clap-param-hovered.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the report is a notice from the server.
   `ext-clap-param-hovered.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-clap-param-hovered.notice#1` | `ext-clap-param-hovered.hovered` | the hovered parameter changed (`model#2`) | coalesced level |

| id | counter | counts |
|---|---|---|
| `ext-clap-param-hovered.counter#1` | `ext-clap-param-hovered.unknown` | reports of an id the instance does not declare |

## 6. Differences from the code today

- Absent. The host's interface is not offered; a plugin asking is answered null
  (`services.absent#1`). **Missing**.
