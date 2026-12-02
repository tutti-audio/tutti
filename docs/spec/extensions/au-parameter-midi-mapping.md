# Extension `tutti.ext.au.parameter-midi-mapping`

Status: draft. Short name: `ext-au-parameter-midi-mapping`. AU only
(`kAudioUnitProperty_AddParameterMIDIMapping`, 42, and
`kAudioUnitProperty_RemoveParameterMIDIMapping`, 43). **Missing** today: bound in the AU
host, unreachable from the app.

The neutral map is unchanged. The app's map (`midimap.model#2`) is applied by the host for
every format, translated at the instance's input (`midimap.translate#1`), and is not written
into the unit (`midimap` §5, row "app's map translated by the host"). This facet is another
thing: it hands entries to the unit itself, so that the unit's own table (`midimap.model#1`,
property 41) holds them and the unit routes them. The host never writes the app's map
through it.

## 1. Model

```wit
record au-midi-mapping {
  param: param-id,                       // global scope (`params.au#2`)
  status: u8, data1: u8,                 // the header's mStatus and mData1
  any-channel: bool, any-note: bool,     // kAUParameterMIDIMapping_AnyChannelFlag, _AnyNoteFlag
  sub-range: option<tuple<f64, f64>>,    // _SubRange, with mSubRangeMin and mSubRangeMax
  toggle: bool,                          // _Toggle
  bipolar: option<bool>,                 // _Bipolar; the payload is _Bipolar_On
}
variant mapping-error { refused(mapping-refused), unreached(unreached), declined }
enum mapping-refused { undeclared-parameter, lost }

resource au-parameter-midi-mapping {     // the facet
  add: func(entries: list<au-midi-mapping>) -> result<_, mapping-error>;
  remove: func(entries: list<au-midi-mapping>) -> result<_, mapping-error>;
}
```

1. A facet of an AU instance whose unit answers properties 42 and 43 as writable (property
   info, read at load); otherwise absent as `declined`; for any other format `not-expressible`.
   `ext-au-parameter-midi-mapping#1`
2. `add` gives the unit mappings to add to its existing set. There is one mapping per
   parameter: an entry for a parameter replaces the unit's previous mapping of it.
   (AudioUnitProperties.h) `ext-au-parameter-midi-mapping#2`
3. `remove` gives the unit mappings to remove; the unit finds each by scope, element and
   parameter id, and ignores one it does not hold. (AudioUnitProperties.h)
   `ext-au-parameter-midi-mapping#3`
4. An entry that names a parameter the instance does not declare is refused by name at the
   call, whatever the unit would do; nothing is written. `ext-au-parameter-midi-mapping#4`
5. The call is a command carried in order: two calls are two writes, never merged. It is
   made on `control`, never on `audio`, and the answer is the unit's own: *declined* when the
   unit returned an error. `ext-au-parameter-midi-mapping#5`
6. The change comes back as the chapter's notice `midimap.changed` (`midimap.notice#1`),
   which the unit fires on the property 41 listener "when the parameter mapping list changes
   through addition/replace, removal"; the host then reads the table again.
   (AudioUnitProperties.h) `ext-au-parameter-midi-mapping#6`
7. An entry written here is the unit's table and not the app's map: the host keeps no
   wanted record of it (`midimap.model#2` is the app's map alone).
   `ext-au-parameter-midi-mapping#7`

## Format text is ambiguous or silent

1. *Which units.* The header says property 41 is read only on a unit that is not
   MIDI-capable (an `aufx` unit), where it recommends mappings the host performs; it states
   no such rule for 42 and 43. The host asks the property's info and never assumes.
   (practice, not in the header) `ext-au-parameter-midi-mapping.amb#1`
2. *The reserved fields.* The header says they "MUST be set to zero" and that their names
   must not be used. The host writes zero. `ext-au-parameter-midi-mapping.amb#2`
3. *Validation.* The header says nothing of whether the unit checks an entry's parameter id;
   the host does (`#4`). (practice, not in the header) `ext-au-parameter-midi-mapping.amb#3`

## Notices and counters

The change is announced by the chapter's notice `midimap.changed` (`midimap.notice#1`); this
extension raises none of its own and has no counter.

## Hosting

1. The same in both hostings: the entries cross the process edge as a command and the
   server writes the property. `ext-au-parameter-midi-mapping.hosting#1`

## Differences from the code today

- tutti-au-host binds `add`, `remove` and `set_all` for the property family, and writes
  the app's map into the unit through them (`MidiMapApplied::Plugin`); that path goes
  (`midimap` §9). No call reaches them from the app. **Missing**.
- The unit validates nothing: an entry naming an unknown parameter is accepted and read
  back; the table comes back unordered. The host's check (`#4`) is **Missing**.
