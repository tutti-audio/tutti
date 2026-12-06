# Extension `tutti.ext.clap.per-note-params`

Status: draft. Short name: `ext-clap-per-note-params`.
Format: CLAP only (the per-note flags of `clap.params` and the note address of
`CLAP_EVENT_PARAM_VALUE` and `CLAP_EVENT_PARAM_MOD`; stable in CLAP 1.2.10, `ext/`).
No other format aims a parameter value at one voice: VST3's per-note values are note
expressions (`notes`), AU and VST2 parameters are global (`params` §8). Promoted to a
neutral chapter if a second format scopes a parameter to a note.
Related statements: `params.edit#7`, `params.deliver#2`.

## 1. Model

```wit
flags param-scopes { note-id, key, channel, port }       // one bit per kind of target
record param-scope-flags { automatable: param-scopes, modulatable: param-scopes }
record note-scope {                                       // none: the wildcard of that part
  note-id: option<note-id>, port: option<u16>, channel: option<midi-channel>, key: option<u7>,
}
record scoped-value { id: param-id, scope: note-scope, value: normalized }
record scoped-offset { id: param-id, scope: note-scope, offset: f64 }
variant scoped-event { value(scoped-value), offset(scoped-offset) }

// facet of a CLAP instance:
resource per-note-params {
  scopes: func(id: param-id) -> option<param-scope-flags>;
  next: func() -> option<scoped-event>;       // what the plugin reported, in order
  changed: func() -> future<_>;               // ready when an event is waiting
}
```

1. The facet exists for a CLAP instance with any parameter that has a per-note flag; for
   any other format it is absent as `not-expressible`.
   `ext-clap-per-note-params.model#1`
2. A parameter's scopes are read from its flags with the declaration (`params.model#3`: a
   flag the plugin does not set is `no` here, the format reports it). A change of a
   scope flag is a full rescan (`params.notice#1`, `all`). `ext-clap-per-note-params.model#2`
3. A scope is the plugin's note address: the note id, port, channel and key, each a value
   or a wildcard. A wildcard matches a voice with any value in that part. A scope with
   every part wild is the global parameter and is not a scoped value.
   `ext-clap-per-note-params.model#3`
4. A scoped value is never a parameter's base: it is not recorded as wanted or applied
   and is not read by `params.read` (`params.edit#7`). A scoped offset is not the
   parameter's offset (`params.model#2`). `ext-clap-per-note-params.model#4`
5. A scoped value or offset is a command aimed at a voice, carried in order with the
   notes (`notes.deliver#1`), never merged: two values for two voices of one parameter
   are two events. `ext-clap-per-note-params.model#5`
6. A polyphonic offset the host sends already includes the monophonic offset. Of a
   global and a polyphonic value or offset for one voice at one time, the voice uses the
   polyphonic one alone. `ext-clap-per-note-params.model#6`
7. A scoped event names only parts the parameter's flags allow: a part the flags do not
   allow is refused by name at the call, never sent. `ext-clap-per-note-params.model#7`

8. The app writes a scoped value or offset as a timed event of the instance's event input,
   a `scoped-event` ordered with the instance's notes (`notes.deliver#1`; as harmony is,
   `ext-vst3-harmony.model#2`; see `notes.model#7`); it is never a level and is not
   recorded as wanted or applied (`model#4`). `ext-clap-per-note-params.model#8`

## 2. Delivery

```
tags: [host -> plugin, audio & processing]     (the app's scoped events, `model#8`)
      [plugin -> host, audio & processing]     (the plugin's scoped events)
      [host -> plugin, main & loaded]          (a flush, `deliver#5`)
      [host -> plugin, audio & active & !processing]   (a flush, `deliver#5`)
      [plugin -> host, main & loaded]          (scoped events a flush returns)
      [plugin -> host, audio & active & !processing]
```

1. Scoped events are in frame order with the block's other events (`notes.deliver#1`).
   `ext-clap-per-note-params.deliver#1`
2. A scoped event of the plugin's output is reported to the app as a `scoped-event`, in
   order. Past the capacity fixed at load it is refused and counted in
   `ext-clap-per-note-params.dropped`. `ext-clap-per-note-params.deliver#2`
3. A plugin's scoped event naming a note id no live note holds is counted in
   `notes.unknown-note-out` and not reported (`notes.output#2`).
   `ext-clap-per-note-params.deliver#3`
4. A parameter cookie in an event is given as issued or null (`params.clap#1`).
   `ext-clap-per-note-params.deliver#4`
5. A flush of the plugin's parameters (`params.deliver#6`) carries scoped events as a
   block does, in order, and returns the plugin's scoped events to the app as
   `deliver#2` says; a flush has no frame offsets (`ext-clap-flush-events.model#3`), so
   every event of it is at time 0. (params.h: `flush` is `[active ? audio-thread :
   main-thread]`) `ext-clap-per-note-params.deliver#5`

## 3. Format obligations

1. Note, voice and modulation addresses are the tuple (port, channel, key, note id); a
   value is `>= 0` where specified and `-1` as a wildcard. (events.h)
   `ext-clap-per-note-params.header#1`
2. A host that has no note ids sends -1 as the note id. (events.h)
   `ext-clap-per-note-params.header#2`
3. A polyphonic modulation amount already includes the monophonic signal. (events.h)
   `ext-clap-per-note-params.header#3`
4. A change of a per-note, per-key, per-channel or per-port flag, or of the modulatable
   flag, is signalled by the plugin with a full rescan; the host re-reads everything.
   (params.h) `ext-clap-per-note-params.header#4`
5. In case of a concurrent global value or modulation versus a polyphonic one, the voice
   uses only the polyphonic one. (events.h) `ext-clap-per-note-params.header#5`

### Ambiguous or silent

1. *Which flag allows which event.* The header gives eight flags and a four-part address
   and does not say that a part without its flag is refused. The host sends a part only
   where the matching flag is set (`model#7`). (practice, not in the header)
   `ext-clap-per-note-params.amb#1`
2. *Value or modulation.* The automatable flags cover values, the modulatable flags cover
   offsets: the host sends `PARAM_VALUE` only for an automatable scope and `PARAM_MOD`
   only for a modulatable one. (practice, not in the header)
   `ext-clap-per-note-params.amb#2`

## 4. Hosting

1. The same in both hostings: scoped events cross the process edge in order with the
   notes. `ext-clap-per-note-params.hosting#1`

## 5. Notices and counters

This extension raises no notice; `changed` is a wake, not a notice.

| id | counter | counts |
|---|---|---|
| `ext-clap-per-note-params.counter#1` | `ext-clap-per-note-params.dropped` | plugin scoped events refused at a full capacity (`deliver#2`) |

## 6. Differences from the code today

- The eight flags are read into four neutral bits (`PER_NOTE_ID`, `PER_KEY`,
  `PER_CHANNEL`, `PER_PORT`): automatable and modulatable are not told apart. The events
  the host builds have wildcard parts and a null cookie: no write carries a note address.
  A plugin's output `PARAM_VALUE` with a note address is not kept apart from the global
  one: it is merged by id and reaches the app as the parameter's value (`model#4`,
  `model#5`). The facet and the scoped path are **Missing**.
