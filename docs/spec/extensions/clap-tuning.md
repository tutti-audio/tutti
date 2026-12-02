# Extension `tutti.ext.clap.tuning`

Status: draft. Short name: `ext-clap-tuning`.
Format: CLAP only (`clap.tuning/2`; draft in CLAP 1.2.10, `ext/draft/`). No other format
has a host-owned pool of tunings the plugin queries: VST3 and VST2 carry a tuning per
note (`notes` §5, "note on/off"; VST2's detune is **Missing**), and AU has none.
Promoted to the Notes chapter if a second format gives a plugin a tuning table.
Related statements: `notes.model#6`.

## 1. Model

```wit
record tuning-info { id: u32, name: string, dynamic: bool }   // dynamic: may vary with time
// the pool: the app's, a level (the list is replaced as one value); the values behind
// each entry (a tuning per key) are the app's tuning source and not modelled here
// facet of a CLAP instance:
resource tuning {
  set-pool: func(tunings: list<tuning-info>);          // wanted; the app's source of the pool
  assign: func(port: option<u16>, channel: option<midi-channel>, id: option<u32>);
  // none port or channel: global; none id: the invalid id (amb#5)
}
```

The tuning of a note itself stays per note in semitones (`notes.model#6`); this extension
adds a pool of named tunings a plugin may look up, and an assignment of one to a port and
channel.

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-tuning.model#1`
2. The source of the pool and of every assignment is the app. The pool is a level, latest
   wins; the host's table holds, for each tuning, a relative tuning per (channel, key) in
   semitones against equal temperament with A4 = 440 Hz, and whether a key sounds. A
   tuning the pool marks `dynamic` also holds its value at each frame of a block, from
   the app's tuning source; any other tuning holds one value for the whole block.
   `ext-clap-tuning.model#2`
3. An assignment is a level per (port, channel), latest wins, with wanted and applied
   (`fund.wanted#1`); its carrier is the timed event `clap_event_tuning` in the event
   space `clap.tuning/2`, sent at the head of the next block after it is set
   (`ext-clap-event-registry.model#5`). `ext-clap-tuning.model#3`
4. The relative tuning of an id the pool does not hold, or of the invalid id, is 0
   semitones, and `should-play` of such an id is true. `ext-clap-tuning.model#4`
5. A pool change raises `changed` toward the plugin (`deliver#1`); a tuning's values may
   vary with time only if the pool says `dynamic` for it. `ext-clap-tuning.model#5`
6. The extension is offered only if the host's event table holds the space `clap.tuning/2`;
   with the table empty it is **Missing** and the plugin's `get_extension` answer is null
   (`services.absent#1`). `ext-clap-tuning.model#6`

7. The extension is offered in both hostings. Out of process the table is published to the
   server as a snapshot, and the plugin reads `get_relative` and `should_play` from that
   snapshot there, on `audio`. (tuning.h: the calls are tagged `[audio-thread & in-process]`,
   "in-process" being inside the processing call: `sample_offset` counts from "the beginning of the current process block") `ext-clap-tuning.model#7`

## 2. Delivery

```
tags: [host -> plugin, main & loaded]              (changed)
      [host -> plugin, audio & processing]         (clap_event_tuning)
      [plugin -> host, audio & processing]         (get_relative, should_play)
      [plugin -> host, main]                       (get_tuning_count, get_info)
```

1. `changed` is called when a tuning is added to or removed from the pool, on `main`, once
   per change of the pool. `ext-clap-tuning.deliver#1`
2. `get_relative` and `should_play` read the host's table on the thread holding the claim,
   inside the processing call; they take no lock, allocate nothing and never wait
   (`fund.rt#1`). `get_relative` answers the table's value at the frame `sample_offset`
   from the beginning of the current block; a tuning that is not `dynamic` answers the
   same value at every offset. The plugin may query at a rate for low frequency
   modulation. `ext-clap-tuning.deliver#2`
3. `get_tuning_count` and `get_info` answer from the pool at the call, on `main`. A call
   off `main` is counted in `fund.off-context-calls` and answers 0 and false.
   `ext-clap-tuning.deliver#3`
4. A call of either on `audio` outside a processing call is not run: it answers as for an
   unknown id (0 semitones; `should_play` true) and is counted in
   `fund.off-context-calls`. (practice, not in the header; the header tags the calls
   `[audio-thread & in-process]`) `ext-clap-tuning.deliver#4`

## 3. Format obligations

1. The relative tuning is in semitones against equal temperament with A4 = 440 Hz.
   (tuning.h) `ext-clap-tuning.header#1`
2. A `tuning_id` that is not found, or the invalid id, gets a sensible value gracefully.
   (tuning.h) `ext-clap-tuning.header#2`
3. `should_play` is checked before `get_relative` by the plugin; it answers whether the
   note should be played. (tuning.h) `ext-clap-tuning.header#3`
4. `clap_event_tuning` is sent in the event space the registry gives for `clap.tuning/2`,
   with port -1 and channel -1 meaning global. (tuning.h)
   `ext-clap-tuning.header#4`
5. `changed` is called when a tuning is added or removed. (tuning.h)
   `ext-clap-tuning.header#5`
6. `is_dynamic` tells that a tuning's values may vary with time. (tuning.h)
   `ext-clap-tuning.header#6`

### Ambiguous or silent

1. *"Sensible value".* The header names none. The host answers 0 semitones and true for
   an unknown id (`model#4`). (practice, not in the header) `ext-clap-tuning.amb#1`
2. *Interaction with a note's own tuning.* The header does not say how a tuning from the
   pool combines with a note's tuning expression (`notes.model#6`). The host sends both
   unchanged and combines nothing; the plugin adds them. `ext-clap-tuning.amb#2`
3. *Spelling.* The event's field is `tunning_id` and the info's `tuning_id`; the host uses
   the one `clap_event_tuning` declares. `ext-clap-tuning.amb#3`
4. *Time of an assignment.* The header does not say at what frame an assignment takes
   effect; it takes effect at the block's first frame (`model#3`). (practice, not in the
   header) `ext-clap-tuning.amb#4`
5. *No tuning id.* The header names no meaning for a missing id of an assignment. The
   host's `assign` with no id sends `CLAP_INVALID_ID`, which the header answers with a
   sensible value (`model#4`); the plugin then uses its own tuning. (practice, not in the
   header) `ext-clap-tuning.amb#5`

## 4. Hosting

Out of process the table is a published snapshot (`model#7`); every other rule is the
same in both hostings.
`ext-clap-tuning.hosting#1`

## 5. Notices and counters

This extension raises no notice and has no counter of its own.

## 6. Differences from the code today

- Absent. The extension is not offered (`services.absent#1`); the event registry holds no
  space for it. The app has no pool. **Missing**.
