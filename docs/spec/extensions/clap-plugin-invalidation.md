# Extension `tutti.ext.clap.plugin-invalidation`

Status: draft. Short name: `ext-clap-plugin-invalidation`.
Format: CLAP only (`clap.plugin-invalidation-factory/1`; draft in CLAP 1.2.10,
`factory/draft/plugin-invalidation.h`). It is a factory of the module, not an extension of
an instance. The need is not CLAP's alone: VST3's `kClassesDiscardable` and `moduleinfo.json`
and AU's registration changes serve the same purpose by other means (`load` §6, row "stale
sources", both **Missing**); none has a list of places to watch, so this file stays an
extension and is promoted to `load` if a second format gains one.

The neutral rule it serves is `load.describe#4`: a description is stale when the format
announces a change. This file states the CLAP mapping and does not restate it.

## 1. Model

```wit
record invalidation-source {
  directory: string,            // absolute
  filename-glob: string,        // a pattern of the form `*.dll`
  recursive: bool,              // scan the directory's subdirectories too
}
enum refresh-outcome { updated, reload-needed }
variant invalidation-error { refused(invalidation-refused), unreached(unreached) }
enum invalidation-refused { module-not-open }

// facet of a CLAP catalog entry's file:
//   clap-plugin-invalidation: func() -> result<plugin-invalidation, absent>
resource plugin-invalidation {
  sources: func() -> list<invalidation-source>;                          // from the host's record
  refresh: func() -> future<result<refresh-outcome, invalidation-error>>;
}
```

1. The facet exists for the entries of a module whose `get_factory` answers
   `clap.plugin-invalidation-factory/1`; for any other module of CLAP it is absent as
   `declined`, for any other format as `not-expressible`.
   `ext-clap-plugin-invalidation.model#1`
2. The sources are places whose files, when they change, may add or remove plugins of the
   module although the module's own file did not change. They are read once at describe,
   with `count` and `get`, and again after each `refresh` that answered `updated`.
   `ext-clap-plugin-invalidation.model#2`
3. A source whose directory or glob is null, or whose directory is not absolute, is not
   offered and is counted in `ext-clap-plugin-invalidation.dropped`; the module's other
   sources are kept. (practice, not in the header; the header says only that the directory
   "must be absolute") `ext-clap-plugin-invalidation.model#3`
4. The host watches no file. The app, which owns scanning (`load.locations#1`), reads the
   sources, watches them in its own way and calls `refresh` when it sees a change.
   `ext-clap-plugin-invalidation.model#4`
5. `refresh` answers `updated` when the plugin says its set of plugins is now current: the
   entries of the file are described again and its description is stale until then
   (`load.describe#4`). It answers `reload-needed` when the plugin says it must be reloaded:
   the host reports it and changes nothing else. `ext-clap-plugin-invalidation.model#5`

## 2. Operations

```
sources  [app -> host, control]                  // answers from the host's record
refresh  [app -> host, control]  and  [host -> plugin, control]    (CLAP: no thread tag)
```

control:
1. `sources` answers what `model#2` read; it asks nothing of the plugin.
   `ext-clap-plugin-invalidation.op#1`
2. If the module is not open (its entry has not run, or has exited: `load.module#1`),
   `refresh` refuses with `module-not-open`; nothing is called. A module the host cannot
   reach (out of process: the server is gone) answers *unreached*.
   `ext-clap-plugin-invalidation.op#2`
3. `refresh` calls the factory's `refresh` once, on a thread that is not `audio`, under the
   exclusion that keeps a module's entry and exit apart from other calls into it
   (`load.clap#5`). `ext-clap-plugin-invalidation.op#3`
4. The answer is filled when the call has returned (`fund.wait#1`); releasing it does not
   undo the call. `ext-clap-plugin-invalidation.op#4`
5. A `refresh` that answered `updated` makes the host read the sources again (`model#2`)
   and the entries of the file again (`load.describe#2`); an entry the file no longer lists
   resolves as `missing` (`load.resolve#1`). `ext-clap-plugin-invalidation.op#5`
6. A `refresh` that answered `reload-needed` never unloads the module under an instance:
   unloading is not promised (`load.module#1`), so the app reloads by loading again
   (`load.reload#1`). `ext-clap-plugin-invalidation.op#6`

## 3. Format obligations

1. A source's directory is absolute. (plugin-invalidation.h)
   `ext-clap-plugin-invalidation.header#1`
2. A source's filename pattern is a glob of the form `*.dll`, and the source says whether
   the directory is scanned recursively. (plugin-invalidation.h)
   `ext-clap-plugin-invalidation.header#2`
3. `get` is `[thread-safe]` and answers the source by its index. (plugin-invalidation.h) `ext-clap-plugin-invalidation.header#3`
4. When the host has detected an invalidation event it may call `refresh`, to let the
   plugin entry update the set of plugins available. (plugin-invalidation.h)
   `ext-clap-plugin-invalidation.header#4`
5. `refresh` answers false when the plugin needs to be reloaded. (plugin-invalidation.h)
   `ext-clap-plugin-invalidation.header#5`

### Ambiguous or silent

1. *Who watches.* The header says the factory "gives a way to the host to monitor
   additional files" and does not say how or by whom. The host offers the list and the
   call; the app watches (`model#4`). (practice, not in the header)
   `ext-clap-plugin-invalidation.amb#1`
2. *The thread of `refresh` and of `count`.* The header tags `get` `[thread-safe]` and
   names no thread for `count` or `refresh`. The host calls all three off `audio` and
   never at the same time as the module's entry or exit (`op#3`). (practice, not in the
   header) `ext-clap-plugin-invalidation.amb#2`
3. *What `reload-needed` asks.* The header says only "the plugin needs to be reloaded".
   The host reports it and does not unload (`op#6`). (practice, not in the header)
   `ext-clap-plugin-invalidation.amb#3`
4. *The glob's dialect.* The header gives one example. The host passes the pattern on and
   never matches it itself: the app matches (`model#4`). (practice, not in the header)
   `ext-clap-plugin-invalidation.amb#4`
5. *When the sources change.* The header does not say whether the list may change after a
   refresh. The host reads it again (`model#2`). (practice, not in the header)
   `ext-clap-plugin-invalidation.amb#5`

## 4. Hosting

1. The module is opened where the describe runs; out of process the sources cross the
   process edge as values and `refresh` as an answer the server fills; both hostings give
   the same outcomes and the same refusals. `ext-clap-plugin-invalidation.hosting#1`

## 5. Counters and notices

This extension raises no notice: the outcome of `refresh` is its answer.

| id | counter | counts |
|---|---|---|
| `ext-clap-plugin-invalidation.counter#1` | `ext-clap-plugin-invalidation.dropped` | sources not offered for a null field or a directory that is not absolute (`model#3`) |

## 6. Differences from the code today

- Absent: tutti-clap-ffi asks the entry for the plugin factory only; the invalidation
  factory is never requested. **Missing**.
- Staleness is the file's modified time in tutti-plugin-db alone; no other file is watched
  or read (`load.describe#4`).
