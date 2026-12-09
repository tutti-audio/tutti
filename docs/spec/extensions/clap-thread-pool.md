# Extension `tutti.ext.clap.thread-pool`

Status: draft. Short name:
`ext-clap-thread-pool`.
Format: CLAP only (`clap.thread-pool`; stable in CLAP 1.2.10, `ext/`). No other format lets
a plugin ask the host to run its tasks on the host's threads: VST3, AU and VST2 plugins
own their threads (`services` §5, row "thread pool"). Promoted to a neutral chapter if a
second format gives a plugin the host's pool.

The neutral rules are `services.pool#1`-`#5`; this file states the CLAP mapping and does
not restate them.

## 1. Model

There is no app surface. The plugin implements `exec(task_index)`; the host offers
`request_exec(num_tasks)`.

1. The host offers the extension to every CLAP instance in both hostings; the pool is the
   render's own helpers (`services.pool#1`). It is never a pool of threads that sleep and
   are woken for the request (`fund.context#10`). `ext-clap-thread-pool.model#1`
2. A request runs `exec` once for each index `0 .. num_tasks`, each index exactly once,
   whatever the number of participants, one included. The request returns true when every
   index has run and no participant is inside the job (`services.pool#1`).
   `ext-clap-thread-pool.model#2`
3. A request is refused, answering false with nothing run, in the cases of
   `services.pool#2`, `#4` and `#5`. Each refusal is counted in `services.pool-refused`.
   `ext-clap-thread-pool.model#3`
4. The plugin falls back to running its tasks itself on a refusal; the host never runs
   them for it. `ext-clap-thread-pool.model#4`

## 2. Context

```
tags: [plugin -> host, audio & processing]     (request_exec; CLAP: [audio-thread])
      [host -> plugin, audio & processing]     (exec; called by the pool's participants)
```

1. `request_exec` is served only on the thread holding the instance's claim, for the
   span of that instance's `process` call. Every other call is refused (`model#3`).
   `ext-clap-thread-pool.context#1`
2. `exec` is the one plugin entry that threads other than the claim holder call: the
   render's helpers, for the span of one request, while the claim holder is inside
   `request_exec`. It is an exception to `fund.context#8` and holds only for that span.
   `ext-clap-thread-pool.context#2`
3. The request takes no lock, allocates nothing and waits for no thread that may be
   asleep: it joins tasks already running on the render's own helpers
   (`fund.context#10`). A busy pool is a refusal, never a wait.
   `ext-clap-thread-pool.context#3`

## 3. Format obligations

1. The host may decline to provide the extension when it knows it runs under hard
   real-time pressure. The host's choice is `model#1`: it offers it and refuses a request
   when no helper is free. (thread-pool.h) `ext-clap-thread-pool.header#1`
2. `request_exec` cannot be called concurrently or from the thread pool: the host
   refuses such a call. (thread-pool.h) `ext-clap-thread-pool.header#2`
3. `request_exec` blocks until all the tasks are processed, and is used exclusively for
   real-time processing within the process call. (thread-pool.h)
   `ext-clap-thread-pool.header#3`
4. `request_exec` returns true if the host did execute all the tasks and false if it
   rejected the request. (thread-pool.h) `ext-clap-thread-pool.header#4`
5. The host checks that the plugin is within the process call, and if not rejects the
   request. (thread-pool.h) `ext-clap-thread-pool.header#5`

### Ambiguous or silent

1. *"May break hard real-time rules".* The header warns that the thread synchronization
   may break real-time rules. The join of `model#2` is the join the parallel render
   already makes; no further wait exists. (practice, not in the header)
   `ext-clap-thread-pool.amb#1`
2. *Which instance.* The header does not tie a request to its caller's instance. A
   request is served for the instance whose host callback made it; another instance's
   request in the same span is refused (`services.pool#2`).
   `ext-clap-thread-pool.amb#2`
3. *A task that panics.* The header says nothing. A panic in `exec` is caught
   (`fund.failure#1`), the remaining indices still run and the request returns true.
   (practice, not in the header)
   `ext-clap-thread-pool.amb#3`

## 4. Hosting

1. The same in both hostings (`services.pool#3`): out of process the participants are the
   server's render helpers; in process they are the render's. `ext-clap-thread-pool.hosting#1`

## 5. Notices and counters

This extension raises no notice. Refusals are counted in `services.pool-refused`
(`services.counter#3`).

## 6. Differences from the code today

- Offered and served in both hostings (`model#1`, `model#2`, `hosting#1`): in process
  the node lends the processor the render's helpers each block (`Io::helpers()`, none
  inside a spread block, where the request is refused); out of process the server's
  render lane lends a pool of its own to a plugin that has the extension. A pool of one
  participant serves a request on the caller alone.
- The server's pool is a pool of its own, not the render's helpers, whose helpers park
  between requests (`context#3` differs there). A refusal is not counted:
  `services.pool-refused` has no source (**Missing**, `services.counter#3`).
- A panic in `exec` follows the process-wide guard; `amb#3` is unverified.
