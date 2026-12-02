# Extension `tutti.ext.clap.background-activation`

Status: draft. Short name: `ext-clap-background-activation`.
Format: CLAP only (`clap.background-activation/1`; draft in CLAP 1.2.10, `ext/draft/`).
No other format activates from a thread other than `main`: VST3's `setActive`, AU's
initialize and VST2's `effMainsChanged` are made on one thread (`life` §4). Promoted to
the Lifecycle chapter if a second format has a background activation.

## 1. Model

The activation of the neutral spec, `life.activate`, is one answer the app awaits. This
extension changes only where the plugin's call runs, never what the app sees.

1. The extension is the plugin's statement that background activation and deactivation
   are "beneficial and preferred": a plugin that implements it is activated and
   deactivated by its background entries. `ext-clap-background-activation.model#1`
2. The app sees no difference: `life.activate` and `life.deactivate` have the same
   steps, errors and answer. The only difference is the thread of the plugin call and
   that `main` is not held for its duration. `ext-clap-background-activation.model#2`
3. An activation or deactivation of one instance is never concurrent with another
   activation, deactivation or restart of that instance, whichever thread makes it
   (`life.restart#4`). `ext-clap-background-activation.model#3`
4. The progress and the cancellation of the call are `ext-clap-background-progress`.
   `ext-clap-background-activation.model#4`


## 2. Operations

```
tags: [host -> plugin, control & loaded]               (activate_from_background_thread)
      [host -> plugin, control & active & !processing] (deactivate_from_background_thread)
```

The `control` context here excludes `main`: the call is made on a thread that is not the
main thread (CLAP: `[background-thread]`).

1. The call replaces the plugin's `activate` in the steps of `life.activate#1`-`#3`: the
   format's own initialisation and the settings applied before it are unchanged.
   `ext-clap-background-activation.op#1`
2. A deactivation first stops processing where the claim is held, then hands the processor
   back, then calls `deactivate_from_background_thread` (`fund.lifecycle#18`).
   `ext-clap-background-activation.op#2`
3. The answer is filled when the background call returns; the instance's stage changes at
   that moment and not before (`fund.lifecycle#15`). `ext-clap-background-activation.op#3`
4. A call made while the instance has a main-thread activation in progress is not made:
   the host serialises (`model#3`) and a second request waits in order, refused by name
   (*carrier full*, `fund.error#8`) when the capacity fixed at load is full.
   `ext-clap-background-activation.op#4`
5. The thread that runs a background activation or deactivation call is a thread the app
   lends for the work, as the app runs the work it asks for; the host keeps no thread of
   its own for it. `ext-clap-background-activation.op#5`

## 3. Format obligations

1. Background activation is not concurrent to an activation or deactivation on the main
   thread. (background-activation.h) `ext-clap-background-activation.header#1`
2. A plugin that implements the extension is activated in the background and deactivated
   in the background (`model#1`). (background-activation.h)
   `ext-clap-background-activation.header#2`
3. The call `activate_from_background_thread` has the arguments of `activate`: the
   sample rate and the minimum and maximum frame counts of the activation setting; the
   call returns true on success. (background-activation.h)
   `ext-clap-background-activation.header#3`
4. The progress and the cancellation of the call are reported through the host's
   background-progress interface. (background-activation.h)
   `ext-clap-background-activation.header#4`

### Ambiguous or silent

1. *Both entries or one.* The header does not say whether a plugin may implement one entry
   and not the other. A plugin that implements the extension is called through both; an
   entry that is null is the plugin's refusal (*declined*, `life.activate#2`) and no
   fallback to the main-thread call is made. (practice, not in the header)
   `ext-clap-background-activation.amb#1`
2. *Stage tags.* The header gives `[background-thread]` and no stage. The stages are those
   of `activate` and `deactivate` (`plugin.h`: `[main-thread & !active]` and
   `[main-thread & active]`). `ext-clap-background-activation.amb#2`

## 4. Hosting

1. The same observable rules in both hostings; the call runs on a thread the app lends
   (`op#5`).
   `ext-clap-background-activation.hosting#1`

## 5. Notices and counters

This extension raises no notice and has no counter.

## 6. Differences from the code today

- Absent. The plugin's entries are not queried; activation is made on `main`
  (`life.activate`). **Missing**.
