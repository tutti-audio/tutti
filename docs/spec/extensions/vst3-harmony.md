# Extension `tutti.ext.vst3.harmony`

Status: draft. Short name: `ext-vst3-harmony`.
Format: VST3 only (`ChordEvent`, `ScaleEvent`, `ProcessContext.chord`). No other format
carries a chord or a scale. Promoted to a neutral chapter if a second format gains one.

## 1. Model

```wit
record chord { root: u7, bass: u7, degrees: degree-set, text: option<string> }
record scale { root: u7, degrees: degree-set, text: option<string> }
variant harmony { chord(chord), scale(scale) }
// degree-set: flags of twelve bits, one per semitone above the root's pitch class
```

1. `root` and `bass` are note numbers 0..127 (`u7`), not pitch classes. `degrees` is a set
   of the twelve semitones above the root's pitch class; the root is degree 0.
   `ext-vst3-harmony.model#1`
2. Harmony is a timed event in an instance's event input, ordered with its notes
   (`notes.deliver#1`). It has one source, the app. `ext-vst3-harmony.model#2`
3. With no source nothing is sent: a plugin is not told a chord or a scale the app did
   not give. `ext-vst3-harmony.model#3`

## 2. Delivery

```
tags: [host -> plugin, audio & processing]
```
1. Each change is sent at its frame as a `ChordEvent` or a `ScaleEvent`, its mask
   converted to the event's counting (a chord from its root; a scale from C).
   `ext-vst3-harmony.deliver#1`
2. For a plugin that asks for the context's chord (`kNeedChord`), the context carries the
   chord in force at the block's first frame: `keyNote` the root, `rootNote` the bass,
   `chordMask` the degrees without degree 0; `kChordValid` only while a chord is in
   force. `ext-vst3-harmony.deliver#2`
3. The source re-states the chord and the scale in force at a seek and a loop wrap.
   `ext-vst3-harmony.deliver#3`
4. Changes past the block's capacity are counted in `ext-vst3-harmony.dropped`; a text
   past its room is cut and counted in `ext-vst3-harmony.text-cut`.
   `ext-vst3-harmony.deliver#4`

## Hosting

The same in both hostings: the events cross the process edge with the block's other events
and are rebuilt there. `ext-vst3-harmony.hosting#1`

## 3. Notices and counters

This extension raises no notice.

| id | counter | counts |
|---|---|---|
| `ext-vst3-harmony.counter#1` | `ext-vst3-harmony.dropped` | harmony changes past the block's capacity (`ext-vst3-harmony.deliver#4`) |
| `ext-vst3-harmony.counter#2` | `ext-vst3-harmony.text-cut` | texts cut to their room (`ext-vst3-harmony.deliver#4`) |

## 4. Differences from the code today

- `ProcessContext.chord` is never filled.
- No contract case.
