# Extension `tutti.ext.au.hot-map`

Status: draft. Short name: `ext-au-hot-map`. AU only
(`kAudioUnitProperty_HotMapParameterMIDIMapping`, 44). **Missing** today: implemented on
the AU instance, unreachable from the app.

1. A facet of an AU instance that answers property 44; otherwise absent as `declined`;
   for any other format `not-expressible`. `ext-au-hot-map#1`
2. `hot-map(param)` is an answer, `future<result<option<au-midi-mapping>, mapping-error>>` (the
   types of `ext-au-parameter-midi-mapping`; `fund.wait#1`). The host writes property 44
   with the mapping structure for the parameter, everything but the MIDI message; the
   unit then listens for the next MIDI message and binds it. (AudioUnitProperties.h)
   `ext-au-hot-map#2`
3. The unit announces the binding by the listener on property 44 only (not on property 41:
   "the notification should just be delivered for the HotMap property"). The host reads
   property 44, completes the answer with the mapping and raises `midimap.changed`
   (`midimap.notice#1`), then writes NULL to property 44 to clear the mapping state
   ("the host should then clear the mapping state"). Property 41 stays the listener of
   additions and removals (`ext-au-parameter-midi-mapping#6`). (AudioUnitProperties.h)
   `ext-au-hot-map#3`
4. A new `hot-map` replaces an outstanding one, which completes with none after the host
   writes NULL to property 44 (a cancelled hot map is not an error, as `midimap.learn#3`);
   releasing the answer cancels it the same way. A hot map for an undeclared parameter is
   refused by name at the call. (AudioUnitProperties.h: a NULL
   value makes the unit "disregard the parameter mapping request and discard the
   partially mapped structure") `ext-au-hot-map#4`

## Hosting

The same in both hostings; out of process the answer is filled by the server when the
listener fires. `ext-au-hot-map#5`

## Notices and counters

The binding is announced by the chapter's notice `midimap.changed` (`midimap.notice#1`);
this extension raises none of its own and has no counter.

## Differences from the code today

- Bound on the AU instance (`hot_map_parameter` in tutti-au-host), with no app door and no
  listener on property 44 (`ext-au-hot-map#3`); the facet is **Missing**.
