# Extension `tutti.ext.vst3.physical-ui-map`

Status: draft. Short name: `ext-vst3-physical-ui-map`. Format: VST3
(`INoteExpressionPhysicalUIMapping`, ivstphysicalui.h; `IVst3WrapperMPESupport`,
ivsthostapplication.h). No other format maps a physical control to a plugin-chosen note
expression: CLAP's expression set is fixed (`NOTE_EXPRESSION`), AU's MPE is a flag
(`SupportsMPE`), VST2 has none (mapping tables of `notes`). MPE itself is neutral (**Missing**
in CLAP, VST3 and AU in `notes` §5); this extension carries only what is VST3's: the map, and
the plugin's control of the host's MPE translation. Promoted if a second format lets a plugin
name the expression a physical control drives.

## 1. Model

```wit
enum physical-ui { x-movement, y-movement, pressure }
  // kPUIXMovement [0 left, 0.5 middle, 1 right], kPUIYMovement [0 bottom or near, 0.5 centre,
  // 1 top or far], kPUIPressure [0 none, 1 full]
record physical-ui-map { map: list<tuple<physical-ui, option<u32>>> }  // a note expression id
record mpe-input { enabled: bool, master: midi-channel, members: tuple<midi-channel, midi-channel> }
// on a VST3 instance whose controller answers INoteExpressionPhysicalUIMapping:
//   vst3-physical-ui-map: func() -> result<physical-ui-maps, absent>
resource physical-ui-maps {
  read: func(group: u8, channel: midi-channel) -> option<physical-ui-map>;
  mpe: func() -> mpe-input;                       // what the plugin asked for
}
```

1. The facet is offered when the controller answers the interface (authoritative
   `queryInterface`, learned at load); otherwise absent as `declined`; other formats
   `not-expressible`. `ext-vst3-physical-ui-map.model#1`
2. A map is per event bus (a Group) and MIDI channel: for each of the three controls the
   plugin names the note expression it drives, or none (`kInvalidTypeID`). A bus and channel
   the plugin gives no map for read as `none`. (ivstphysicalui.h)
   `ext-vst3-physical-ui-map.model#2`
3. A map is a reading the plugin gives, read at load and after every activation, and again
   after `kNoteExpressionChanged` (`life.vst3#8`), which the plugin raises when the mapping
   changes, for example on a preset switch; the host raises the notice
   `ext-vst3-physical-ui-map.changed` after it re-read. (ivstphysicalui.h)
   `ext-vst3-physical-ui-map.model#3`
4. `mpe` is what the plugin asked the host's MPE translation to do. Its one source is the
   plugin; its defaults are enabled, master channel 0, member channels 1 to 14, zero based.
   (ivsthostapplication.h) `ext-vst3-physical-ui-map.model#4`

## 2. Operations and delivery

```
tags: [app -> host, main]          // read, mpe
      [plugin -> host, any]        // enableMPEInputProcessing, setMPEInputDeviceSettings
      [host -> plugin, audio & processing]   // the translated note expressions
```
1. `read` answers from the host's record and asks the plugin nothing
   (`ext-vst3-physical-ui-map.model#3`). The host fills the list with the three controls
   and the plugin fills the expression ids; the call is made on `main` while the instance is
   connected. (ivstphysicalui.h) `ext-vst3-physical-ui-map.op#1`
2. The plugin's two MPE calls change the host's record at once and raise the notice
   `ext-vst3-physical-ui-map.changed`; no carrier takes them to the plugin, so applied is
   the next block that translates (the zone in force, `op#7`). A call is kept wherever it
   arrives (it only records, `fund.context#9`). `ext-vst3-physical-ui-map.op#2`
3. A call with a channel outside 0 to 15, a first member channel after the last, or a master
   channel among the members is refused with the format's failure result, nothing changed,
   and counted in `ext-vst3-physical-ui-map.mpe-refused`. A call that succeeds answers
   `kResultTrue`, and a call that has no effect answers `kResultFalse` (`op#7`).
   (ivsthostapplication.h: "@return kResultTrue on success"; the refusal conditions are
   practice, not in the header) `ext-vst3-physical-ui-map.op#3`
4. While the zone in force (`op#7`) is enabled the host translates the MPE expressions of a note on a member channel
   into note expression events for that note's id: for each control, the expression the
   instance's map names for the note's bus and channel; a control the map names none for is
   dropped and counted in `ext-vst3-physical-ui-map.unmapped`. (ivsthostapplication.h)
   `ext-vst3-physical-ui-map.op#4`
5. While the zone in force is not enabled the member channels are not translated, and their messages
   reach the plugin as the neutral note events do (`notes.deliver#2`).
   `ext-vst3-physical-ui-map.op#5`
6. The translated events are note expression value events, ordered with the notes
   (`notes.deliver#1`), normalised absolute values; each is sent only for a sounding note
   (`notes.vst3#4`). `ext-vst3-physical-ui-map.op#6`
7. When the app has declared an MPE zone for the instance, the app's zone decides the
   host's translation; the plugin's request is recorded, readable by `mpe`, raises
   `ext-vst3-physical-ui-map.mpe-ignored` and is counted in
   `ext-vst3-physical-ui-map.mpe-set-aside`, and the call answers `kResultFalse`, because
   the request was not applied. With no zone declared by the app, the plugin's request is
   the zone in force and the call answers `kResultTrue`. `ext-vst3-physical-ui-map.op#7`

## 3. Format obligations

1. The mapping of the three MPE expressions is handled through the physical UI map; MPE is a
   subset of note expression. (ivsthostapplication.h) `ext-vst3-physical-ui-map.vst3#1`
2. A map is filled by the plugin for each entry the host lists; an entry with no expression
   is `kInvalidTypeID`. (ivstphysicalui.h) `ext-vst3-physical-ui-map.vst3#2`

*Ambiguous or silent.*
1. Which MPE message drives which control: the header says only that the three are handled
   by the map. The host drives `x-movement` from the note's channel pitch bend, `y-movement`
   from controller 74 and `pressure` from channel pressure, the MPE specification's three.
   (practice, not in the header) `ext-vst3-physical-ui-map.amb#1`
2. Whether the host implements `IVst3WrapperMPESupport` only when it translates: the header
   says "implemented on wrappers that support MPE to note expression translation". The host
   answers the interface once it translates; until then a query for it fails and the plugin
   keeps its defaults. `ext-vst3-physical-ui-map.amb#2`

## 4. Hosting

1. The same in both hostings: the record and the translation live where the plugin lives;
   out of process the facet reads cross as readings. `ext-vst3-physical-ui-map.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-vst3-physical-ui-map.notice#1` | `ext-vst3-physical-ui-map.changed` | the host re-read the maps after `kNoteExpressionChanged`, or the plugin changed `mpe` | coalesced level |
| `ext-vst3-physical-ui-map.notice#2` | `ext-vst3-physical-ui-map.mpe-ignored` | the plugin asked for MPE settings while the app's zone decides (`op#7`) | coalesced level |

| id | counter | counts |
|---|---|---|
| `ext-vst3-physical-ui-map.counter#1` | `ext-vst3-physical-ui-map.mpe-refused` | MPE calls refused for their channels (`op#3`) |
| `ext-vst3-physical-ui-map.counter#2` | `ext-vst3-physical-ui-map.unmapped` | controls with no expression for their bus and channel (`op#4`) |
| `ext-vst3-physical-ui-map.counter#3` | `ext-vst3-physical-ui-map.mpe-set-aside` | plugin MPE requests set aside by the app's zone (`op#7`) |

## 6. Differences from the code today

- The map is bound, unused above the format host: `Vst3Loaded::physical_ui_mapping` returns
  the pairs of `PhysicalUiType` and expression id; the conformance suite reads it. No app
  surface, and `kNoteExpressionChanged` raises a restart request without re-reading it.
- `IVst3WrapperMPESupport` is absent: the host application object answers neither it nor
  the wrapper interfaces; no MPE is translated (`notes` §5, MPE **Missing**).
