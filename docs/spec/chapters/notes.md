# Notes and expression

Status: draft. Chapter short name: `notes`.
Extensions named: `tutti.ext.clap.voice-info`, `tutti.ext.vst3.note-text`,
`tutti.ext.vst3.physical-ui-map`.

## 1. Model

```wit
record timed-event { offset: frames, event: event }
variant event { ump(ump), note-ended(note-address), choke(note-address) }
// an extension-gated event adds an arm only for an instance with its facet (model#7)
record note-address { group: u8, channel: u8, key: u8, id: option<note-id> }
```

1. The events an app gives an instance, and an instance gives back, are MIDI 2.0
   Universal MIDI Packets as the MIDI 2.0 specifications define them; this spec does not
   restate them. `notes.model#1`
2. A Group is one note port of the instance. A Group with no port is not delivered and
   is counted in `notes.group-without-port`. `notes.model#2`
3. Per-note expression is UMP per-note messages (registered and assignable per-note
   controllers, per-note pitch bend, poly pressure, per-note management).
   `notes.model#3`
4. Events UMP cannot say are host events beside it: `note-ended` (the plugin's voice for
   a note finished) and `choke` (stop a note's voice at once), and the extension-gated
   events of `notes.model#7`. `notes.model#4`
5. The app addresses a note by Group, channel and key. Toward a format with note ids the
   host mints one id per note-on, unique among the instance's sounding notes and never a
   value the format reserves; `note-ended` and `choke` carry the address and that id.
   `notes.model#5`
6. Tuning is in semitones. `notes.model#6`
7. An extension may add a host event to the instance's event input; the event exists only
   for an instance that has that extension's facet. `note-expression { note, type, value }`
   is such an event, with `tutti.ext.vst3.note-expression-types`
   (`extensions/vst3-note-expression-types.md`, `ext-vst3-note-expression-types.read#3`),
   and `scoped-event` with `tutti.ext.clap.per-note-params`
   (`extensions/clap-per-note-params.md`, `ext-clap-per-note-params.model#8`).
   `notes.model#7`

## 2. Delivery

### notes.deliver   [draft]
```
tags: [host -> plugin, audio & processing]
```
1. Events are delivered in frame order, with parameter points, in one order; events of
   one frame keep the order given. `notes.deliver#1`
2. Each format row (§5) says how a packet becomes that format's event. A packet the
   format cannot carry is not sent and is counted in `notes.unsendable`; it is never
   turned into another message. `notes.deliver#2`
3. Where a format has typed notes (CLAP, VST3), the host keeps per-note state: it mints
   an id per note-on, opaque and per instance; folds note pitch, per-note bend and
   sensitivity into one tuning; replays what the key's controllers held to the new note;
   matches a note-off by address; a note-off for an address with several sounding notes
   ends the oldest. `notes.deliver#3`
4. An event whose frame is outside the block is not moved into it; it is counted in
   `notes.late`. `notes.deliver#4`
5. The capacity per block is fixed at load. Past it, events are refused and counted in
   `notes.dropped-in`, except that a note-off takes the place of a held note-on.
   `notes.deliver#5`
6. A system-exclusive message is delivered whole or not at all; one that lost a packet
   or exceeds the capacity is counted in `notes.sysex-dropped`. `notes.deliver#6`
7. At a block split (`transport.deliver#4`) offsets are relative to the piece; per-note
   state lives across pieces. `notes.deliver#7`
8. A CLAP note port is spoken to in one dialect the host chooses: the plugin's preferred
   one if the host speaks it, then typed notes, then MIDI 1.0. A port none of whose
   dialects the host speaks is sent nothing; it is reported by the notice
   `notes.port-unspeakable` and by its event bus in the bus list being `active: false`.
   `notes.deliver#8`
9. A note-on for an address that is already sounding is sent as an overlap only where
   the plugin says it takes overlapping notes; otherwise the host ends the sounding note
   first. `notes.deliver#9`

### notes.output   [draft]
```
tags: [plugin -> host, audio & processing]
      [plugin -> host, any & !processing]       // an idle exchange, `notes.output#4`
```
1. A plugin's events reach the app as UMP and host events, in frame order; past the
   capacity they are counted in `notes.dropped-out`. `notes.output#1`
2. An expression or event naming an id no live note holds is counted in
   `notes.unknown-note-out`, never read as a key. `notes.output#2`
3. A plugin expression with no UMP per-note controller is counted in
   `notes.untranslatable-out`. `notes.output#3`
4. Where the format has an exchange of events while the instance is not processing
   (`tutti.ext.clap.flush-events`), the events a plugin gives in it are also reported as
   #1 reports them, under the same capacity and counters. `notes.output#4`

## 3. Facets and notices

- `note-names`: names of keys (and the keys that switch articulations), per channel
  where the format says. Notice `notes.names-changed` (`notes.notice#1`). `notes.names#1`

## 4. Hosting

1. Out of process the same events cross the process edge and are converted there; a
   chunk that never arrived is counted in `process.late-chunks`, and an open system-exclusive message in it is
   dropped whole. `notes.hosting#1`

## 5. Format mapping

| concept | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| note id | `note_id`, -1 where the host has none | `noteId`, -1 not available | N/A (the byte and UMP paths carry none; the id of `MusicDeviceStartNote` is **Missing** below, MusicDevice.h) | N/A (`VstMidiEvent` has no id, aeffectx.h) |
| overlapping notes | Mapped `SUPPORTS_OVERLAPPING_NOTES` (`tutti.ext.clap.voice-info`) | N/A (no flag in ivstevents.h; the host ends first) | N/A (no flag in MusicDevice.h) | N/A (no flag in aeffectx.h) |
| note on/off | typed note (id, velocity 0..1), or MIDI bytes by dialect | `NoteOn/OffEvent`, id, tuning in cents ("1.f = +1 cent"), converted from the model's semitones | UMP unchanged where the unit speaks MIDI 2.0; else bytes | bytes |
| per-note expression | `NOTE_EXPRESSION` | expression value events | UMP; bytes: N/A (a MIDI 1.0 byte message carries none, MusicDevice.h) | N/A (no expression event in aeffectx.h) |
| poly pressure | expression or MIDI | `PolyPressureEvent` | Mapped | Mapped |
| CC, bend, pressure, program | MIDI dialect only | N/A to the component (ivstevents.h has no such event); mapped ones are parameters (`midimap`) | Mapped | Mapped |
| MIDI 2 packets | **Missing** `CLAP_EVENT_MIDI2`, MIDI2 dialect | N/A (no UMP event in ivstevents.h); **Missing** `IMidiMapping2` | Mapped (macOS 12+) | N/A (bytes only, aeffectx.h) |
| MPE | **Missing** `MIDI_MPE` dialect | **Missing** `IVst3WrapperMPESupport` with the physical-UI mapping | **Missing** `SupportsMPE` | N/A (no MPE call in aeffectx.h) |
| sysex | Mapped | Mapped `DataEvent` | Mapped: the byte path has no frame argument, so the block is split at the message's frame (`notes.au#3`); the event-list path carries it in the packet | Mapped |
| groups | note ports | event buses | Group 0 (bytes); all (UMP) | Group 0 |
| choke | Mapped in; **Missing** from the app | N/A (no choke event in ivstevents.h) | N/A (MIDI has no choke message; `AllNotesOff` releases notes, AudioUnitParameters.h) | N/A (no choke event in aeffectx.h) |
| note ended | **Missing** to the app (`NOTE_END` stops at the host) | N/A (no such event in ivstevents.h) | N/A (no such callback in MusicDevice.h) | N/A (no such event in aeffectx.h) |
| plugin output | notes, MIDI; **Missing** MIDI2 | notes, expression, `LegacyMIDICCOut`, sysex | bytes callback (`notes.au#5`); **Missing** event-list callback | `sendVstEvents` |
| live flag | **Missing** `IS_LIVE` | **Missing** `kIsLive` | N/A (no flag in MusicDevice.h) | **Missing** `kVstMidiEventIsRealtime` (set on every event today) |
| note length and offset | N/A (a typed note carries none, events.h) | **Missing** `NoteOnEvent.length` | N/A (`MusicDeviceMIDIEvent` carries neither, MusicDevice.h) | **Missing** `noteLength`, `noteOffset` (written 0) |
| capability query | N/A (the plugin's extension query answers it, plugin.h) | N/A (`queryInterface` answers it, funknown.h) | N/A (`GetProperty` answers it, AudioUnitProperties.h) | `effCanDo` strings, advisory: 1 yes, -1 no, 0 don't know (`fund.capability#6`) |
| note names | Mapped `note-name` | Mapped keyswitches; **Missing** pitch names | N/A (no key-name property in the AU headers) | **Missing** `effGetMidiKeyName` |
| MIDI programs and channel counts | N/A (note ports give the counts, note-ports.h; no MIDI program query in `clap/`) | N/A (event buses give the counts, ivstcomponent.h; programs are a unit's program list, ivstunits.h) | N/A (no such query in the AU headers) | **Missing** `effGetMidiProgramName` (`aeffectx.h`: "number of used programs, 0 if unsupported"), `effGetCurrentMidiProgram`, `effGetMidiProgramCategory`, `effHasMidiProgramsChanged`, `effGetNumMidiInputChannels` (`aeffectx.h`: "number of used MIDI input channels (1-15)"), `effGetNumMidiOutputChannels` |
| start-note API | N/A (no such call in `clap/`) | N/A (no such call in ivstevents.h) | **Missing** `MusicDeviceStartNote` | N/A (no such call in aeffectx.h) |
| expression types a plugin lists | N/A (fixed set, events.h) | **Missing** `INoteExpressionController` | N/A (no such list in the AU headers) | N/A (no such list in aeffectx.h) |
| plugin callback: allowed context (`fund.context#9`) | `note_ports.rescan`, `note_ports.supported_dialects`, `note_name.changed`: `main` ([main-thread], note-ports.h, note-name.h) | `restartComponent`: `main` ([UI-thread], ivsteditcontroller.h) | the MIDI output callbacks: `audio`, inside a render (AudioUnitProperties.h) | `audioMasterProcessEvents`: any (the header names no thread) |

## 6. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### CLAP

1. Retired: the size, type and room check of a pushed event is the host's choice, not a
   header sentence; it is `notes.amb#3`. `notes.clap#1`
2. A system-exclusive payload a plugin pushes is copied during the push, the payload and
   not the pointer. (events.h) `notes.clap#2`
3. Retired: the refusal of an event by its time or order is the host's choice, not a
   header sentence; it is `notes.amb#4`. `notes.clap#3`
4. A note-on of velocity 0 is a note-on, never a note-off. (events.h) `notes.clap#4`
5. A plugin's note-end event carries no time the host uses (the header gives its time as
   "ignored"): it is exempt from the time and order refusal of `notes.amb#4` and is taken
   as ending at the block's end. (events.h) `notes.clap#5`
6. A note expression is sent as a statement of value, never as an increment: each event
   replaces the expression's previous value for the note. (events.h) `notes.clap#6`
7. A volume expression is sent in 0 < x <= 4, its plain value 20 * log(x) as the header
   writes it. (events.h) `notes.clap#7`
8. A pan expression is sent in 0 to 1: 0 left, 0.5 centre, 1 right. (events.h)
   `notes.clap#8`
9. A tuning expression is sent in semitones, from -120 to +120, in equal temperament.
   (events.h) `notes.clap#9`
10. A vibrato, expression, brightness or pressure expression is sent in 0 to 1. (events.h)
    `notes.clap#10`

### VST3

1. A minted note id is never in the range -10000 to -1000, which the plugin reserves.
   (ivstevents.h) `notes.vst3#1`
2. A minted note id is 0 or above; -1 means "not available". (ivstevents.h)
   `notes.vst3#2`
3. A note-off always follows a note-on. (ivstevents.h) `notes.vst3#3`
4. A note expression is sent only for a note that is sounding. (ivstnoteexpression.h)
   `notes.vst3#4`
5. The tuning expression's plain value is 240 (n - 0.5) semitones for the normalized
   value n. (ivstnoteexpression.h) `notes.vst3#5`
6. The volume expression's plain value is 20 log10 (4 n) decibels for the normalized
   value n. (ivstnoteexpression.h) `notes.vst3#6`
7. A note-on's tuning is in cents, the model's semitones converted. (ivstevents.h)
   `notes.vst3#7`

### AU

1. The MIDI offset is the frame within the render, given only when the event is
   scheduled on the render thread; elsewhere it is 0. (MusicDevice.h) `notes.au#1`
2. The host sets its MIDI protocol first, then reads the unit's MIDI protocol, then sets
   the output callback, then initializes the unit; the host's protocol is not changed
   while the unit is initialized. (AudioUnitProperties.h) `notes.au#2`
3. The byte path has no frame argument for a system-exclusive message: the host splits
   the block at the message's frame (as `transport.deliver#4` splits at a change) and
   sends the message before the piece that begins there is rendered, so `notes.deliver#1`
   holds. (MusicDevice.h) `notes.au#3`
4. On the event-list path the frame of a packet is the call's offset plus the packet's
   time stamp, so the host sets one of the two and never both; a packet holds one
   message, whole or a part of a system-exclusive message, and never a running status.
   (MusicDevice.h) `notes.au#4`
5. A unit's output time stamps are sample offsets from the time stamp of the render that
   produced them; the number and names of its MIDI outputs are read from
   `MIDIOutputCallbackInfo`; a render that answers `kAudioUnitErr_MIDIOutputBufferFull`
   lost MIDI output, which is counted in `notes.dropped-out`, and its block is not a
   failed one. (AudioUnitProperties.h, AUComponent.h) `notes.au#5`

### VST2

1. A note's pitch within the detune range, -64 to +63 cents, is carried in the event's
   own field (**Missing**). (aeffectx.h) `notes.vst2#1`
2. A note-off's velocity, 0 to 127, is carried in the event's own field (**Missing**).
   (aeffectx.h) `notes.vst2#2`
3. A note event is written with its `type`, its `byteSize` the size of its own struct, and
   every field the header calls reserved zero (`midiData[3]`, `reserved1`, `reserved2`,
   a sysex event's `flags`); the event list's `reserved` is zero. (aeffectx.h)
   `notes.vst2#3`

## 7. Format text is ambiguous or silent

1. *CLAP.* A MIDI 1.0 note-on of velocity 0 from the app: the header says only that a
   typed `NOTE_ON` of velocity 0 is valid. The host sends a MIDI 1.0 note-on of velocity
   0 as a note-off. (practice, not in the header) `notes.amb#1`
2. *VST2.* Event memory and event order: see `process.amb#4`. `notes.amb#2`
3. *CLAP.* Checks on a pushed event: the header says the output list's `try_push` "returns
   false if the event could not be pushed to the queue (out of memory?)" and states no
   check the host makes. The host checks each event's size, its type and the room it
   needs before using it. (practice, not in the header) `notes.amb#3`
4. *CLAP.* The time and order of a pushed event: the header says the plugin "must insert
   events in sample sorted order" and states no refusal. An event outside the block, or
   earlier than one already pushed, is refused at the push and counted in
   `notes.dropped-out`, except a note-end (`notes.clap#5`). (practice, not in the header)
   `notes.amb#4`
5. *CLAP.* The base of the header's `log` in the volume expression's plain value
   (`notes.clap#7`): the header gives no base, and its own example speaks of decibels.
   The host reads base 10. (practice, not in the header) `notes.amb#5`
6. *VST2.* The grouping of events: the header gives the opcode `effProcessEvents` and
   no call order. The events of a piece reach the plugin in one `effProcessEvents` call
   before that piece's process call. (practice, not in the header) `notes.amb#6`

## 8. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `notes.notice#1` | `notes.names-changed` | the key names the plugin gives changed (`notes.names#1`) | coalesced level |
| `notes.notice#2` | `notes.port-unspeakable` | a note port none of whose dialects the host speaks was found at load (`notes.deliver#8`) | ordered |

| id | counter | counts |
|---|---|---|
| `notes.counter#1` | `notes.unsendable` | packets the format cannot carry, not sent (`notes.deliver#2`) |
| `notes.counter#2` | `notes.late` | events whose frame is outside the block (`notes.deliver#4`) |
| `notes.counter#3` | `notes.dropped-in` | events refused past the block's capacity (`notes.deliver#5`) |
| `notes.counter#4` | `notes.dropped-out` | plugin events past the capacity, refused at the push for their time or order, or lost by a unit's full MIDI output buffer (`notes.output#1`, `notes.amb#4`, `notes.au#5`) |
| `notes.counter#5` | `notes.sysex-dropped` | system-exclusive messages that lost a packet or exceed the capacity (`notes.deliver#6`) |
| `notes.counter#6` | `notes.group-without-port` | events of a Group with no port (`notes.model#2`) |
| `notes.counter#7` | `notes.untranslatable-out` | plugin expressions with no UMP per-note controller (`notes.output#3`) |
| `notes.counter#8` | `notes.unknown-note-out` | plugin events naming an id no live note holds (`notes.output#2`) |

Chunks that never arrived out of process are counted in `process.late-chunks`
(`notes.hosting#1`).

## 9. Differences from the code today

- CLAP: the time and order of a plugin's pushed events are unverified (`notes.amb#4`).
- CLAP and VST3: a note-on's id is minted per note (`notes.model#5`); a note-off is sent
  with the unspecified id -1, which CLAP allows, and an id past `i32::MAX` is sent as -1. The
  overlap flag is read and unused (`notes.deliver#9`).
- AU: `HostMIDIProtocol` is not written (the output is taken through the legacy MIDI 1.0
  callback); the unit's own protocol is read as it stands (`notes.au#2`).
- VST2: detune and note-off velocity are zero (`notes.vst2#1`, `#2`); event memory and
  order are unverified (`process.amb#4`).
- CLAP clamps a late event to the last frame.
- A CLAP port with only MPE or MIDI 2 dialects is sent nothing without a report.
- Note end and choke do not reach or come from the app.
- Tuning's unit differs by format in one shared type (#326).
- The live flag needs the engine to mark live input.
- No contract case for expression, choke, note end, output or names.
