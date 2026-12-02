# Extension `tutti.ext.clap.extensible-audio-ports`

Status: draft. Short name: `ext-clap-extensible-audio-ports`.
Format: CLAP only (`clap.extensible-audio-ports/1`; draft in CLAP 1.2.10, `ext/draft/`).
No other format lets the host add a port to or remove one from a plugin: VST3 proposes
arrangements over a fixed bus list (`ports` §5, row "propose"), AU and VST2 have fixed
elements and pins. Promoted to the Ports chapter if a second format gains
add-and-remove.

## 1. Model

```wit
record port-request {
  direction: direction, channels: u32,
  port-type: option<string>,            // CLAP port type text, as `audio-ports` gives it
  details: option<list<u8>>,            // opaque, as `configurable-audio-ports` gives it
}
// no add or remove operation: a CLAP instance whose plugin implements the extension takes
// a `ports.propose` proposal whose bus count of a direction differs from the applied layout's
```

1. The capability exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-extensible-audio-ports.model#1`
2. The source is the app, through `ports.propose` (`ports.propose#7`). Its answer is the
   buses the host then reads back (`ports.read#1`), as `ports.propose#2` says: what the
   plugin has now, never the proposal echoed. `ext-clap-extensible-audio-ports.model#2`
3. A bus added is put at the end of the direction's list. A bus removed leaves the ports
   after it moved down (`fund.identity#4`). `ext-clap-extensible-audio-ports.model#3`
4. A proposal the plugin refuses (the call returns false) is *declined*; one for a port
   that does not exist, or for an instance that is not `loaded`, is refused by name
   (`ports.propose#3`). `ext-clap-extensible-audio-ports.model#4`
5. Wires whose port no longer exists after a remove are reported with the new buses in
   the notice of `ports.change#2`, and the wanted bus activation of the ports that
   remain is replayed (`ports.change#1`). `ext-clap-extensible-audio-ports.model#5`

6. The layout has one entry, `ports.propose`: it is a level with wanted and applied
   (`ports.propose#1`), and the wanted layout is replayed as `ports.propose#4` says.
   Add and remove are not operations of the spec. (extensible-audio-ports.h offers `add_port`
   and `remove_port`; the host calls them to realise a proposal.)
   `ext-clap-extensible-audio-ports.model#6`

## 2. Operations

```
tags: [app -> host, control & loaded]                (ports.propose)
      [host -> plugin, main & !active]
```

1. The plugin's call is made on `main`; the answer is filled after the read-back
   completes (`ports.propose#5`). `ext-clap-extensible-audio-ports.op#1`
2. Releasing the answer does not stop the proposal (`ports.propose#6`).
   `ext-clap-extensible-audio-ports.op#2`
3. After a success the host re-reads the buses as it does after a plugin's request
   (`ports.change#1`) and activation of the new bus follows the format's start: active
   (`ports.active#1`). `ext-clap-extensible-audio-ports.op#3`
4. A request made while the instance is `active` is refused by name; the app deactivates
   first or lets the host restart (`life.restart#1`).
   `ext-clap-extensible-audio-ports.op#4`

## 3. Format obligations

1. `port_type` is read as `clap_audio_port_info.port_type` is read. (extensible-audio-ports.h)
   `ext-clap-extensible-audio-ports.header#1`
2. `port_details` is read as `clap_audio_port_configuration_request.port_details` is read.
   (extensible-audio-ports.h) `ext-clap-extensible-audio-ports.header#2`
3. Both calls are `[main-thread & !active]`: the host calls them on `main` while the
   plugin is deactivated. (extensible-audio-ports.h)
   `ext-clap-extensible-audio-ports.header#3`
4. `add_port` adds at the end of the list. (extensible-audio-ports.h)
   `ext-clap-extensible-audio-ports.header#4`

### Ambiguous or silent

1. *What `port_type` and `port_details` hold.* The header points to two other headers; the
   host gives what the app gave and understands neither. A `port_type` with no meaning for
   the plugin is the plugin's to refuse. `ext-clap-extensible-audio-ports.amb#1`
2. *Removing the last or a main port.* The header says nothing; the plugin's answer
   decides. `ext-clap-extensible-audio-ports.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the proposal is an answer filled by the
   server. `ext-clap-extensible-audio-ports.hosting#1`

## 5. Notices and counters

This extension raises no notice of its own: the lost wires ride `ports.changed`. It has
no counter.

## 6. Differences from the code today

- Absent. The extension is not queried and the app cannot propose a layout
  (`ports` §9). **Missing**.
