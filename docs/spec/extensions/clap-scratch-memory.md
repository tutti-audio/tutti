# Extension `tutti.ext.clap.scratch-memory`

Status: draft. Short name: `ext-clap-scratch-memory`.
Format: CLAP only (`clap.scratch-memory/1`; draft in CLAP 1.2.10, `ext/draft/`). No other
format lets a plugin borrow working memory from the host: VST3, AU and VST2 plugins
allocate their own (`services` §5 names none). Promoted to the Host services chapter if a
second format lends memory.

## 1. Model

There is no app surface. The host owns a block of working memory and lends it to a plugin
for the span of one audio callback.

1. The host offers the extension to every CLAP instance in both hostings.
   `ext-clap-scratch-memory.model#1`
2. A plugin reserves a size in bytes while it is being activated. The host answers true when
   it holds that much for the instance for as long as it is active, false when the size is
   past the host's limit (a host limit, `fund.error#11`; counted in
   `ext-clap-scratch-memory.refused`). `ext-clap-scratch-memory.model#2`
3. The last reserve of an instance replaces every earlier one. Deactivation releases the
   memory. `ext-clap-scratch-memory.model#3`
4. The memory is allocated on the control side at the reserve, never on `audio`
   (`fund.rt#1`); `access` returns a pointer into it and allocates nothing.
   `ext-clap-scratch-memory.model#4`
5. The memory is per thread: a thread that runs the instance's `process` or a task of its
   thread pool is given a block of its own, so two participants never share bytes. The
   number of blocks is the render's participant count, fixed at activation.
   `ext-clap-scratch-memory.model#5`
6. An `access` from a thread that has no block, or with no reserve in force, answers null,
   and the first is counted in `ext-clap-scratch-memory.refused`.
   `ext-clap-scratch-memory.model#6`
7. The memory is not initialized and is not kept between callbacks: another instance, or
   the same one, may have written it. The host does not clear it.
   `ext-clap-scratch-memory.model#7`

## 2. Context

```
tags: [plugin -> host, main & loaded]      (reserve, during the plugin's activate call;
                                            CLAP: [main-thread & being-activated])
      [plugin -> host, audio & processing] (access; CLAP: [audio-thread])
```

1. `reserve` is made during the plugin's `activate` call, on `main`. A call at any other
   time is refused: false, counted. `ext-clap-scratch-memory.ctx#1`
2. `access` is served on the thread holding the claim, and on a participant of the
   instance's thread pool request (`ext-clap-thread-pool`), for the span of that call. In
   any other context it answers null. `ext-clap-scratch-memory.ctx#2`
3. `access` takes no lock and never waits. `ext-clap-scratch-memory.ctx#3`

## 3. Format obligations

1. The scratch memory is thread-local; it may be accessed during `process` and during the
   pool's `exec`; its content is not persistent between callbacks. (scratch-memory.h)
   `ext-clap-scratch-memory.header#1`
2. The last `reserve` call invalidates all previous calls; deactivating the plugin
   releases the memory. (scratch-memory.h) `ext-clap-scratch-memory.header#2`
3. `access` returns null if no memory was reserved; across `max_concurrency_hint` it
   returns null or a valid pointer. (scratch-memory.h)
   `ext-clap-scratch-memory.header#3`
4. The memory is valid only until the plugin returns from the callback; the plugin keeps
   no reference to it; it is owned by the host and the plugin never frees it.
   (scratch-memory.h) `ext-clap-scratch-memory.header#4`
5. The memory is not initialized and may have been used by other instances.
   (scratch-memory.h) `ext-clap-scratch-memory.header#5`
6. To share the pointer with many threads the plugin reads it at the start of `process`,
   caches it before `request_exec` and clears it before `process` returns.
   (scratch-memory.h) `ext-clap-scratch-memory.header#6`

### Ambiguous or silent

1. *The hint.* `max_concurrency_hint` is optional (0 unspecified). The host gives one block
   per participant whatever the hint, so a plugin that crosses it still gets a valid
   pointer on any participant. (practice, not in the header)
   `ext-clap-scratch-memory.amb#1`
2. *Size limit.* The header names none. The limit is the host's, fixed at load, and it
   covers the sum over instances. (practice, not in the header)
   `ext-clap-scratch-memory.amb#2`
3. *Sharing between instances.* The header's purpose is one buffer shared across the
   instances of a serial chain. Whether the host shares is its own choice; the rules above
   hold either way. `ext-clap-scratch-memory.amb#3`

## 4. Hosting

1. The memory lives where the plugin runs, in the app's process or in the server; the rules
   are the same. `ext-clap-scratch-memory.hosting#1`

## 5. Notices and counters

This extension raises no notice.

| id | counter | counts |
|---|---|---|
| `ext-clap-scratch-memory.counter#1` | `ext-clap-scratch-memory.refused` | reserves refused, and accesses answered null for want of a block |

## 6. Differences from the code today

- Absent. The extension is not offered and the plugin allocates its own. **Missing**.
