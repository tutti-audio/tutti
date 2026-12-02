# Extension `tutti.ext.clap.background-state-context`

Status: draft. Short name: `ext-clap-background-state-context`.
Format: CLAP only (`clap.background-state-context/1`; draft in CLAP 1.2.10,
`ext/draft/`). It is the background form of `clap.state-context` (`state.clap`). No other
format saves or loads a state off its main thread: VST3's `getState` and `setState`, AU's
`ClassInfo` and VST2's chunk calls are made where the format says (`state` §6).
Promoted to the State chapter if a second format has a background state call.

## 1. Model

`state.save` and `state.load` are answers the app awaits (`state.save#1`, `state.load#1`).
This extension changes only where the plugin's call runs, never what the app sees.

1. The extension is the plugin's statement that background saving and loading are
   "beneficial and preferred": a plugin that implements it is saved and loaded by its
   background entries. `ext-clap-background-state-context.model#1`
2. The context of the call is the one `state.save` takes (`state.save#2`); the context
   types the host reaches are the format's own (`state.clap`).
   `ext-clap-background-state-context.model#2`
3. The app sees no difference: the steps, the epoch rules (`state.load#1`-`#2`) and the
   errors of `state.save` and `state.load` are those of the main-thread form.
   `ext-clap-background-state-context.model#3`
4. State operations of one instance are never concurrent, whatever the thread: a second
   save or load waits in order and is refused by name (*carrier full*, `fund.error#8`)
   when the capacity fixed at load is full. `ext-clap-background-state-context.model#4`
5. The progress and the cancellation of the call are `ext-clap-background-progress`.
   `ext-clap-background-state-context.model#5`

6. The thread that runs a background save or load call is a thread the app lends for the
   work, as the app runs the work it asks for; the host keeps no thread of its own for it
   (`ext-clap-background-activation.op#5`). `ext-clap-background-state-context.model#6`

## 2. Operations

```
tags: [host -> plugin, control]       (save_from_background_thread, load_from_background_thread)
```

The `control` context here excludes `main`: the call is made on a thread that is not the
main thread (CLAP: `[background-thread]`).

1. A save hands the plugin a stream that the host owns and fills a state envelope from it
   (`state.model#1`); a load hands the plugin a stream over the bytes. A stream write or
   read past the host's size limit fails the call (`state.model#4`).
   `ext-clap-background-state-context.op#1`
2. The pending values a save states and a load replays are the host's, and are not part of
   the background call (`fund.wanted#7`). `ext-clap-background-state-context.op#2`
3. A background load ends the epoch at the moment the call is handed to the plugin
   (`fund.wanted#6`). `ext-clap-background-state-context.op#3`

## 3. Format obligations

1. A background save or load is not concurrent to a main-thread save or load. (background-state-context.h)
   `ext-clap-background-state-context.header#1`
2. A plugin that implements the extension is saved and loaded in the background
   (`model#1`). (background-state-context.h) `ext-clap-background-state-context.header#2`
3. The calls are the same as `clap_plugin_state_context.save` and `load`, with a stream and
   a context type; each returns true on success. (background-state-context.h)
   `ext-clap-background-state-context.header#3`
4. The progress and the cancellation of the call are reported through the host's
   background-progress interface. (background-state-context.h)
   `ext-clap-background-state-context.header#4`

### Ambiguous or silent

1. *The context type.* The header passes the same `context_type` numbers as
   `state-context`; a type the host does not know is not sent. `ext-clap-background-state-context.amb#1`
2. *Both entries or one.* As for activation: a null entry is the plugin's refusal
   (*declined*), with no fallback to the main-thread call.
   (practice, not in the header) `ext-clap-background-state-context.amb#2`
3. *Stage.* The header names none. The host calls it in `loaded` and in `active`.
   (practice, not in the header) `ext-clap-background-state-context.amb#3`

## 4. Hosting

1. The same observable rules in both hostings; the call runs on a thread the app lends
   (`model#6`).
   `ext-clap-background-state-context.hosting#1`

## 5. Notices and counters

This extension raises no notice and has no counter.

## 6. Differences from the code today

- Absent. The plugin's entries are not queried; a save and a load are made on `main`
  through `state` and `state-context`. **Missing**.
