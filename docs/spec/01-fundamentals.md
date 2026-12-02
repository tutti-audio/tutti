# 1. Fundamentals

Status: draft. Where the code and this chapter disagree, the chapter says so in a
"Differences from the code today" section and never smooths it over.

This chapter fixes once what every concept chapter relies on: parties, contexts,
identity, the object model and lifecycle, capability, errors and failure, waiting,
wanted and applied, notices to the app, counters, hosting, the real-time contract,
ordering, state, and versions.

## 1.1 Parties

- **App**: decides policy (what to load, how to answer a plugin's request, what to do on
  a failure) and runs the work it asks for.
- **Host**: owns every record about an instance (wanted, applied, lost), drives its
  lifecycle, and is the only party that calls it. `fund.parties#1`
- **Plugin**: one instance. Untrusted: it may refuse, lie, panic, hang or crash.
- **Format mapping**: one format's mapping onto this spec.
- **Hosting**: in process (in the app's process) or out of process (in a server).
- **Server**: the process that hosts an out-of-process instance. It is part of the host:
  a refusal by the server is the host's.

The parts of the implementation that hold each party are in "Differences from the code
today" (§1.17).

## 1.2 Contexts

| id | context | what it is |
|---|---|---|
| `fund.context#1` | `main` | the OS main thread of the app's process |
| `fund.context#2` | `control` | any app thread other than the audio thread; `main` is one |
| `fund.context#3` | `audio` | the thread that holds an instance's processor |
| `fund.context#4` | `any` | any thread of the app's process, `audio` included |
| `fund.context#5` | `server-main`, `server-audio` | the server's event-loop thread and render thread |

6. The app calls a **main pump** on `main` regularly. Work only `main` may do, asked for
   from another context, is queued to `main` and done at the next pump; the asking
   thread never blocks on it (`fund.wait#1`). `fund.context#6`
7. An operation tagged `control` may be called from `main`. An operation tagged `main`
   requires proof the caller is on `main`; how the proof is carried is the language
   binding's choice. `fund.context#7`
8. An instance's processor is held by one thread at a time, and only that thread calls
   it. `fund.context#8`
8a. A format's helper-thread entry (CLAP's thread-pool `exec`) is called by the render's
   helpers, for the span of one request, while the claim holder is inside the processing
   call that requested them; it is the one call into a plugin made by a thread that does
   not hold the claim, and it is the thread pool's (`services.pool#1`-`#3`).
   `fund.context#12`
9. Every callback a plugin can make has an allowed context, stated in its format mapping
   from the format's spec: where the format tags the callback with a thread or a stage,
   that tag is the allowed context, and a callback is never taken to be `main`-confined
   for want of a tag. A callback the format confines to the main thread that
   arrives on another thread is counted, by instance. If the host's part of it is only
   to record a request or queue an edit that `main` serves, the request is kept. If it
   must do work or answer a value on the calling thread, it is not run and answers the
   format's documented "not available" answer. Main-confined work never runs on another
   thread. A callback whose allowed context is `audio` or `any` is served where it
   arrives. `fund.context#9`
10. A host service a format offers to plugins never makes `audio` take a lock, allocate,
    make a system wait, or wait for a thread that may be asleep (`fund.rt#1`); a format
    service that requires one of these is not offered, and its mapping row says so.
    Joining tasks that are already running on the render's own helpers is not such a
    wait: it is the join the parallel render makes. `fund.context#10`
11. A host callback may arrive from inside any call the host makes into the plugin, on
    the same thread, and no host callback takes a lock that a host-to-plugin call holds.
    `fund.context#11`

*Note.* CLAP's headers state these re-entries: during `activate` the plugin may call the
host methods marked `[being-activated]` (`plugin.h`, `latency.h`); `get_extension` may be
called within `init` (`plugin.h`, `host.h`); a plugin that asked for a restart with
`request_restart` calls `rescan` (note ports; parameters, `CLAP_PARAM_RESCAN_ALL`) when the
host calls `deactivate`, so a rescan arrives inside `deactivate` and is served there
(`note-ports.h`, `params.h`, `host.h`; `life.clap#2`). CLAP's other re-entries (a rescan
inside a state load, a timer registered inside a timer call) are the format's practice,
not its header's word.

*Note.* A plugin's own parameter edits arriving off `main` (e.g. a VST3 `performEdit` from
a plugin thread) are kept and counted as `fund.context#9` states; the Parameters chapter
checks each format.

*Note.* Plugins call back from the audio thread by design in several formats (VST2's
time and process-level queries, AU's transport callbacks, CLAP's `[thread-safe]`
requests); those are `audio` or `any` callbacks under #9, not refusals.

*Note.* The CLAP thread pool is offered through the render's own helpers
(`services.pool#1`).

## 1.3 Identity

1. A catalog entry has an id made of its format and the format's own plugin id
   (e.g. a VST3 class id, a CLAP plugin id). It is stable while the file and the
   plugin's id are. `fund.identity#1`
2. An instance has an id unique within the app's process for its lifetime. A reloaded
   instance (after `lost`, or a swap) is a new instance. `fund.identity#2`
3. A parameter is named by `param-id`, the id the plugin declares; it is stable across
   saves and reloads as far as the plugin keeps its ids. A declaration change (a rescan)
   is reported (`fund.notice`). `fund.identity#3`
4. A bus is named by its direction and index in the instance's current layout.
   `fund.identity#4`

## 1.4 Objects and lifecycle

```wit
resource catalog-entry;   // a described plugin, before any load
resource plugin;          // one loaded instance, as the app holds it
resource processor;       // the realtime half of an active instance
resource controller;      // the main-thread half of an active instance
```

1. Describing a catalog entry never activates a plugin. Its description holds identity,
   name, vendor, version, class, editor presence (present, absent, unknown) and figures
   a probe measured. `fund.lifecycle#1`
2. The **activation setting** is one value: sample rate, longest block, sample width,
   render mode, and an optional fixed block size. `fund.lifecycle#2`
3. Activation splits an instance into a processor and a controller; deactivation rejoins
   them. After a transition the halves or instance it started from are invalid: a use of them is
   refused (a language binding may make such a use unwritable).
   `fund.lifecycle#3`

### Stages

| id | stage | meaning | enters by | leaves by |
|---|---|---|---|---|
| `fund.lifecycle#4` | `loaded` | created and initialised in its format; not split | a load; a deactivation; a declined activation | activate; close; lost |
| `fund.lifecycle#5` | `active & idle` | split; not processing | activate; stop | start; deactivate; lost |
| `fund.lifecycle#6` | `active & processing` | the processor renders | start | stop; deactivate (implies stop); lost |
| `fund.lifecycle#7` | `lost` | can no longer be called | a panic in host code holding the instance, a server's death, an activation that fails and cannot hand the instance back | nothing |

8. A format's own initialisation (CLAP `init`; VST3 `initialize` and connecting component
   and controller; for AU, creating the instance) is part of the load; a failed
   initialisation fails the load (the plugin's no is *declined*, `load.load#4`), never an activation. AU's `AudioUnitInitialize`,
   which needs rate, stream format and maximum frames set first, is the activation.
   `fund.lifecycle#8`
9. `start` and `stop` run in the context that holds the processor (`fund.context#8`).
   A format with no such call maps them to nothing (AU; VST2 where its optional opcodes
   are absent); a format whose start can decline (CLAP `start_processing`) leaves the
   instance `idle` and reports it. A reset leaves the stage as it found it: the host
   starts processing only where the instance is not processing, so no start follows a
   reset that left it processing. `fund.lifecycle#9`
9a. Deactivation first stops a processing instance where it is held, then hands the
   processor back to `main`, then deactivates. `fund.lifecycle#18`
10. `loaded` carries the last declined activation, if any: the setting the plugin declined
    and why. `fund.lifecycle#10`
11. When an activation is declined, the host activates again with the setting the plugin
    last accepted, and the activation's error (`life.activate`) reports one of: inactive
    (stage `loaded`), rolled back (stage `active & idle`), rollback declined (stage
    `loaded`), or lost (stage `lost`, where the format cannot hand the instance back).
    `fund.lifecycle#11`
12. Some parts of the setting can be told to an active instance (a new rate, a new render
    mode) where the format and the plugin accept it; the plugin's answer decides, and a
    part it declines live costs a deactivate and an activate. Every other change costs a
    deactivate and an activate. A live change keeps the stage and raises the notice `fund.setting-changed`.
    `fund.lifecycle#12`
13. A deactivation a format lets the plugin decline (a format whose deactivate returns a
    result) hands both halves back intact, in stage `active & idle`, and the error says
    so (`life.deactivate`); where the format's deactivate cannot fail (CLAP), the mapping
    row says N/A with the header's citation. `fund.lifecycle#13`
14. A plugin may ask to be restarted, rebuilt, reloaded or started; the host decides when,
    never on `audio`. The host's restart is `life.restart` and a replacement after a loss is
    `load.reload` (chapters/lifecycle.md, chapters/loading.md). `fund.lifecycle#14`
15. A transition depends only on the instance's stage and the event that causes it; the
    host performs each effect the transition names in the context the effect names.
    `fund.lifecycle#15`
16. An instance is closed when its last owner releases it: the host stops, deactivates
    and destroys it on `main`, never on `audio`, and every question still unanswered
    completes as *unreached: lost*. `fund.lifecycle#16`
17. The host never frees a processor on `audio`. `fund.lifecycle#17`

*Note.* Formats differ in what the setting can carry: CLAP takes a minimum and maximum
block size (a fixed block size is native there and a host adapter elsewhere) and chooses
sample width per port; VST3 sets width and process mode at setup; VST2 has no call that
tells the render mode (the plugin asks the host). Each is a mapping row in the Lifecycle
chapter (`life` §4; the render mode in `timing` §6).

*Note.* The items of a numbered list in §1.4 are in reading order; their ids are fixed and
need not run in that order (`fund.lifecycle#18` follows `#9`).

*Note.* This stage model is the model the code moves to. The stages are a model change
from the code: `lost` replaces the code's poisoned stage, a refusal is `loaded` plus the
last declined activation (#10), and `active` gains the idle/processing sub-stage. Where
the format cannot hand the instance back after a declined activation, that case is `lost`
(#7), not an empty value. The code's names are in §1.17.

*Note* (`life.model#2`). CLAP's `stop_processing` is `[audio-thread]`;
when no render runs, a host thread that is not `main` holds the claim and makes the call
(`fund.lifecycle#9`, `#18`).

*Note.* Render mode stays two-valued (`fund.rt#8`); VST3's `kPrefetch` is
`tutti.ext.vst3.prefetch`, **Missing**.

## 1.5 Capability

### Tiers

| id | tier | varies by | learned | stated as |
|---|---|---|---|---|
| `fund.capability#1` | target | OS, architecture | at build | an "available on" line |
| `fund.capability#2` | format | the format | fixed | the format-mapping row: Mapped, N/A (citing the format spec), Missing |
| `fund.capability#3` | instance | the instance | at description, load or activation (stated per capability) | a capability value |
| `fund.capability#4` | limit | the instance | with description or load | a number, with the minimum the host guarantees |

### The capability value

```wit
variant capability-answer { supported, declined, not-expressible, unknown }
```

5. `supported`: the plugin said yes. `declined`: the plugin was asked and said no.
   `not-expressible`: the format has no way to say it (every instance of that format
   answers this). `unknown`: the format can only answer advisorily or not at all, and
   did not say yes or no. `fund.capability#5`
6. Each format mapping states, per capability, its query kind: *authoritative* (the
   answer is the plugin's, e.g. CLAP `get_extension`, VST3 `queryInterface`, AU property
   info, read before `AudioUnitInitialize` where the property requires it; VST2's
   `effFlagsProgramChunks` or editor flag), *advisory* (VST2 `canDo`, which may answer
   "don't know") or *none*; and which of the four values that format can ever give.
   `fund.capability#6`
7. An operation that needs a capability names it. It is refused, by a named error,
   when the answer is `declined` or `not-expressible`. When the answer is `unknown`,
   the host attempts it and the plugin's own answer decides (success, or *declined*).
   `fund.capability#7`
8. A capability names one ability; a finer question (a CLAP GUI API, whether a view can
   resize) is its own capability. Each capability's line states the point it is learned:
   description, load, activation, or an operation (opening an editor). From that point
   the app can read it before the operation that needs it. A capability that can change
   (with an activation, a layout) says when, and its change is a notice.
   `fund.capability#8`
9. No operation answers success unless the capability is `supported`, or it was
   `unknown` and the plugin's own answer was success. A fact the host tells an instance
   that cannot receive it is reported as not delivered. `fund.capability#9`
10. An event a plugin raises needs no capability: an instance that cannot raise it never
    does, and the mapping rows say which formats can. `fund.capability#10`
11. A capability an instance reports is the same in both hostings, except where a
    difference is stated as a hosting difference (`fund.hosting#2`). `fund.capability#11`

### Facets

12. An ability the app uses is reached through a **facet**: an object the instance
    offers only when the ability's answer is `supported` or `unknown`. Asking for it
    otherwise answers its absence, `declined` or `not-expressible`. The operations that
    need the ability belong to the facet, never to the plugin handle. `fund.capability#12`
13. A facet states its certainty (`supported` or `unknown`); an operation on an `unknown`
    facet may come back *declined* by the plugin. `fund.capability#13`
14. An ability learned at an operation is a facet of that operation's result (editor
    scale is a facet of the open editor, not of the plugin). `fund.capability#14`
15. A capability index reads every facet's answer at once, without obtaining facets.
    `fund.capability#15`
16. When an instance withdraws an ability, a notice is raised, and an operation on a
    facet obtained before the withdrawal is refused as *withdrawn*. `fund.capability#16`
17. What the host sends an instance each block (transport, sequencer context,
    automation, note expression) is the host's own gating, not a capability the app
    reads. `fund.capability#17`
18. A choice made at activation (sample width) is not a facet: the instance offers the
    values it accepts, and the activation setting chooses one. `fund.capability#18`
19. A concept only one format has is a spec extension `tutti.ext.<format>.<name>`,
    reached as a facet the host implements in both hostings; when a second format gains
    it, it becomes a neutral chapter. The spec defines no escape hatch to the
    format-level object. `fund.capability#19`

*Note.* The code reads one ability in several places; facets and the capability index
replace them (§1.17).

*Note.* Under #12 no ability is discovered by a call on the handle. Each ability the
code found missing only at the call (plugin MIDI learn, presets, the app's MIDI map,
floating editor, editor scale, automation state, track info) is settled in its chapter
against #8 and #9: plugin MIDI
learn in `tutti.ext.vst3.midi-learn` and `tutti.ext.au.hot-map` (`ext-vst3-midi-learn#1`,
`ext-au-hot-map#1`), presets in `state.presets#1`-`#5`, the app's MIDI map in
`midimap.set#1`, floating editor and editor scale in `editor.model#1` and `#3`, automation
state in `params.automation#1`, track info in `services.track#1`.

*Note.* No escape hatch; format-only concepts are spec extensions.

## 1.6 Errors

### The failure rule

1. A call that names an object that does not exist fails at the call with a named error;
   never later, never as a default. `fund.error#1`
2. Every refusal names its cause; no misuse by the app is undefined. `fund.error#2`
3. A conversion between errors keeps the cause; no distinct cause maps to a catch-all.
   `fund.error#3`

### Classes

Every error value belongs to exactly one class, given by a total function from error to
class that a language binding makes available. The host includes the server. The class
follows from two observations: was the request handed to the plugin, and did an answer
come back.

| id | class | handed to the plugin? | answer? | meaning |
|---|---|---|---|---|
| `fund.error#4` | **refused** | no, by the host's decision | — | unknown id, read-only, wrong stage (a `lost` instance included), an operation whose capability answer is `declined` or `not-expressible` (`fund.capability#7`; the answer is a capability value, not this class), a host limit, a full carrier (retry is reasonable), a server-side check |
| `fund.error#5` | **unreached** | no, because delivery failed; or yes, with no answer | no | *unavailable* (the module, process or connection could not be reached: missing file, load failure, wrong architecture, spawn or connect failure, write error), *stalled* (deadline passed after handing; it may still take effect), *lost* (the instance or its server ended after handing) |
| `fund.error#6` | **declined** | yes | negative | the plugin was asked and said no |
| `fund.error#7` | **failed** | yes | invalid | an answer came and the host found it invalid (malformed reply, a state blob that fails the host's checks) |

Edge cases:

| id | case | class |
|---|---|---|
| `fund.error#8` | carrier full | refused (nothing sent) |
| `fund.error#9` | server dies with a request outstanding | unreached: lost |
| `fund.error#13` | a call on an instance already `lost` | refused (wrong stage) |
| `fund.error#16` | an operation on a facet whose ability was withdrawn | refused (withdrawn) |
| `fund.error#14` | the server refuses before handing (stage, limit) | refused |
| `fund.error#15` | an in-process plugin call that never returns | no error: the calling thread is held, as by a crash in process (`fund.failure#4`); nothing contains it |
| `fund.error#10` | host code panics holding the instance during a call | unreached: lost; the instance is `lost` |
| `fund.error#11` | a limit the host imposes | refused when checked before handing (a size); unreached: stalled when a deadline passes after handing; never declined |
| `fund.error#12` | the app drops a question before its answer | no error; the request may still take effect, and the host says so where it states the operation |

*Note.* The code's catch-all error strings and its IPC error that mixes the four
classes are replaced by the glossary's `*-error` types over the four classes, each with
its named causes (§1.17).

## 1.7 Plugin misbehaviour

1. Every callback a plugin makes runs under a panic guard in host code: a panic is
   counted in `fund.callback-panics` and the callback answers as `fund.context#9` states.
   `fund.failure#1`
2. A panic in host code during a lifecycle call (activate, deactivate, rebuild) moves the
   instance to `lost`. `fund.failure#2`
3. A panic in host code on `audio` while it holds the instance moves the instance to
   `lost`; the block renders silence and is counted in `fund.silent-blocks`. `fund.failure#3`
4. In process, a crash in plugin code (not a panic in host code) takes the app's
   process; nothing contains it. Out of process, a crash, exit or end of the server moves
   the instance to `lost` with its cause. `fund.failure#4`
5. The host decides liveness from two readings: the time since the last answered request
   and the number of consecutive unanswered blocks, observed over a window, with the
   current time passed in. The thresholds are the app's. One late block is not a death;
   the verdict, once reached, is kept. `fund.failure#5`
6. The host offers those two readings (time since the last answered request, consecutive
   unanswered blocks) and an operation that ends a served instance with a stated reason;
   whether a hang ends it is the app's policy. `fund.failure#6`
7. Recovery is the app's composition: the host offers a load of a new instance with the
   last good state of a lost one and reports each attempt's outcome; while the app
   recovers, the instance's place in the graph renders silence. `fund.failure#7`
8. Process isolation contains crashes and hangs only; it is not a security boundary.
   `fund.failure#8`

*Note.* The session layer supplies a default recovery and hang policy; the app may
replace or disable it.

## 1.8 Waiting

1. No host operation blocks the calling thread waiting for another thread or process.
   (In process, a call runs plugin code on the calling thread; that is not waiting.)
   A question returns
   an answer filled later (`future<result<T, E>>`); an answer whose hosting ended
   unanswered completes as *unreached: lost*. `fund.wait#1`
2. A wait that ends only on time is a value polled with the current time, which offers
   its deadline. `fund.wait#2`
3. Every question out of process has a deadline set by the hosting; a deadline passed
   completes as *unreached: stalled*. In process, a question that needs `main` completes
   at the next main pump. `fund.wait#3`

*Note.* Six round-trips the code makes blocking (presets, current preset, wiring,
the app's MIDI map, plugin MIDI learn, announcing the render mode) are each an answer
under #1: presets and the current preset (`state.presets#1`,
`state.presets#3`), wiring (the bus list read, `ports.read#1`), the app's MIDI map
(`midimap.set#2`), plugin MIDI learn (`ext-vst3-midi-learn#2`, `ext-au-hot-map#2`),
announcing the render mode (`timing.mode#2`). Loading a preset was already one.

*Note* (`services.pump#5`). In process, a question that needs `main` completes at
the next pump (#3); the host's deferral of it is bounded and counted, so an app that never
pumps cannot grow it without limit.

## 1.9 Wanted and applied

1. **Wanted** is one record per value on the host's side, read without asking the plugin.
   A read answers `applied(value)` when nothing newer is wanted, else
   `pending(wanted, applied)`. `fund.wanted#1`
2. **Carriers.** A level (a parameter value, a bus's activation, a mode) is carried latest-per-key: a
   newer write replaces an older one the plugin has not taken; there is no queue. A
   level the carrier loses is sent again from the wanted record. A command or a timed
   stream is carried in order by a carrier that refuses at the call (`fund.error#8`) or
   counts what it drops. A carrier never waits. `fund.wanted#2`
3. **Applied** is a generation taken at the write, compared with the newest generation
   the processor path has taken. The holder of the processor publishes it after the
   plugin's call that took the value has returned; out of process the client publishes
   it when the server reports the block (or flush) that handed the value to the plugin.
   It is never read off the carrier. `fund.wanted#3`
4. A format with separate processor and controller parameter paths (VST3) is written on
   both; applied follows the processor path only. `fund.wanted#4`
5. A level the plugin declines is given up with a named notice, once. An answer that says
   a write was applied never covers one that was lost. `fund.wanted#5`
6. **Epochs.** A state or preset load ends an epoch: every write made before it is stale
   and is never sent after it. Where a format allows the load during processing, the
   last block of the old epoch is the last one that started before the load was handed
   to the plugin. `fund.wanted#6`
7. **A read or a save states what is not yet applied** beside its result, and a load
   replays it after the bytes. Neither waits for a carrier. `fund.wanted#7`
8. While no block runs, applied may stay owed. In `active & idle`, where a format can
   take values without processing (CLAP flush, VST3 a flush call of `process`), the host
   flushes them through the processor, on the thread that holds the claim
   (`life.model#2`); the flush call is the format's (`life` §4, row "idle flush").
   `fund.wanted#8`
9. In `loaded` there is no processor. A write is applied through the format's
   non-processing path where it has one (CLAP `params.flush` on `main`; AU and VST2 set
   calls), the mark published when that call returns; otherwise (VST3) it stays wanted
   and is carried to the first block after activation. `fund.wanted#9`

*Note.* A plugin's own edits reach the host as reported events and the record follows
them; the window between a plugin-made change and its report is inherent to every format
and is stated in Parameters.

*Note* (`life.model#2`). While no render runs, the host holds the
claim on a thread of its own and flushes there (#8). Whether the code does is checked
against `life.model#2`.

## 1.10 Notices to the app

1. What a plugin raises (a request, a change of its own) and what the host observes (a
   death, a refusal, a latency change) reach the app as notices. `fund.notice#1`
2. Notices of one instance reach the app in the order they arose, on `control`, never on
   `audio`; the app reads them at its own pace. `fund.notice#2`
3. A slow app never blocks a plugin or `audio`: notices are bounded, and what overflows
   is counted in `fund.notices-dropped`; a level notice (a latency, a declaration change)
   is coalesced to its latest, never lost. A command notice is never dropped within its
   bound: where the stream gives commands a reserve (`params.edit#1`), a command refused
   past it is counted and repaired. `fund.notice#3`

Notices this chapter's statements raise. Each chapter lists its own in its Notices table.

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `fund.notice#4` | `fund.setting-changed` | a live change of part of the activation setting took effect (`fund.lifecycle#12`) | coalesced level |
| `fund.notice#5` | `fund.level-declined` | the plugin declined a wanted level; the level is given up (`fund.wanted#5`) | ordered, once per declined level |
| `fund.notice#6` | `fund.capability-changed` | a capability's answer changed with an activation or a layout (`fund.capability#8`) | coalesced level |
| `fund.notice#7` | `fund.capability-withdrawn` | an instance withdrew an ability (`fund.capability#16`) | ordered |
| `fund.notice#8` | `params.rescanned` | a parameter declaration changed (`fund.identity#3`); defined in Parameters | coalesced level |
| `fund.notice#9` | `life.lost` | the instance is `lost` (`fund.failure#2`-`#4`); defined in Lifecycle | ordered |

## 1.11 Counters

1. A counter is monotone, saturating, never reset on read, typed by what it counts
   (losses, calls, blocks, chunks), and readable from any thread without blocking.
   `fund.counter#1`
2. "Count in C" in a step means C is such a counter, named in the chapter's counter
   index. `fund.counter#2`

Counters this chapter's statements name. Each chapter lists its own in its Counters table.

| id | counter | counts |
|---|---|---|
| `fund.counter#3` | `fund.off-context-calls` | callbacks that arrived off their allowed context, by instance (`fund.context#9`) |
| `fund.counter#4` | `fund.callback-panics` | panics caught in a callback a plugin made (`fund.failure#1`) |
| `fund.counter#5` | `fund.silent-blocks` | blocks that rendered silence for want of a processor or after a loss, except a block silenced by a restart, which only `life.restart-silent-blocks` counts, and a block silenced by a held claim, which only `process.claim-busy-blocks` counts (`fund.rt#4`, `fund.failure#3`) |
| `fund.counter#6` | `fund.failed-blocks` | blocks the plugin failed (`fund.rt#4`) |
| `fund.counter#7` | `fund.rt-refused-pushes` | pushes refused past a capacity fixed before rendering, where no chapter counter applies (`fund.rt#2`) |
| `fund.counter#8` | *Retired: `fund.rt-cut-events`* | events cut from a full buffer are counted in the counter of the chapter that owns the buffer (`fund.rt#6`, `notes.deliver#5`) |
| `fund.counter#9` | `fund.non-finite-blocks` | blocks in which a non-finite output sample was replaced (`fund.rt#5`) |
| `fund.counter#10` | `fund.notices-dropped` | notices dropped at a full bound (`fund.notice#3`) |

## 1.12 Hosting

1. Every normative statement holds in both hostings, unless its tag carries a hosting
   condition (`in-process`, `out-of-process`) or a format's mapping row marks that
   hosting N/A for the format (`fund.hosting#3`). `fund.hosting#1`
2. A difference the process boundary forces is part of the operation's statement: an
   answer filled later where in process it could be immediate; an error that may be
   *unreached*; an operation available in one hosting only. Each is stated with the
   operation, never only in a note. `fund.hosting#2`
3. Which hostings a format can use is a format-tier fact; a load in a hosting the format
   cannot use is refused by name. `fund.hosting#3`
4. The app chooses the hosting per load, or leaves it to the host's default per format.
   `fund.hosting#4`
5. Loading in process is work the app runs on `main`. Loading out of process is an
   answer the app awaits from any thread; releasing it before it finishes closes the
   instance and ends its server. `fund.hosting#5`
6. Out of process, audio crosses in chunks; the latency the hosting adds is reported
   beside the plugin's (`timing.model#1`: `plugin` excludes it); the deadline for a chunk
   is its block's, and a chunk not answered by it renders silence and is counted in
   `process.late-chunks`. `fund.hosting#6`
7. Instances are independent: out of process, the end of one server never affects
   another instance. In process there is no such guarantee (`fund.failure#4`).
   `fund.hosting#7`
8. An out-of-process instance answers every sample width it could process, as an
   in-process instance does, and not only the width its load settled on; the answer
   stays correct until a reload. `fund.hosting#8`

*Note.* Today: one server per out-of-process instance; VST2 is in process only. The
out-of-process editor is `editor.hosting#1`-`#3`.

*Note.* The parity of #1 needs every contract case run in both hostings; §1.17 says what
runs today.

## 1.13 The real-time contract

1. On `audio` the host does not allocate, free, lock, wait or log, and calls only
   operations this spec marks real-time safe. `fund.rt#1`
2. Every collection `audio` fills has a capacity fixed before rendering; a push past it
   is refused, or thinned or displaced by a rule the chapter states (`params.deliver#4`,
   `notes.deliver#5`); it is always counted in `fund.rt-refused-pushes` or the chapter's
   own counter. `fund.rt#2`
3. Every loop on `audio` has a bound fixed before rendering. `fund.rt#3`
4. A block with no processor in hand renders silence and is counted in
   `fund.silent-blocks`, except a block silenced by a restart, which is counted once, in
   `life.restart-silent-blocks` (`life.restart#2`), and a block silenced by a held claim,
   counted once, in `process.claim-busy-blocks` (`process.block#10`); a block the plugin failed is counted in `fund.failed-blocks`.
   `fund.rt#4`
5. Non-finite samples in a plugin's output are replaced by silence, and the block is
   counted once in `fund.non-finite-blocks`. `fund.rt#5`
6. Where an event buffer must be cut, the host keeps a note-off, which takes the place of
   a held note-on where the buffer is full (`notes.deliver#5`), cuts the rest in frame
   order, and counts what it cut in the owning chapter's counter (`notes.deliver#5`).
   `fund.rt#6`
7. Errors built on `audio` are constant values. `fund.rt#7`
8. Render mode is realtime or offline; offline, a plugin may take longer per block and
   the host may wait. How the mode reaches the plugin is a format-mapping row.
   `fund.rt#8`
9. An event's time within a block is a frame offset from the block's start, at the
   activation's sample rate. `fund.rt#9`

## 1.14 Ordering

1. Commands to one instance from one thread take effect in the order made; levels
   coalesce (`fund.wanted#2`) and the newest wins. `fund.order#1`
2. Requests from a plugin reach the app in the order the plugin made them.
   `fund.order#2`
3. Writes before a state or preset load are stale after it (`fund.wanted#6`); writes
   after it apply after it. `fund.order#3`
4. Nothing orders operations on different instances. `fund.order#4`

## 1.15 State

1. A plugin's state is bytes the plugin owns; the host never interprets or versions
   them. A saved state is those bytes plus what was not yet applied (`fund.wanted#7`).
   `fund.state#1`
2. The host's envelope around the bytes is versioned by the host. `fund.state#2`
3. The app chooses where state is stored and in what format; the host offers no file
   of its own. `fund.state#3`

## 1.16 Versions

1. The spec has a version; `[since X]` names it. `fund.version#1`
2. The wire between host and server has its own version, carried in the server's first
   message; any difference fails the connection by name. There is no negotiation: the
   host and server ship together. `fund.version#2`

## 1.17 Differences from the code today

- A host callback made from inside a host-to-plugin call (`fund.context#11`): CLAP's
  timer list lock during `on_timer` is unverified; the other re-entries are served in
  part.
- Stages: the code's stage type is `Stage::{Loaded, Active, Refused{rate}, Poisoned}`;
  this spec renames `Poisoned` to `lost`, folds `Refused` into `loaded` plus the last
  declined activation, and adds the idle/processing sub-stage. A declined activation
  hands the instance back as an option that is empty only for AU.
- Capability: `Features` ("capability and want collapse to one bit") plus a `probed`
  mask; `RenderModeSupport`, `PresetSupport` and `has_editor` are second readings of one
  ability. Calls that found a missing capability at the call: plugin MIDI learn and
  presets (`Unsupported`), the app's MIDI map (a default answer), floating editor and
  editor scale (refusals), automation state (`false`), track info (`Ok`, the value
  dropped, for VST2 and AU).
- Errors: string catch-alls in the per-instance error (`State`, `Process`, `Other`); the
  IPC error mixes the four classes.
- Waiting: `PluginHandle` documents six blocking round-trips as a deliberate choice (5 s
  out of process, 2 s waiting for a main tick in process); `load_preset` was already a
  future.
- Hosting parity: the contract's `hostings = [..]` list proves a format is hostable both
  ways (a compile-time marker check and `check-hosting`) and runs every case in process;
  out of process runs only a subset (`tests/server.rs`: mode, transcript, parameter).
- Sample width (`fund.hosting#8`): an out-of-process instance answers the width its load
  settled on until a reload, not every width it could process; the code does not yet meet
  the statement.
- Vocabulary and pure lifecycle: tutti-plugin-types. Format mappings:
  tutti-{clap,vst3,au,vst2}-host over the -ffi crates. Format-generic hosting:
  tutti-plugin-host. Process edge: tutti-plugin-ipc, tutti-plugin-server. Assembly:
  tutti-plugin, tutti-plugin-db. App surface: tutti-session.
