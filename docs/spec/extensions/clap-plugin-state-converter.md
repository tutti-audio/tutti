# Extension `tutti.ext.clap.plugin-state-converter`

Status: draft. Short name: `ext-clap-plugin-state-converter`.
Format: CLAP only (`clap.plugin-state-converter-factory/1`; draft in CLAP 1.2.10,
`factory/draft/plugin-state-converter.h`, with `universal-plugin-id.h`). It is a factory of
the module, not an extension of an instance. VST3's `IPluginCompatibility` and
`moduleinfo.json` serve the same purpose (`load` §6, row "replaces", **Missing**) with a
list of old class ids and no stream converter; this file stays an extension and is promoted
to `load` if a second format has a converter.

The neutral rule it serves is `load.replace#1`: the replacement converts the old state. This
file states the CLAP mapping and does not restate it.

## 1. Model

```wit
record universal-plugin-id { abi: string, id: string }   // the header's pair, verbatim
record converter-descriptor {
  clap-version: tuple<u32, u32, u32>,          // major, minor, revision, as the header's clap_version
  id: string, name: string,
  vendor: option<string>, version: option<string>, description: option<string>,
  source: universal-plugin-id, destination: universal-plugin-id,
}
variant converter-error {
  refused(converter-refused), unreached(unreached), declined(converter-declined),
}
enum converter-refused { no-such-converter, module-not-open, state-too-large }
record converter-declined { message: option<string> }   // the plugin's error text, verbatim

// facet of a CLAP catalog entry's file:
//   clap-plugin-state-converter: func() -> result<state-converters, absent>
resource state-converters {
  list: func() -> list<converter-descriptor>;                          // from the host's record
  create: func(id: string) -> future<result<state-converter, converter-error>>;
}
resource state-converter {
  state: func(old: plugin-state) -> future<result<plugin-state, converter-error>>;
  normalized: func(param: param-id, value: normalized)
                -> future<result<tuple<param-id, normalized>, converter-error>>;
  plain: func(param: param-id, value: f64)
                -> future<result<tuple<param-id, f64>, converter-error>>;
}
```

1. The facet exists for the entries of a module whose `get_factory` answers
   `clap.plugin-state-converter-factory/1`; for any other module of CLAP it is absent as
   `declined`, for any other format as `not-expressible`.
   `ext-clap-plugin-state-converter.model#1`
2. A converter turns the state of a source plugin into a state of a destination plugin, and
   the source's parameter values into the destination's, so that the destination replaces
   the source: between plugin formats, between versions of one plugin, or from a plugin
   that is no longer kept. (plugin-state-converter.h) `ext-clap-plugin-state-converter.model#2`
3. The descriptors are read once at describe, with `count` and `get_descriptor`, and kept as
   the host's record; a descriptor whose `id` or `name` (mandatory) is null, whose
   `clap-version` has a major below 1 (version.h: such a version "isn't compatible"), or
   that the plugin answers as null, is not listed and is counted in
   `ext-clap-plugin-state-converter.dropped`. `ext-clap-plugin-state-converter.model#3`
4. `source` and `destination` are the header's universal ids, kept verbatim. One whose `abi`
   is `clap`, `vst3`, `vst2` or `au` names a `plugin-id` by the header's rules: the CLAP id
   as is, an AU triple as `type:subt:manu`, a VST2 id as a signed 32-bit integer, a VST3
   class id as a UUID. Any other `abi` names no entry and resolves as `missing`.
   (universal-plugin-id.h) `ext-clap-plugin-state-converter.model#4`
5. A converter whose destination is an entry of the same module adds its source, as a
   `plugin-id`, to that entry's `replaces` (`load.describe#2`); a source the host cannot name
   (`model#4`) adds none. The app's request to resolve through it is `load.replace#1`.
   `ext-clap-plugin-state-converter.model#5`
6. The converted state is a value of the destination plugin, in the form `state.load` and an
   initial state take; the host loads nothing itself (`load.load#3`).
   `ext-clap-plugin-state-converter.model#6`

## 2. Operations

```
list                       [app -> host, control]    // answers from the host's record
create                     [app -> host, control]    and  [host -> plugin, control]   (CLAP: [thread-safe])
state, normalized, plain   [app -> host, control]    and  [host -> plugin, control]   (CLAP: [thread-safe])
```

control:
1. If `id` is not in the list, `create` refuses with `no-such-converter`; if the module is
   not open (`load.module#1`), with `module-not-open`; neither calls the plugin.
   `ext-clap-plugin-state-converter.op#1`
2. `create` calls the factory once. A null answer is the plugin's no: *declined*.
   `ext-clap-plugin-state-converter.op#2`
3. `state` gives the plugin the old state as the format's read stream and takes the new one
   from its write stream, whose rules are `state.clap#1` and `#2`. A state past the host's
   limit (`state.model#4`) is refused as `state-too-large`, before or while it is written.
   `ext-clap-plugin-state-converter.op#3`
4. A false answer from `state`, `normalized` or `plain` is *declined*. The text the plugin
   left in the error buffer, read to the buffer's end at most, is kept verbatim in the
   error for `state` and none for the others. `ext-clap-plugin-state-converter.op#4`
5. A parameter conversion names the destination's parameter and value; the host does not
   check that the destination declares the parameter, because it has no instance to ask: the
   app does, when it writes the value (`params.set#1`). `ext-clap-plugin-state-converter.op#5`
6. No call of the factory or of a converter is made on `audio`; the calls are
   `[thread-safe]` and the host makes them under `amb#4`.
   `ext-clap-plugin-state-converter.op#6`
7. Releasing a converter calls `destroy` once, after any call of it has returned. A
   converter never outlives its module: the module's exit waits for it (`load.module#1`).
   `ext-clap-plugin-state-converter.op#7`
8. Releasing an answer does not undo the call (`fund.wait#1`).
   `ext-clap-plugin-state-converter.op#8`

## 3. Format obligations

1. A converter's `destroy` is called to free it; the descriptor is not freed.
   (plugin-state-converter.h) `ext-clap-plugin-state-converter.header#1`
2. `create` returns null in case of error; `get_descriptor` returns null in case of error.
   (plugin-state-converter.h) `ext-clap-plugin-state-converter.header#2`
3. `count`, `get_descriptor`, `create`, `convert_state`, `convert_normalized_value` and
   `convert_plain_value` are `[thread-safe]`. (plugin-state-converter.h)
   `ext-clap-plugin-state-converter.header#3`
4. `convert_state` is given an error buffer of the size it states, for a null-terminated
   message "which can be displayed to the user". (plugin-state-converter.h)
   `ext-clap-plugin-state-converter.header#4`
5. The id and the name of a descriptor are mandatory. (plugin-state-converter.h)
   `ext-clap-plugin-state-converter.header#5`
6. The universal id's `abi` is lowercase and null-terminated. (universal-plugin-id.h)
   `ext-clap-plugin-state-converter.header#6`
7. A descriptor carries the `clap_version` it was built against, and a version with a
   major below 1 is not compatible. (plugin-state-converter.h, version.h)
   `ext-clap-plugin-state-converter.header#7`

### Ambiguous or silent

1. *Whose automation.* The header says the converter converts "a plugin state and its
   automation points"; it has no call that takes a point. The host converts a point's value
   with `normalized` or `plain` and its id with the same answer. (practice, not in the
   header) `ext-clap-plugin-state-converter.amb#1`
2. *Which of `normalized` and `plain`.* The header names both and says when to use neither.
   The host uses the one in the unit the app holds the value in. (practice, not in the
   header) `ext-clap-plugin-state-converter.amb#2`
3. *Which plugin.* A converter names its destination by universal id and not by the module;
   the destination need not be in the converter's module. The host adds to `replaces` only
   where it is (`model#5`) and the app may use the converter for any other destination.
   (practice, not in the header) `ext-clap-plugin-state-converter.amb#3`
4. *The thread.* The calls are `[thread-safe]`; the host calls them off `audio` and under
   the module exclusion of `load.clap#5`. (practice, not in the header)
   `ext-clap-plugin-state-converter.amb#4`
5. *A truncated message.* The header gives no limit for the error text but the buffer's.
   The host's buffer is fixed at load and the text is cut at a character boundary.
   (practice, not in the header) `ext-clap-plugin-state-converter.amb#5`
6. *Optional descriptor fields.* The header marks only the id and the name mandatory. The
   host reads the vendor, version and description as absent when null. (practice, not in
   the header) `ext-clap-plugin-state-converter.amb#6`

## 4. Hosting

1. The module is opened where the describe runs; out of process the descriptors cross the
   process edge as values, the state beside its message in a shared memory region
   (`state.hosting#1`), and each call as an answer the server fills. Both hostings give the
   same refusals. `ext-clap-plugin-state-converter.hosting#1`

## 5. Counters and notices

This extension raises no notice.

| id | counter | counts |
|---|---|---|
| `ext-clap-plugin-state-converter.counter#1` | `ext-clap-plugin-state-converter.dropped` | descriptors not listed for a null mandatory field or a null answer (`model#3`) |

## 6. Differences from the code today

- Absent: tutti-clap-ffi asks the entry for the plugin factory only; the converter factory
  is never requested, no descriptor is read and no `replaces` is set (`load.replace#1`).
  **Missing**.
