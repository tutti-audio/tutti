# Extension `tutti.ext.clap.triggers`

Status: draft. Short name: `ext-clap-triggers`.
Format: CLAP only (`clap.triggers/1`; draft in CLAP 1.2.10, `ext/draft/`). No other format
has a parameter-like control that is an instant and not a value: VST3 and AU have a
parameter (a toggle) for it, VST2 too (`params` §8). Promoted to the Parameters chapter if
a second format declares triggers.

## 1. Model

```wit
flags trigger-scopes { note-id, key, channel, port }
record trigger-info {
  id: u32, scopes: trigger-scopes, name: string, module: string,   // '/' separates a tree
}
record trigger-scope { note-id: option<note-id>, port: option<u16>,
                       channel: option<midi-channel>, key: option<u7> }
// facet of a CLAP instance:
resource triggers {
  list: func() -> list<trigger-info>;                   // the host's record; asks nothing
  fire: func(id: u32, scope: trigger-scope) -> result<_, trigger-error>;
  cleared: func() -> option<trigger-clear>;             // plugin's request, in order
}
record trigger-clear { id: u32, all: bool, automations: bool }
```

`trigger-error` is a variant over `fund.error#4`-`#7` (refused: undeclared trigger, a
scope part the flags do not allow, lost).

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-triggers.model#1`
2. A trigger has a stable id the plugin declares, a name, a module path and the scopes it
   can be fired at, as a parameter has (`ext-clap-per-note-params`). It has no value, no
   base, no wanted and no applied. `ext-clap-triggers.model#2`
3. A fire is a command: one event per call, never merged and never a level, so two fires
   are two events. `ext-clap-triggers.model#3`
4. The source of a fire is the app. A fire is a timed event in the instance's event input,
   ordered with its notes (`notes.deliver#1`). `ext-clap-triggers.model#4`
5. A scope names only parts the trigger's flags allow; another is refused by name at the
   call. A scope with every part wild fires the trigger globally.
   `ext-clap-triggers.model#5`
6. A trigger's event travels in the event space `clap.triggers/1`, queried through
   `ext-clap-event-registry`; while the host's table holds no such space the extension is
   **Missing** and not offered. `ext-clap-triggers.model#6`

## 2. Delivery

```
tags: [host -> plugin, main & loaded]            (count, get_info)
      [host -> plugin, audio & processing]       (the trigger event)
      [plugin -> host, main]                     (rescan, clear)
```

1. A fire is delivered in frame order with the block's events; past the capacity fixed at
   load it is refused and counted in `ext-clap-triggers.dropped`.
   `ext-clap-triggers.deliver#1`
2. The host reads the list at load and after every rescan. A rescan with `INFO` re-reads
   names and modules and keeps the ids; a rescan with `ALL` re-reads everything and ends
   the epoch for the list. `ext-clap-triggers.deliver#2`
3. A `clear` becomes a request to the app, in order: the app removes its own references to
   the trigger (`all`) or its automations of it (`automations`). It is the same
   mechanism as `params.cleared` and a distinct notice, `ext-clap-triggers.cleared`.
   `ext-clap-triggers.deliver#3`
4. A call made off `main` is counted in `fund.off-context-calls`; `rescan` and `clear`
   only record a request and are kept (`fund.context#9`). `ext-clap-triggers.deliver#4`

## 3. Format obligations

1. A trigger info is stable: its id never changes. (triggers.h)
   `ext-clap-triggers.header#1`
2. A trigger's cookie is "in analogy to clap_param_info.cookie" (triggers.h), whose rule
   is params.h's: the host gives it back as issued or null, and the plugin handles a null
   one. (triggers.h, params.h) `ext-clap-triggers.header#2`
3. A rescan with `ALL` is only valid while the plugin is deactivated; for an active plugin
   the plugin requests a restart and delays the change (`ext-clap-triggers.amb#1`).
   (triggers.h) `ext-clap-triggers.header#3`
4. Added or removed triggers, or a changed per-note, per-key, per-channel or per-port
   flag or cookie, need a rescan with `ALL`. (triggers.h) `ext-clap-triggers.header#4`
5. While the extension is draft, its events use the event registry and their own space.
   (triggers.h) `ext-clap-triggers.header#5`

### Ambiguous or silent

1. *`ALL` while active.* The header says what the plugin must do and not what the host does
   when it does not. The host does not carry out the rescan, counts it in
   `ext-clap-triggers.rescan-refused` and treats it as a restart request
   (`life.restart#1`). (practice, not in the header) `ext-clap-triggers.amb#1`
2. *Cookie.* The host hands out no cookie: a fire's cookie is null.
   (practice, not in the header) `ext-clap-triggers.amb#2`

## 4. Hosting

1. The same in both hostings; a fire crosses the process edge in order with the notes.
   `ext-clap-triggers.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-clap-triggers.notice#1` | `ext-clap-triggers.cleared` | the plugin asked to clear references or automations of a trigger | ordered |

| id | counter | counts |
|---|---|---|
| `ext-clap-triggers.counter#1` | `ext-clap-triggers.dropped` | fires refused at a full capacity |
| `ext-clap-triggers.counter#2` | `ext-clap-triggers.rescan-refused` | `ALL` rescans made while active |

## 6. Differences from the code today

- Absent. The extension is not queried; the registry holds no space for it
  (`ext-clap-event-registry`). **Missing**.
