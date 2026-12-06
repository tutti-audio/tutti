# Glossary

Status: draft. A term is added where it is first used. A name used in more than one file
is declared once, here or in the one place the row names; the other files cite it. A type
an extension declares in its own WIT is scoped to that extension's facet.

| term | meaning |
|---|---|
| app | the program that uses tutti |
| host | tutti: everything below the app |
| plugin | the third-party code and the file it comes in; untrusted. Operation prose says *instance* for one loaded plugin |
| instance | one loaded plugin, with an identity of its own (`fund.identity#2`) |
| catalog entry | a plugin known before load (identity, description); never activated by being known |
| format mapping | the host's mapping of one format (CLAP, VST3, AU, VST2) onto this spec |
| language binding | this spec expressed in one programming language |
| hosting | where an instance runs: in process, or out of process (in a server) |
| server | the process that hosts an out-of-process instance |
| processor | the realtime half of an active instance; renders only. A `resource` declared once, in the objects of `fund.lifecycle#3` (fundamentals §1.4); no chapter declares it again |
| controller | the main-thread half of an active instance |
| claim | the hold on an instance's processor, held by one thread at a time; its holder is the instance's `audio` context (`life.model#1`) |
| context | where a step runs (`fund.context`) |
| stage | where an instance is in its lifecycle (`fund.lifecycle`) |
| loaded | the stage of a created, initialised instance that is not split (`fund.lifecycle#4`); not a word for "has been loaded" |
| activation setting | the one value an activation takes (`fund.lifecycle#2`); "setting" means this and nothing else |
| level | a value with wanted and applied, carried latest per key: a newer write replaces an older one (a parameter's base, a bus's activation, a layout, a mode); `fund.wanted#2` |
| command | a value carried in order and never merged or dropped silently: a gesture's begin and end, a toggle, a jump |
| answer | what fills the `future` a question returns (`fund.wait#1`) |
| capability | something an instance can do or receive, with a four-valued answer (`fund.capability`) |
| capability index | the read of every facet's answer at once, without obtaining the facets (`fund.capability#15`) |
| facet | an object an instance offers only when an ability's answer is `supported` or `unknown`; its operations belong to it (`fund.capability#12`) |
| extension | a concept only one format has, written `tutti.ext.<format>.<name>` and reached as a facet (`fund.capability#19`, `00-conventions.md` §0.7) |
| wanted / applied | the record of a value the app asked for, and the mark of what the plugin has taken (`fund.wanted`) |
| pending | wanted and not yet applied; no other meaning. The field `pending` of a state is the list of such values |
| carrier | what moves a wanted value toward the plugin |
| epoch | the span between two state or preset loads; writes from an earlier epoch are stale |
| counter | a monotone, saturating, unit-typed count (`fund.counter`) |
| notice | what reaches the app about an instance (`fund.notice`) |
| main pump | the operation the app calls on `main` regularly, where main-only work is done (`fund.context#6`) |
| render | the app's running of a graph that gives instances blocks over time; the render mode follows it (`timing.mode#1`) |
| block | one call of the processor over a span of frames |
| piece | the part of a block one format call processes after a split at a transport change (`transport.deliver#4`) |
| bus | a group of channels, or of events, in one direction of an instance's layout (`ports.model`) |
| wire | the app's connection of one of its sources or sinks to a bus of an instance |
| Group | one note port of an instance, and the UMP group its events carry (`notes.model#2`, `ports.model#4`) |
| chunk | out of process, several blocks carried across the process edge at once |
| generation | a mark taken at a write and compared to learn whether it was applied |
| render mode | realtime or offline (`fund.rt#8`) |
| idle, processing | the sub-stages of `active` (`fund.lifecycle#5`, `#6`) |
| reported quiet | a block in which the plugin reported nothing to do (`block-status` `idle`, `timing.skip#1`); not the sub-stage `idle` |
| bus activation | whether a bus takes part in processing: a level (`ports.active#1`), distinct from the stage `active` |
| lost | the stage of an instance that can no longer be called (`fund.lifecycle#7`); also the third kind of *unreached*: the instance or its server ended after the request was handed (`fund.error#5`) |
| refused, unreached, declined, failed | the error classes (`fund.error#4`-`#7`) |
| unavailable, stalled, lost | the three kinds of unreached (`fund.error#5`) |
| `declined` | two uses. As a capability answer it is the plugin's no to a question ("can you do this?"); as an error class it is the plugin's no to an operation ("do this"). A capability answer `declined` is never an error class: the operation it blocks is refused (`fund.error#4`) |
| base, offset | a parameter's value without and with modulation: the base is what wanted, applied, reading and saving speak of; the offset is zero when nothing modulates (`params.model#2`) |
| edit | a plugin's own change of a parameter, reported to the app as `begin`, `change` and `end` (`params.edit#1`) |
| gesture | the span from an edit's `begin` to its `end`, or the app's matching hold on a parameter (`params.gesture#1`) |
| frame | one value per channel at one instant |
| sample | one value of one channel |

## Units and types (WIT type names)

Units:

| name | meaning |
|---|---|
| `frames` | a span of frames |
| `frame` | a position on the host's frame clock |
| `sample-rate` | frames per second |
| `normalized` | a value in [0, 1] |
| `param-id` | a parameter's id within its instance's declaration (`fund.identity#3`) |
| `hertz` | a frequency in cycles per second, finite and positive |
| `decibels` | a level or a gain in decibels, finite |
| `bpm` | beats per minute |
| `bpm-per-frame` | a change of tempo per frame, in beats per minute |
| `quarter-notes` | a position or span in quarter notes, finite |
| `seconds` | a position or span in seconds, finite |
| `nanoseconds` | a point of the host's clock, in nanoseconds |
| `latency` | processing latency in frames |
| `tail` | ring-out after silent input |

Value types:

| name | meaning |
|---|---|
| `u7` | an integer 0..127 |
| `midi-channel` | an integer 0..15 |
| `time-signature` | `record { numerator: u32, denominator: u32 }`, both non-zero; notated, not reduced |
| `rgba` | `record { r: u8, g: u8, b: u8, a: u8 }` |
| `ump` | one Universal MIDI Packet: one to four 32-bit words, as the MIDI 2.0 specifications define it |
| `uid` | a VST3 class id: 16 bytes |
| `au-triple` | `record { kind: u32, subkind: u32, manufacturer: u32 }`, the AU component's three four-character codes |
| `version` | a plugin's version as its format states it |
| `sample-width` | `enum { f32, f64 }` |
| `widths` | `flags { f32, f64 }`: the sample widths an instance takes |
| `group-id` | a parameter group's id within its instance's declaration |
| `track-kind` | `enum { track, return, bus, master }`: the kind of track an instance sits on |
| `speaker` | one named speaker position of a channel arrangement (`ports.model#3`): the union of the positions the formats name; a position only one format names is `unknown` |
| `ambisonic-format` | the order and channel ordering of an ambisonic bus (`ports.model#3`) |
| `window-handle` | `variant { win32(hwnd), cocoa(ns-view), x11(window-id), wayland(surface) }`: the OS handle of a window the app owns, over the window systems of the editor mapping table (`editor` §6, "window APIs"); the `wayland` arm is **Missing** for VST3 (`tutti.ext.vst3.wayland-frame`) |
| `universal-plugin-id` | `record { abi: string, id: string }`: CLAP's pair of a plugin's format name (lowercase) and its id as a string; the id of a CLAP, AU, VST2 or VST3 plugin is written as that format's own string form (`tutti.ext.clap.plugin-state-converter`) |
| `content-scale` | the factor, finite and positive, from a window's logical size to its physical pixels |
| `editor-size` | `record { width: u32, height: u32 }` in the units the editor mapping table states for the format: logical points where the window API is logical (VST3 on macOS), pixels elsewhere (`editor.vst3#3`) |
| `size-limits` | `record { smallest: editor-size, largest: editor-size }`: what the app's parent window can take (`editor.request#2`) |
| `entry` | a catalog entry (`catalog-entry`, `fund.lifecycle#1`) |
| `preset-id` | an id a preset listing gives a preset, valid only for the instance that listed it (`state.presets#1`) |
| `preset-info` | one row of a preset listing: its `preset-id`, its name, and what its format lists beside them |
| `buses-proposal` | `record { inputs: list<channel-set>, outputs: list<channel-set> }`: the layout the app wants, one `channel-set` per audio bus in bus order, per direction (`ports.propose#1`) |
| `note-id` | an integer the host mints for one note-on, unique among the instance's sounding notes (`notes.model#5`) |
| `activate-failed` | the format's returned error text or code, kept verbatim (`life.activate#5`) |
| `duplicate-capture` | what a new instance needs to continue as the captured one: its state in the `duplicate` context, the current preset, the render mode and the unapplied writes (`state.duplicate#1`) |
| `channels` | one bus's audio for one block: a buffer of `frames` samples per channel |
| `midi-table` | `list<midi-assignment>` |
| `reading<T>` | `variant reading<T> { applied(T), pending(wanted: T, applied: T) }`: a level read back; `applied` when nothing newer is wanted, else `pending` (`fund.wanted#1`) |
| `tail-reading` | `variant tail-reading { none, finite(frames), unbounded, unknown }`: what the plugin says of its tail; `unknown` is the answer of a format or plugin that does not say (`timing.model#2`) |
| `rollback` | `variant rollback { inactive, rolled-back(processor), rollback-declined }`: what a declined activation left (`fund.lifecycle#11`); `rolled-back` hands the processor of the instance now `active & idle` |
| `option<T>` | a value or none. A fact a description or load did not read is none: none means *not read*, never a default |
| `absent` | `variant absent { declined, not-expressible }`: why a facet is not offered (`fund.capability#12`); the values are two of the capability answers of `fund.capability#5`: an `unknown` answer offers the facet |
| `unreached` | `variant unreached { unavailable(unavailable-kind), stalled, lost }` (`fund.error#5`); `enum unavailable-kind { missing-file, load-failure, wrong-architecture, spawn-failure, connect-failure, write-failure }`, the causes `fund.error#5` lists |

## Errors

Every `*-error` is a variant over the four classes of `fund.error#4`-`#7`, written
`variant <name>-error { refused(<name>-refused), unreached(unreached), declined(<name>-declined), failed(<name>-failed) }`.
A class with no cause for an operation is left out of its variant. The causes each error
names are these; a chapter adds none without adding the cause here.

| error | operations | refused | declined | failed |
|---|---|---|---|---|
| `activate-error` | `life.activate` | not `loaded`; instance lost | the part: rate, block size, width, layout, or the setting as a whole (`activation-part`), with the `rollback` it left | the plugin's answer was invalid, or the format returned an error (`activate-failed`), with the `rollback` it left |
| `deactivate-error` | `life.deactivate` | not active; instance lost | the plugin declined the deactivation; the processor comes back with the error and the instance stays `active & idle` (`fund.lifecycle#13`) | none |
| `reset-error` | `timing.reset` | not active; instance lost | none | none |
| `write-error` | `params.set` | undeclared parameter; read-only parameter; instance lost | none | none |
| `ask-error` | `params.to-text`, `parse`, `to-plain`, `from-plain`, `set-from-text` | undeclared parameter; read-only (`set-from-text`); capability absent (`parse`); instance lost | the plugin said no | an invalid reply |
| `layout-error` | `ports.propose` | a proposal the format cannot be given (topology, bus that does not exist); not `loaded`; instance lost | none (a counter-proposal is an answer) | the read-back was invalid |
| `state-error` | `state.save`, `state.load` | state of another plugin (`state.model#3`); past the size limit (`state.model#4`); instance lost | the plugin refused the bytes; the plugin has no state (`state.model#5`) | the bytes fail the host's checks |
| `duplicate-error` | `state.duplicate` | instance lost | the plugin refused the capture | the answer was invalid |
| `preset-error` | the presets facet | another instance's listing (`state.presets#1`); capability absent; instance lost | the plugin refused | an invalid reply |
| `editor-error` | `editor.open` | no such window API; already open (`editor.model#5`); instance lost | the plugin refused | none |
| `map-error` | `midimap.set` | undeclared parameter; two assignments of one (channel, source); instance lost | none | none |
| `learn-error` | `midimap.learn` | undeclared parameter; instance lost | none | none |
| `load-error` | `load.load` | blacklisted or excluded file; unknown id; hosting the format cannot have | the plugin's no at entry, create or init | a null or empty factory |
| `diagnostics-error` | `cpu-load` of `au-diagnostics` (`extensions/au-diagnostics.md`) | not active; instance lost | the unit lacks the property | none |
| `presentation-error` | `au-presentation` (`extensions/au-presentation.md`) | instance lost | the unit said no | none |
| `quality-error` | `au-render-quality` (`extensions/au-render-quality.md`) | instance lost | the unit refused | none |
| `info-error` | `au-parameter-info` (`extensions/au-parameter-info.md`) | undeclared parameter; instance lost | the unit said no | none |
| `buffers-error` | `au-buffers` (`extensions/au-buffer-allocation.md`) | no such bus; not loaded; instance lost | the unit refused | none |
| `latency-error` | `presentation-latency` (`chapters/latency-tail.md`, `timing.presentation`) | no such bus; bus not active; instance lost | the plugin said no | none |
| `mapping-error` | `add`, `remove` of `au-parameter-midi-mapping` (`extensions/au-parameter-midi-mapping.md`) | undeclared parameter; instance lost | the unit returned an error | none |
| `invalidation-error` | `refresh` of `plugin-invalidation` (`extensions/clap-plugin-invalidation.md`) | module not open | none | none |
| `converter-error` | `create`, `state`, `normalized`, `plain` of `state-converters` (`extensions/clap-plugin-state-converter.md`) | no such converter; module not open; state past the limit | the plugin's no, with its error text for `state` | none |
| `resource-error` | `collect`, `shared-files` of `resource-directory` (`extensions/clap-resource-directory.md`) | not `loaded` or `active`; instance lost | the file names no cause | a path that is not relative |
| `location-error` | `set` of `project-location` (`extensions/clap-project-location.md`) | a path that breaks `model#3`; wrong stage; instance lost | none | none |
| `curve-error` | `render` of `mini-curve-display` (`extensions/clap-mini-curve-display.md`) | not observed; instance lost | the file names no cause | more curves than room |
| `menu-error` | `context-menu` (`extensions/clap-context-menu.md`) | wrong stage; undeclared parameter; instance lost | the plugin returned false | an unbalanced submenu |
| `trigger-error` | `fire` of `triggers` (`extensions/clap-triggers.md`) | undeclared trigger; a scope part the flags do not allow; instance lost | none | none |
| `undo-error` | `undo`, `redo` of `undo` (`extensions/clap-undo.md`) | a change open; a delta past the state limit (`state.model#4`); instance lost | the plugin answered false, or cannot use the delta's format version | none |
| `webview-error` | `resource`, `post` of `webview` (`extensions/clap-webview.md`) | not open; carrier full; instance lost | the file names no cause | a resource streamed in part |

The refused cause `instance lost` is a call on a `lost` instance (`fund.lifecycle#7`); it is not the *unreached* kind `lost`, which is an instance or server that ended after the request was handed (`fund.error#5`). Every `*-error` also has the refused cause `in-request`: a call on an instance made from inside the handler of a request that instance's plugin made (`ext-vst2-file-selector.deliver#8`). `unreached` in each is `fund.error#5`; `load-error`'s *unavailable* causes are in
`load.load#4`. A learn replaced by a newer one completes with none
(`midimap.learn#3`): a cancelled learn is not an error.
