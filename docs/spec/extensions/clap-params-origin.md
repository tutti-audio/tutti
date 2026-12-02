# Extension `tutti.ext.clap.params-origin`

Status: draft. Short name: `ext-clap-params-origin`.
Format: CLAP only (`clap.params-origin/1`; draft in CLAP 1.2.10, `ext/draft/`). No other
format gives a parameter an origin for drawing: VST3's `defaultNormalizedValue` is a
default, not a drawing origin (`params.model`, `default`), and AU and VST2 have none.
Promoted to the Parameters chapter if a second format gives one.

## 1. Model

```wit
// facet of a CLAP instance:
resource params-origin {
  origin: func(id: param-id) -> option<normalized>;   // the host's record; none: no origin
}
```

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-params-origin.model#1`
2. The origin is the plugin's, a reading and never a level. It is the value a control's
   bar is drawn from: a cutoff filter's minimum, a high pass's maximum, a bipolar
   parameter's centre; a crossfade has none. `ext-clap-params-origin.model#2`
3. The plugin gives the origin as a plain value; the host converts it to a normalized
   value with the declared range, as `params.model#1` does for every plain value. A
   stepped parameter's origin is an integer value. `ext-clap-params-origin.model#3`
4. An origin outside the parameter's range, or not an integer for a stepped parameter, is
   not kept: the parameter has no origin and `ext-clap-params-origin.invalid` counts it.
   (practice, not in the header; the header states the constraints on the plugin's value,
   `header#4`) `ext-clap-params-origin.model#4`
5. The host never asks for the origin of an enumerated parameter: it reads none for it
   (`header#1`). `ext-clap-params-origin.model#5`
6. The app's read asks the plugin nothing: it answers the host's record.
   `ext-clap-params-origin.model#6`

## 2. Reading

```
tags: [host -> plugin, main & loaded]      (get)
      [plugin -> host, main]               (changed)
```

1. The host reads every origin after the parameters are listed, after every `changed`, and
   after a full parameter rescan (`params.notice#1`, `all`), which makes the previous
   origins invalid. `ext-clap-params-origin.read#1`
2. `changed` raises the notice `ext-clap-params-origin.changed`, a coalesced level, after
   the host re-read. `ext-clap-params-origin.read#2`
3. A `changed` called after a full rescan is not needed and is harmless.
   `ext-clap-params-origin.read#3`
4. A call made off `main` is counted in `fund.off-context-calls`; `changed` only records a
   request and is kept (`fund.context#9`). `ext-clap-params-origin.read#4`

## 3. Format obligations

1. The host does not call `get` for a parameter with the enumerated flag set. (params-origin.h)
   `ext-clap-params-origin.header#1`
2. After a rescan of everything, all previously read origins are invalid. (params-origin.h)
   `ext-clap-params-origin.header#2`
3. `get` returns false when the parameter has no origin. (params-origin.h)
   `ext-clap-params-origin.header#3`
4. An origin is within the parameter's minimum and maximum, and an integer when the
   parameter is stepped (checked by `model#4`). (params-origin.h)
   `ext-clap-params-origin.header#4`

### Ambiguous or silent

1. *Stage.* The header gives `[main-thread]` and no stage. The host reads in `loaded` and
   in `active`. (practice, not in the header) `ext-clap-params-origin.amb#1`
2. *An origin of a hidden or read-only parameter.* The header says nothing; it is read and
   kept as any other. `ext-clap-params-origin.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the origins are read in the server and cross
   the edge as a list. `ext-clap-params-origin.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-clap-params-origin.notice#1` | `ext-clap-params-origin.changed` | the plugin said its origins changed, after the host re-read them | coalesced level |

| id | counter | counts |
|---|---|---|
| `ext-clap-params-origin.counter#1` | `ext-clap-params-origin.invalid` | origins outside the range or not integral for a stepped parameter |

## 6. Differences from the code today

- Absent. The extension is not queried. **Missing**.
