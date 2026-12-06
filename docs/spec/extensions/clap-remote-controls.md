# Extension `tutti.ext.clap.remote-controls`

Status: draft. Short name: `ext-clap-remote-controls`.
Format: CLAP only (`clap.remote-controls/2`, compatibility id
`clap.remote-controls.draft/2`; stable in CLAP 1.2.10, `ext/`). No other format gives a
structured page layout of eight controls for a hardware controller: VST3 units and AU
clumps group parameters but do not page them (`params` §8, row "groups"); VST2 has
categories. Promoted to a neutral chapter if a second format gives pages.

## 1. Model

```wit
record remote-page {
  section: string, id: u32, name: string,
  controls: list<option<param-id>>,       // exactly eight; none: an empty slot
  for-preset: bool,                       // true: specific to the current preset
}
// facet of a CLAP instance:
resource remote-controls {
  pages: func() -> list<remote-page>;           // the host's record; asks nothing
  suggested: func() -> option<u32>;             // the page the plugin last suggested
}
```

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-remote-controls.model#1`
2. The pages are the plugin's. They are organised by section: pages of one section are
   adjacent and keep the plugin's order. A page has up to eight controls, each naming a
   declared parameter (`fund.identity#3`). `ext-clap-remote-controls.model#2`
3. A slot that names no declared parameter reads as empty (none). The slot is never
   dropped, so the position of the others stays. `ext-clap-remote-controls.model#3`
4. A page's `id` is unique among the instance's pages; a page whose id repeats an earlier
   one is not kept and is counted in `ext-clap-remote-controls.invalid`.
   `ext-clap-remote-controls.model#4`
5. The app reads pages and uses them to map a controller. It never writes them; the
   values behind the controls are written with `params.set`.
   `ext-clap-remote-controls.model#5`
6. A `suggest_page` is a level: the page the user is editing in the plugin's editor. The
   latest wins. An id that names no page is not kept and is counted in
   `ext-clap-remote-controls.invalid`. `ext-clap-remote-controls.model#6`

## 2. Reading

```
tags: [host -> plugin, main & loaded]     (count, get)
      [plugin -> host, main]              (changed, suggest_page)
```

1. The host reads every page after the instance is loaded and after every `changed`, and
   after a full parameter rescan (`params.notice#1`, `all`), which can change which ids
   are declared. `ext-clap-remote-controls.read#1`
2. `changed` raises the notice `ext-clap-remote-controls.changed`, a coalesced level; the
   notice follows the re-read. `ext-clap-remote-controls.read#2`
3. `suggest_page` raises `ext-clap-remote-controls.page-suggested`, a coalesced level
   carrying the latest page id. `ext-clap-remote-controls.read#3`
4. A call made off `main` is counted in `fund.off-context-calls`; `changed` and
   `suggest_page` only record a request and are kept (`fund.context#9`).
   `ext-clap-remote-controls.read#4`
5. A `get` that answers false for an index below `count` (remote-controls.h: `get`
   "returns true on success") drops that page and is counted in
   `ext-clap-remote-controls.invalid`; the pages after it are read.
   `ext-clap-remote-controls.read#5`

## 3. Format obligations

The header holds no sentence that binds the host with must or should. Its statements are
descriptive: a page contains "up to 8 controls, which references parameters using
param_id", and pages are "organized by section". (remote-controls.h)
`ext-clap-remote-controls.header#1`

### Ambiguous or silent

1. *An unused slot.* The header gives a fixed array of eight ids and says "up to 8". It
   names no value for an unused slot. The host reads the invalid id (`UINT32_MAX`, the
   one `id.h` names) and any id the instance does not declare as an empty slot.
   (practice, not in the header) `ext-clap-remote-controls.amb#1`
2. *When pages are read.* `count` and `get` are `[main-thread]`; no stage is named. The
   host reads at the times of `read#1`. (practice, not in the header)
   `ext-clap-remote-controls.amb#2`
3. *Preset pages.* `is_for_preset` separates device pages from preset pages. The host
   re-reads after a preset load (`state.presets#2`), since a preset page can change.
   (practice, not in the header) `ext-clap-remote-controls.amb#3`

## 4. Hosting

1. The same in both hostings; out of process the pages are read in the server and cross
   the edge as a list. `ext-clap-remote-controls.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-clap-remote-controls.notice#1` | `ext-clap-remote-controls.changed` | the plugin said its pages changed, after the host re-read them | coalesced level |
| `ext-clap-remote-controls.notice#2` | `ext-clap-remote-controls.page-suggested` | the plugin suggested a page (`model#6`) | coalesced level |

| id | counter | counts |
|---|---|---|
| `ext-clap-remote-controls.counter#1` | `ext-clap-remote-controls.invalid` | repeated page ids, pages a `get` failed to give (`read#5`) and suggestions of an id that names no page |

## 6. Differences from the code today

- Absent. The extension is not queried and the host's `remote-controls` interface is not
  offered: a plugin asking for it is answered null (`services.absent#1`). **Missing**.
