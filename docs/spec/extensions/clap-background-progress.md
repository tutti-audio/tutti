# Extension `tutti.ext.clap.background-progress`

Status: draft. Short name: `ext-clap-background-progress`.
Format: CLAP only (`clap.background-progress/1`; draft in CLAP 1.2.10, `ext/draft/`). It
is used only by `ext-clap-background-activation` and `ext-clap-background-state-context`.
VST3 has its own progress service (`tutti.ext.vst3.progress`, a different shape: a
progress id started and finished by the plugin); no other format reports progress.
Promoted to a neutral chapter if a second format reports progress and the two shapes are
joined.

## 1. Model

The host side only: the plugin calls it from the background thread of one task.

```wit
record task-progress { fraction: normalized, message: option<string> }
progress: func() -> option<task-progress>  // [app -> host, control] the latest progress of the running task
cancel: func()    // [app -> host, control] a command to the instance's running background task
// notice of the instance, while a background task runs
// ext-clap-background-progress.progress(task-progress)
```

1. The host offers the interface to every CLAP instance in both hostings; it is valid
   only inside a background task of that instance. `ext-clap-background-progress.model#1`
2. A task is the span of one background call (`ext-clap-background-activation`,
   `ext-clap-background-state-context`). The interface answers for the task running on the
   calling thread; a call from any other thread answers the safe default (`progress` has
   no effect, `is_canceled` false) and is counted in `fund.off-context-calls`.
   `ext-clap-background-progress.model#2`
3. A progress is a level: latest wins, coalesced; it may go backward when a sub-task is
   retried. It reaches the app as the notice `ext-clap-background-progress.progress`, a
   level raised when the progress changes; the app reads the latest fraction in [0, 1]
   and message (if any) with `progress` of the instance's running task. A fraction outside [0, 1] or
   not finite is held to the range and counted in `ext-clap-background-progress.invalid`.
   `ext-clap-background-progress.model#3`
4. The message is text in UTF-8; the host keeps it as given up to a limit fixed at load and
   cuts the rest. `ext-clap-background-progress.model#4`

5. The app may issue `cancel` for the instance's running background task; it is a command
   carried in order, never merged (`fund.wanted#2`). `is_canceled` answers true for the
   task running when `cancel` was issued, and for every task of an instance that is being
   closed or has been lost (`fund.lifecycle#16`); otherwise it answers false. (header:
   "returns true if the host wants to cancel this task")
   `ext-clap-background-progress.model#5`

## 2. Context

```
tags: [plugin -> host, control]       (is_canceled, progress; CLAP: [background-thread])
      [app -> host, control]          (cancel)
```

1. Both calls are served at the call on the calling thread; they take no lock the caller
   holds, allocate nothing that waits, and never wait for the app
   (`fund.wait#1`). `ext-clap-background-progress.ctx#1`
2. The notice is queued to the app in the instance's order and the oldest unread progress
   of a task is replaced by the newest (`fund.notice#3`).
   `ext-clap-background-progress.ctx#2`

## 3. Format obligations

1. The progress value is from 0 at the beginning to 1 at the end; it may go backward when
   a sub-task fails and the plugin retries it. (background-progress.h)
   `ext-clap-background-progress.header#1`
2. The message is optional and null-terminated; it may be null. (background-progress.h)
   `ext-clap-background-progress.header#2`
3. The interface serves the task currently active on the calling background thread.
   (background-progress.h) `ext-clap-background-progress.header#3`

### Ambiguous or silent

1. *A task of the other kind.* The header names the two extensions that use it; the host
   reports progress of either the same way. `ext-clap-background-progress.amb#1`
2. *Calls after the task ends.* The header does not say; the host ignores them
   (`model#2`). (practice, not in the header) `ext-clap-background-progress.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the progress crosses the process edge as a
   notice, coalesced. `ext-clap-background-progress.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-clap-background-progress.notice#1` | `ext-clap-background-progress.progress` | a task reported progress (`model#3`); the value is read with `progress` | coalesced level |

| id | counter | counts |
|---|---|---|
| `ext-clap-background-progress.counter#1` | `ext-clap-background-progress.invalid` | progress values outside [0, 1] or not finite |

## 6. Differences from the code today

- Absent. The interface is not offered and no background task exists. **Missing**.
