# Extension `tutti.ext.vst3.midi-learn`

Status: draft. Short name: `ext-vst3-midi-learn`. VST3 only
(`IMidiLearn`; `IMidiLearn2` for MIDI 2.0 is Missing).

The plugin's own learn is driven by the plugin, not by the app: the host forwards live
controller input and the plugin decides whether it is learning (ivsteditcontroller.h
`IMidiLearn`). The app's own learn, the capture of the next message for a parameter, is
`midimap.learn` and is independent of this extension.

1. A facet of a VST3 instance whose controller implements `IMidiLearn` (authoritative
   `queryInterface`); otherwise absent as `declined`. `ext-vst3-midi-learn#1`
2. The host forwards every live MIDI controller message that reaches the instance to
   `onLiveMIDIControllerInput` on `main`, whenever there is live MIDI-CC input
   (ivstmidilearn.h: "the host will call this method whenever there is live MIDI-CC
   input for the plug-in"). No operation of the app gates the forwarding. The plugin
   answers `kResultFalse` itself when it is not learning. `ext-vst3-midi-learn#2`
3. The plugin's binding, if it makes one, arrives as `midimap.changed`; the host cannot
   confirm a forwarded message was used (the format gives no answer). `ext-vst3-midi-learn#3`
4. Forwarded messages past the capacity are counted in `ext-vst3-midi-learn.dropped`.
   `ext-vst3-midi-learn#4`

## Hosting

The same in both hostings; out of process the forwarding runs in the server on its `main`
and the binding crosses back as the notice `midimap.changed`. `ext-vst3-midi-learn#5`

## Notices and counters

The binding is announced by the chapter's notice `midimap.changed` (`midimap.notice#1`);
this extension raises none of its own.

| id | counter | counts |
|---|---|---|
| `ext-vst3-midi-learn.counter#1` | `ext-vst3-midi-learn.dropped` | forwarded messages past the capacity (`ext-vst3-midi-learn#4`) |

## Differences from the code today

- A controller the effective table maps (a declared `IMidiMapping` row or an app-map row)
  becomes a parameter change in the plugin node and is not forwarded to `IMidiLearn`, so the plugin
  cannot rebind a mapped controller and the app's map gates the forwarding, against
  `ext-vst3-midi-learn#2`.
