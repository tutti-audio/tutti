# Extension `tutti.ext.clap.live-port-activation`

Status: draft. Short name:
`ext-clap-live-port-activation`.
Format: CLAP only (`clap.audio-ports-activation/2`, compatibility id
`clap.audio-ports-activation/draft-2`; stable in CLAP 1.2.10, `ext/`). VST3 cannot give a
bus's activation while the instance is active (`life.activate#6`), AU has no bus
activation and VST2 has no buses to activate (`ports` §5, row "set-active"). Promoted to a
neutral chapter if a second format lets a bus change while active.
Related statements: `ports.active#3`.

## 1. Model

The neutral operation is `ports.set-active`: a per-bus level with wanted and applied
(`ports.active#1`). This extension is the one way that level reaches an *active* CLAP
instance without a restart.

```wit
// facet of a CLAP instance, offered when the plugin implements the extension
resource live-port-activation {
  while-processing: func() -> bool;   // the plugin's own answer; read after each activation
}
// clap-live-port-activation: func() -> result<live-port-activation, absent>
```

1. The facet exists for a CLAP instance whose plugin implements the extension; for another
   format it is absent as `not-expressible`. `ext-clap-live-port-activation.model#1`
2. `while-processing` is the plugin's answer to `can_activate_while_processing`, read on
   `main` after every activation and kept; it is a reading, never a level.
   `ext-clap-live-port-activation.model#2`
3. The source of every value is the app, through `ports.set-active`. A bus's activation
   is a level: latest per bus, never a queue. `ext-clap-live-port-activation.model#3`

## 2. Delivery

```
tags: [host -> plugin, main & loaded]
      [host -> plugin, audio & active & !processing]
      [host -> plugin, audio & processing]
```

1. While `loaded`, the plugin's call is made on `main` (CLAP: `[active ? audio-thread :
   main-thread]`). `ext-clap-live-port-activation.deliver#1`
2. While `active & idle`, where `while-processing` is true the call is made on the thread
   holding the claim (`life.model#2`), between blocks; where it is false the change waits
   for a restart (`amb#1`). (audio-ports-activation.h: "only possible to activate and
   de-activate on the audio-thread if can_activate_while_processing() returns true")
   `ext-clap-live-port-activation.deliver#2`
3. While `active & processing`, the call is made only where `while-processing` is true,
   on the thread holding the claim, between blocks and never inside a `process` call.
   Where it is false the change waits for a restart (`life.restart#1`).
   `ext-clap-live-port-activation.deliver#3`
4. The host passes the activation's sample width as `sample_size` (32 or 64) and 0 only
   where no activation exists. `ext-clap-live-port-activation.deliver#4`
5. A call that answers false is a level the plugin declined: it is given up with the
   notice `fund.level-declined` (`fund.wanted#5`), and applied stays as it was.
   `ext-clap-live-port-activation.deliver#5`
6. Applied is published after the plugin's call returns (`ports.active#3`).
   `ext-clap-live-port-activation.deliver#6`
7. An instance with no plugin support for the facet keeps the neutral rule: the change
   is applied by a restart. `ext-clap-live-port-activation.deliver#7`

## 3. Format obligations

1. A port's activation is given only while the plugin is deactivated, unless the plugin's
   `can_activate_while_processing` answers true. (audio-ports-activation.h)
   `ext-clap-live-port-activation.header#1`
2. The buffers of a deactivated port are still provided, filled with 0, with the
   constant mask set: `ports.clap#1`. (audio-ports-activation.h)
   `ext-clap-live-port-activation.header#2`
3. Ports are active when the instance is created; the activation is not part of the
   plugin's state, so the host restores it after creating an instance:
   `ports.active#1`, `ports.propose#4`. (audio-ports-activation.h)
   `ext-clap-live-port-activation.header#3`
4. A configuration select (`audio-ports-config.select`) or a rescan with the `LIST` flag
   invalidates every port's activation state. (audio-ports-activation.h)
   `ext-clap-live-port-activation.header#4`
5. The host answers the extension by its stable id and its compatibility id alike:
   `services.clap#1`. (audio-ports-activation.h) `ext-clap-live-port-activation.header#5`

### Ambiguous or silent

1. *"Deactivated" and idle.* The header says a port can be changed only when the plugin
   is deactivated unless `can_activate_while_processing` is true, and tags `set_active`
   `[active ? audio-thread : main-thread]`. The host reads "deactivated" as not
   `active`: an `active & idle` instance whose plugin answers false is restarted, not
   called. `ext-clap-live-port-activation.amb#1`
2. *`sample_size` when unspecified.* The header allows 0; the host never needs it, an
   activation always has a width (`ports.width#1`). (practice, not in the header)
   `ext-clap-live-port-activation.amb#2`
3. *After an invalidation.* The header says the activation state is invalidated and no
   more. The host returns every bus to the start state (`ports.active#1`) and replays the
   wanted activation. (practice, not in the header) `ext-clap-live-port-activation.amb#3`

## 4. Hosting

1. Out of process the server makes the call on the thread holding the claim; applied is
   published when the server reports it (`fund.wanted#3`). The rules are the same in
   both hostings. `ext-clap-live-port-activation.hosting#1`

## 5. Notices and counters

This extension raises no notice of its own: a plugin's no is `fund.level-declined`. It has no
counter; a call made off its context is counted in `fund.off-context-calls`.

## 6. Differences from the code today

- Bound, unused. The plugin side is wired: both entries are read and called, and a call
  while processing is refused unless the plugin allows it. Nothing above calls them, so
  `ports.set-active` does not exist for CLAP (**Missing**).
- The code allows the call to an `active & idle` instance whatever the plugin answers
  (`amb#1` and `deliver#2` restart instead).
- The stable and compatibility ids are both answered.
