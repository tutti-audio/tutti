# Extension `tutti.ext.clap.voice-info`

Status: draft. Short name: `ext-clap-voice-info`.
Format: CLAP only (`clap.voice-info`; stable in CLAP 1.2.10, `ext/`). No other format
reports a plugin's voice count or whether it takes overlapping notes: VST3 has no flag
(the host ends the sounding note first, `notes` §5), AU and VST2 say nothing. Promoted to
a neutral chapter if a second format reports voices.
Related statements: `notes.deliver#9`.

## 1. Model

```wit
record voice-info {
  count: u32,                 // voices the patch can use now
  capacity: u32,              // voices allocated
  overlapping-notes: bool,    // the plugin tells overlapping note-ons apart by note id
}
// facet of a CLAP instance:
//   voice-info: func() -> option<voice-info>     // none: not read
```

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-voice-info.model#1`
2. The reading is the plugin's, read on `main` while `active`. `1 <= count <= capacity`;
   `count` is not the number of sounding voices. `count` 1 means the plugin is mono.
   `ext-clap-voice-info.model#2`
3. A reading outside `1 <= count <= capacity` is not kept: the previous reading stands and
   `ext-clap-voice-info.invalid` counts it. `ext-clap-voice-info.model#3`
4. The app's read asks the plugin nothing: it answers the host's last reading, none before
   the first. `ext-clap-voice-info.model#4`
5. `overlapping-notes` is the host's own input to `notes.deliver#9`: where it is true a
   note-on for a sounding address is sent as an overlap, told apart by the note id;
   otherwise the host ends the sounding note first. With no reading it is false.
   `ext-clap-voice-info.model#5`

## 2. Reading and notice

```
tags: [host -> plugin, main & active]      (get)
      [plugin -> host, main]               (changed)
```

1. The host reads after every activation and after every `changed`.
   `ext-clap-voice-info.read#1`
2. `changed` raises the notice `ext-clap-voice-info.changed`, a coalesced level: the app
   reads the latest reading. `ext-clap-voice-info.read#2`
3. A `changed` made off `main` is counted in `fund.off-context-calls`; the request is kept
   (it only asks for a re-read, `fund.context#9`). `ext-clap-voice-info.read#3`
4. A `changed` made while the instance is not `active` is answered by the next
   activation's read. `ext-clap-voice-info.read#4`

## 3. Format obligations

1. The host "needs its own voice management and should try to follow what the plugin is
   doing": its voice pool is made coherent with the reading, `count` voices in use out of
   the plugin's `capacity`. The voice pool is the app's; the host gives it the reading
   (`model#4`). (voice-info.h) `ext-clap-voice-info.header#1`
2. When `count` is 1 the plugin is mono: the host's voice management is turned to mono, and
   it "can decide to only use global modulation mapping". The app takes that decision from
   the reading. (voice-info.h) `ext-clap-voice-info.header#2`

### Ambiguous or silent

1. *Mono and note ids.* The header does not say how `overlapping-notes` relates to a mono
   plugin. The two readings are independent. (practice, not in the header)
   `ext-clap-voice-info.amb#1`
2. *When it is read.* `get` is tagged `[main-thread & active]` and `changed`
   `[main-thread]`; the header names no other time. The host reads at the two times of
   `read#1`. (practice, not in the header) `ext-clap-voice-info.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the reading crosses the process edge with
   the instance's description after an activation, and a `changed` is a notice from the
   server. `ext-clap-voice-info.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-clap-voice-info.notice#1` | `ext-clap-voice-info.changed` | the plugin said its voice info changed | coalesced level |

| id | counter | counts |
|---|---|---|
| `ext-clap-voice-info.counter#1` | `ext-clap-voice-info.invalid` | readings outside `1 <= count <= capacity` |

## 6. Differences from the code today

- The plugin entry is read and the host callback `changed` is offered, but the callback
  is a no-op: nothing is re-read and no notice is raised. The reading is only available
  as a main-thread call on the loaded instance; nothing above uses it (the overlap flag
  is read and unused, see `notes` §9).
- The facet, the invalid-reading count and the notice are **Missing**.
