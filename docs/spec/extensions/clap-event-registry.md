# Extension `tutti.ext.clap.event-registry`

Status: draft. Short name:
`ext-clap-event-registry`.
Format: CLAP only (`clap.event-registry`; stable in CLAP 1.2.10, `ext/`). No other
format has event namespaces: VST3, AU and VST2 events are a closed set (`notes` §5).
Promoted to a neutral chapter if a second format lets a plugin define event kinds.

## 1. Model

There is no app surface. The registry is a table the host owns: a space name maps to a
space id, and the id travels in the header of every event of that space.

```wit
// the host's record, fixed for the life of the host
record event-space { name: string, id: u16 }       // id 0 is CLAP's core events
```

1. The host's table holds a space only if the host handles its events. A space the host
   does not handle is unknown. `ext-clap-event-registry.model#1`
2. A query for a known name answers true and the space's id; a query for an unknown name
   answers false and writes `UINT16_MAX` as the id. `ext-clap-event-registry.model#2`
3. Id 0 is CLAP's core space, reserved; the name of the core space is never answered with
   another id. `ext-clap-event-registry.model#3`
4. An id is stable for the life of the host: a second query of one name returns the same
   id, and two names never share an id. `ext-clap-event-registry.model#4`
5. The host sends an instance events of a space only after that instance queried it and
   got true; an event of a space the host does not know is never sent.
   `ext-clap-event-registry.model#5`
6. A plugin's output event with a space id the host does not know is not interpreted: it
   is dropped and counted in `ext-clap-event-registry.unknown-space`, never read as a core
   event of the same type number. `ext-clap-event-registry.model#6`

7. A space is keyed by the exact string the header of the extension that uses it queries,
   version included: `clap.tuning/2` (`ext-clap-tuning`, tuning.h) and `clap.triggers/1`
   (`ext-clap-triggers`, triggers.h). A query for the name without its version is a query
   for an unknown name. A space joins the table when the extension that uses it is
   implemented. `ext-clap-event-registry.model#7`

## 2. Operations

```
tags: [plugin -> host, main]       (query; CLAP: [main-thread])
```

1. The answer is read from the table at the call, on `main`; it never waits.
   `ext-clap-event-registry.query#1`
2. A query made off `main` is not run: it is counted in `fund.off-context-calls` and
   answers false with `UINT16_MAX` (`fund.context#9`). `ext-clap-event-registry.query#2`

## 3. Format obligations

1. Space id 0 is reserved for CLAP's core events (`CLAP_CORE_EVENT_SPACE_ID`).
   (event-registry.h, events.h) `ext-clap-event-registry.header#1`
2. A query for a space name the host does not know returns false and sets `*space_id` to
   `UINT16_MAX` (`model#2`). (event-registry.h) `ext-clap-event-registry.header#2`
3. Every event starts with a header holding its size, its time, its space id and its type;
   an event is copied by its `size` bytes. (events.h) `ext-clap-event-registry.header#3`

### Ambiguous or silent

1. *Which names the host knows.* The header gives the call and no names. The table is the
   spaces of `model#7`; with none implemented, every name is unknown and a
   plugin falls back to what it does without the space. `ext-clap-event-registry.amb#1`
2. *Id values.* The header fixes only 0 and `UINT16_MAX`. Ids are assigned from 1 in the
   order the spaces join the table, so the same host version answers the same ids.
   (practice, not in the header) `ext-clap-event-registry.amb#2`

## 4. Hosting

1. The table is the same in both hostings; out of process the server answers from its own
   copy of the host's table. `ext-clap-event-registry.hosting#1`

## 5. Notices and counters

This extension raises no notice. An off-context query is counted in
`fund.off-context-calls`.

| id | counter | counts |
|---|---|---|
| `ext-clap-event-registry.counter#1` | `ext-clap-event-registry.unknown-space` | plugin output events of a space the host does not know (`model#6`) |

## 6. Differences from the code today

- Offered and wired, with an empty table: every query answers false and writes
  `UINT16_MAX` (`amb#1`). The extension is **Missing** as a registry until a space exists.
- An output event of an unknown space is dropped and counted with the malformed events, not
  in a counter of its own (`model#6` differs).
