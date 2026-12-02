# Extension `tutti.ext.vst3.note-expression-types`

Status: draft. Short name: `ext-vst3-note-expression-types`. Format: VST3
(`INoteExpressionController`, `NoteExpressionTypeInfo`; ivstnoteexpression.h). CLAP has a
fixed set of note expressions the plugin cannot extend (the row says N/A); AU and VST2 have
no list. Promoted to `notes` if a second format lets a plugin declare its own per-note
dimensions. (Key switches, the other half of ivstnoteexpression.h, are the facet
`note-names`, `notes.names#1`.)

## 1. Model

```wit
record expression-type {
  id: u32, title: string, short-title: string, units: string,
  group: option<group-id>,                  // unitId; -1 is none
  default: normalized, minimum: normalized, maximum: normalized,
  steps: steps,                             // 0 continuous, 1 toggle, n discrete
  bipolar: bool, one-shot: bool, absolute: bool,
  associated: option<param-id>,             // kAssociatedParameterIDValid
}
record note-expression { note: note-address, type: u32, value: normalized }
  // a host event of the instance's event input, with the facet (read#3)
// on a VST3 instance whose controller answers INoteExpressionController:
//   vst3-note-expression-types: func() -> result<expression-types, absent>
resource expression-types {
  list: func(group: u8, channel: midi-channel) -> list<expression-type>;
  to-text: func(group: u8, channel: midi-channel, id: u32, value: normalized)
             -> future<result<string, ask-error>>;
  parse:   func(group: u8, channel: midi-channel, id: u32, text: string)
             -> future<result<normalized, ask-error>>;
}
```

1. The facet is offered when the controller answers the interface (authoritative
   `queryInterface`, learned at load); otherwise absent as `declined`; other formats
   `not-expressible`. `ext-vst3-note-expression-types.model#1`
2. A list is per event bus (a Group, `ports.model#4`) and MIDI channel. Within one list a
   type id occurs once. (ivstnoteexpression.h) `ext-vst3-note-expression-types.model#2`
3. The predefined ids are volume, pan, tuning, vibrato, expression, brightness, text and
   phoneme; ids from 100000 to 200000 are the plugin's own. A predefined id has its fixed
   range and curve (`notes.vst3#5`, `#6`). (ivstnoteexpression.h)
   `ext-vst3-note-expression-types.model#3`
4. A list is a reading the plugin gives, read at load and after every activation, and read
   again after `kNoteExpressionChanged` (`life.vst3#8`, which also raises
   `notes.names-changed`); the host invalidates every cached list then and raises
   `ext-vst3-note-expression-types.changed`. `ext-vst3-note-expression-types.model#4`
5. A value is normalised, absolute, 0 to 1 (ivstnoteexpression.h); `bipolar` says it is
   centred, `one-shot` that it occurs only once for its note, at the start of the note-on,
   `absolute` that it changes the sound absolutely and not as an offset.
   `ext-vst3-note-expression-types.model#5`

## 2. Operations

```
tags: [app -> host, main]          // list, to-text, parse
```
1. `list` answers from the host's record and asks the plugin nothing
   (`ext-vst3-note-expression-types.model#4`). `ext-vst3-note-expression-types.read#1`
2. `to-text` and `parse` ask the plugin (`getNoteExpressionStringByValue`,
   `getNoteExpressionValueByString`) on `main` while the instance is connected; each is an
   answer filled later, pure, and releasing it changes nothing (`params.text#1`, `#3`).
   (ivstnoteexpression.h) `ext-vst3-note-expression-types.read#2`
3. A plugin's own type is reached from the app as a timed host event
   `note-expression { note, type, value }` beside UMP, ordered with the notes
   (`notes.deliver#1`), as `ext-vst3-note-text.model#2`; the event exists only for an
   instance that has this facet (`notes.model#7`). `ext-vst3-note-expression-types.read#3`

## 3. Format obligations

1. A note expression event is sent only for a note that is sounding (`notes.vst3#4`):
   "noteId can only occur after a NoteOnEvent". (ivstnoteexpression.h)
   `ext-vst3-note-expression-types.vst3#1`

*Ambiguous or silent.*
1. Whether the host may send a type the plugin did not list: the header says only that a
   type id occurs once per channel of an event bus in the list, and names no rule for a
   type the list lacks. The host sends the predefined types a UMP packet maps to, listed
   or not, and every listed custom type; an unlisted custom type is not sent and is counted in
   `ext-vst3-note-expression-types.unlisted`. (practice, not in the header)
   `ext-vst3-note-expression-types.amb#1`

## 4. Hosting

1. The same in both hostings; the list crosses as a reading and the questions as answers
   (`fund.wait#3`). `ext-vst3-note-expression-types.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-vst3-note-expression-types.notice#1` | `ext-vst3-note-expression-types.changed` | the host re-read the lists after `kNoteExpressionChanged` | coalesced level |

| id | counter | counts |
|---|---|---|
| `ext-vst3-note-expression-types.counter#1` | `ext-vst3-note-expression-types.unlisted` | per-note values for a custom type the plugin does not list (`amb#1`) |

## 6. Differences from the code today

- Bound, unused above the format host: the format crate reads the count and info
  (`note_expression_count`, `note_expression_info`), the format host exposes them, and the
  conformance suite checks them; `to-text` and `parse` are not bound. No app surface.
- `kNoteExpressionChanged` raises `Request::NoteExpressionChanged`, which both consumers
  drop (the plugin node's instance and the server's served instance): the list is never
  re-read. No counter.
