# Extension `tutti.ext.vst3.note-text`

Status: draft. Short name: `ext-vst3-note-text`. Format: VST3 (`NoteExpressionTextEvent`,
`NoteExpressionIntValueEvent`; ivstnoteexpression.h, ivstevents.h). CLAP and AU carry no
per-note text; UMP per-note messages (`notes.model#3`) carry values, not text, and the
mapping tables of `notes` give no other format a per-note text or a per-note integer. Promoted
to `notes` if a second format gains a per-note text.

## 1. Model

```wit
enum text-kind { text, phoneme }              // kTextTypeID, kPhonemeTypeID
record note-text    { note: note-address, kind: text-kind, text: string }
record note-integer { note: note-address, type: u32, value: u64 }  // a stepped dimension
// the facet is a source of timed events: vst3-note-text: func() -> result<note-text-source, absent>
```

1. A note text is a short annotation of one sounding note (a lyric, a phoneme); a note
   integer is the value of a stepped dimension of one sounding note, in the plugin's own
   numbering, not normalised. (ivstnoteexpression.h) `ext-vst3-note-text.model#1`
2. Each is a timed event in an instance's event input, ordered with its notes
   (`notes.deliver#1`), never a level. It has one source, the app, and is a host event
   beside UMP (`notes.model#4`). `ext-vst3-note-text.model#2`
3. The note is named by its address; the host sends the id it minted for that note
   (`notes.model#5`). `ext-vst3-note-text.model#3`
4. The facet is offered for every VST3 instance with an event input bus; a plugin that does
   not list the type (`ext-vst3-note-expression-types.model#1`) is not sent it
   (`amb#1`). `ext-vst3-note-text.model#4`

## 2. Delivery

```
tags: [host -> plugin, audio & processing]
```
1. A text is sent as a `NoteExpressionTextEvent` with the type id of its kind, the note id,
   the length in characters without the terminator and the text in UTF-16, null terminated.
   (ivstnoteexpression.h) `ext-vst3-note-text.deliver#1`
2. An integer is sent as a `NoteExpressionIntValueEvent` with the type id, the note id and
   the value. (ivstnoteexpression.h) `ext-vst3-note-text.deliver#2`
3. An event for a note with no sounding note-on is not sent and is counted in
   `ext-vst3-note-text.no-note`. `ext-vst3-note-text.deliver#3`
4. At most the block's capacity of texts and of integers are sent in a block; the rest are
   counted in `ext-vst3-note-text.dropped`. A text past its room is cut at a character
   boundary and counted in `ext-vst3-note-text.text-cut`. `ext-vst3-note-text.deliver#4`
5. At a block split (`transport.deliver#4`) offsets are relative to the piece, and a text
   stays with its piece. `ext-vst3-note-text.deliver#5`

## 3. Format obligations

1. A note expression event for a note id can only occur after the note-on of that id, and
   the event list is sorted. (ivstnoteexpression.h) `ext-vst3-note-text.vst3#1`
2. The text's length is the count of characters between its start and the terminator, the
   terminator not counted. (ivstnoteexpression.h) `ext-vst3-note-text.vst3#2`
3. Retired: moved to `amb#3` (the rule is the host's practice). `ext-vst3-note-text.vst3#3`

*Ambiguous or silent.*
1. Whether an event of a type the plugin did not list is sent: the header says nothing. The
   host sends only a type the plugin lists; none listed, none sent. (practice, not in the
   header) `ext-vst3-note-text.amb#1`
2. The phoneme type: the enumerator is `kPhonemeTypeID` with a "TODO" and the text event's
   comment names `kPhoneticTypeID`, which the header does not define. The host sends the
   id of `kPhonemeTypeID` for `phoneme`. (practice, not in the header)
   `ext-vst3-note-text.amb#2`
3. How long a text is valid: the header says nothing. The text is valid for the process
   call only; the plugin copies what it keeps. (practice, not in the header)
   `ext-vst3-note-text.amb#3`

## 4. Hosting

1. The same in both hostings; the events cross the process edge with the block's other
   events and are rebuilt there. `ext-vst3-note-text.hosting#1`

## 5. Counters and notices

This extension raises no notice.

| id | counter | counts |
|---|---|---|
| `ext-vst3-note-text.counter#1` | `ext-vst3-note-text.no-note` | events for a note with no sounding note-on (`deliver#3`) |
| `ext-vst3-note-text.counter#2` | `ext-vst3-note-text.dropped` | events past the block's capacity (`deliver#4`) |
| `ext-vst3-note-text.counter#3` | `ext-vst3-note-text.text-cut` | texts cut to their room (`deliver#4`) |
| `ext-vst3-note-text.counter#4` | `ext-vst3-note-text.unlisted` | events of a type the plugin does not list (`amb#1`) |

## 6. Differences from the code today

- Wired below the graph: the format crate builds both events, the format host and the IPC
  carry `Changes<NoteExpressionTextValue>` and `NoteExpressionIntValue`, capacity 4 a block (shared
  with chords and scales).
- No source above the format host: the node fills the context with chords and scales only,
  so no text or integer is ever sent. No `no-note`, `text-cut` or `unlisted` counter.
