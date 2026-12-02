# Extension `tutti.ext.clap.octave-number`

Status: draft. Short name:
`ext-clap-octave-number`.
Format: CLAP only (`clap.octave-number/1`; draft in CLAP 1.2.10, `ext/draft/`). No other
format has a host-told octave convention for note names: the Notes mapping table names
none (`notes` §5, row "note names"). Promoted to the Notes chapter if a second format
tells a plugin how note 60 is named.

## 1. Model

```wit
// the value: the octave number the app's displays give MIDI note 60 ("middle C")
type note60-octave = s8
// facet of a CLAP instance:
resource octave-number {
  set: func(octave: option<note60-octave>);     // none: the app states no convention
  get: func() -> option<note60-octave>;         // wanted, else applied
}
```

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-octave-number.model#1`
2. The source is the app. The value is a level, latest wins, with wanted and applied
   (`fund.wanted#1`). With no value the host sends nothing: it never invents a
   convention. `ext-clap-octave-number.model#2`
3. The value is the app's display convention only: it changes no note number, no event
   and no tuning (`notes.model#6`). `ext-clap-octave-number.model#3`
4. Any `s8` value is taken: the header limits none. `ext-clap-octave-number.model#4`
5. The value is not part of the plugin's state: a new instance starts without it and the
   host replays the wanted value after the instance is created.
   `ext-clap-octave-number.model#5`

## 2. Delivery

```
tags: [host -> plugin, main & loaded]
```

1. The call is made on `main`, in `loaded` and in `active` alike, after the app sets a
   value and after an instance is created with one wanted. Applied is published after the
   call returns (`fund.wanted#3`); the plugin cannot refuse it.
   `ext-clap-octave-number.deliver#1`
2. A write made off `main` is held and sent at the next main pump (`fund.context#6`).
   `ext-clap-octave-number.deliver#2`
3. A set to none stops further sends; it does not undo what the plugin has taken, since
   the header gives no clear. `ext-clap-octave-number.deliver#3`

## 3. Format obligations

1. A call with octave `n` states that the consistent name of note 60 is "C`n`" and of
   note 72 "C`n+1`", where the plugin shows CDEFGAB names across a 12 note display.
   (octave-number.h) `ext-clap-octave-number.header#1`

### Ambiguous or silent

1. *Whose names.* The header gives no rule for a plugin that shows other names, for
   example the names a plugin supplies with `note-name`. The value applies to the plugin's
   own CDEFGAB display only; names the plugin supplies (`notes.names#1`) are its own.
   `ext-clap-octave-number.amb#1`
2. *When.* The header names no stage. The host sends the value as `deliver#1` says.
   (practice, not in the header) `ext-clap-octave-number.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the value is carried to the server as a
   level. `ext-clap-octave-number.hosting#1`

## 5. Notices and counters

This extension raises no notice and has no counter.

## 6. Differences from the code today

- Absent. The extension is not queried and the app has no value to give. **Missing**.
