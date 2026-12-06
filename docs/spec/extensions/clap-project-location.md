# Extension `tutti.ext.clap.project-location`

Status: draft. Short name:
`ext-clap-project-location`.
Format: CLAP only (`clap.project-location/2`; draft in CLAP 1.2.10, `ext/draft/`). The
neutral track info (`services.track#1`: name, colour, kind) is told to CLAP, VST3 and, as
a context name, AU; where an instance sits beyond that is a format's own shape: VST3's is
`ext.vst3.channel-context` (a different structure), and no other format has a path from
the project to the device. Promoted to a neutral chapter if a second format carries such a
path.

## 1. Model

```wit
enum element-kind { project, track-group, track, device, nested-device-chain }
enum location-track-kind { instrument, audio, hybrid, return, master }
record location-element {
  kind: element-kind,
  track-kind: option<location-track-kind>,   // present only for a track
  index: option<u32>,                        // within the parent
  id: string,                                // the app's own id; not for display
  name: string,                              // user friendly
  color: option<rgba>,
}
type project-path = list<location-element>
// facet of a CLAP instance:
resource project-location {
  set: func(path: option<project-path>) -> result<_, location-error>;
  get: func() -> option<project-path>;       // wanted, else applied
}
```

`location-error` is a variant over the classes of `fund.error#4`-`#7` (refused: a path
that breaks `model#3`, lost, wrong stage).

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-project-location.model#1`
2. The source is the app. The path is a per-instance level with wanted and applied,
   latest wins (`fund.wanted#1`), as track info is. `ext-clap-project-location.model#2`
3. A path starts with a `project` element and ends with a `device`; in between it is
   `track-group` elements, then one `track`, then pairs of `device` and
   `nested-device-chain` elements, and last the device itself: `project`, `track-group`*,
   `track`, (`device`, `nested-device-chain`)*, `device`. A device that sits directly in a
   track group (a post processing device, `model#5`) has no `track` before it: `project`,
   `track-group`+, (`device`, `nested-device-chain`)*, `device`. A path that breaks
   this is refused by name at the call. The count of `track-group` elements before a
   `track` is zero or more (`amb#4`). `ext-clap-project-location.model#3`
4. `track-kind` is present exactly for a `track` element. `ext-clap-project-location.model#4`
5. A nested chain's parent is a device; a track group may hold tracks, groups and devices
   (post processing). The first device in a track group has the index of the group's last
   track or group plus one. `ext-clap-project-location.model#5`
6. A text longer than the field it fills (a path field, a name field) is cut at a
   character boundary and counted in `ext-clap-project-location.text-cut`; it is never
   refused. `ext-clap-project-location.model#6`
7. With no path given, nothing is sent: the host never invents a location.
   `ext-clap-project-location.model#7`

8. A path's track element carries a name, a colour and a kind that `services.track#1` also
   tells. When the app gave only a path, the host derives the track info from the path's
   track element, and `services.track#1` is the one reading of that fact: the two never
   disagree. `ext-clap-project-location.model#8`

## 2. Delivery

```
tags: [host -> plugin, main & loaded]
```

1. The call is made on `main` when the app sets or changes a path, and once after the
   instance is created with a path wanted; applied is published after it returns
   (`fund.wanted#3`). The plugin cannot refuse it. `ext-clap-project-location.deliver#1`
2. The path is told in `loaded` and in `active`. `ext-clap-project-location.deliver#2`
3. A write made off `main` is held and sent at the next main pump (`fund.context#6`).
   `ext-clap-project-location.deliver#3`
4. The path is not part of the plugin's state; a new instance (reload, duplicate) is told
   the wanted path after it is created. `ext-clap-project-location.deliver#4`

## 3. Format obligations

1. The last item of the path refers to the device itself and is a `device`; the first is
   the project and is a `project`. (project-location.h)
   `ext-clap-project-location.header#1`
2. The path is expected to be "PROJECT > TRACK_GROUP+ > TRACK > (DEVICE >
   NESTED_DEVICE_CHAIN)* > DEVICE". (project-location.h)
   `ext-clap-project-location.header#2`
3. `index` is usable only when the element says it has one; `color` only when it says it
   has one. (project-location.h) `ext-clap-project-location.header#3`
4. The id is "not intended for display to the user, but rather to give the host a
   potential quick way for lookups". (project-location.h)
   `ext-clap-project-location.header#4`
5. A track group "can contain track groups, tracks, and devices"; a nested device chain
   "contains other devices" and its parent is a device; a track contains devices
   (serial). (project-location.h) `ext-clap-project-location.header#5`

### Ambiguous or silent

1. *Misspelled constants.* The header spells one track kind `INSTUMENT` and refers to
   `CLAP_PLUGIN_LOCATION_*` in two comments; the host uses the enum's values, not the
   names in comments. `ext-clap-project-location.amb#1`
2. *Index across kinds.* The header's rule for a device's index in a track group is
   given only for the first device; the app gives the others, and the app gives that one
   too: the host holds no tree and checks no index. (practice, not in the header)
   `ext-clap-project-location.amb#2`
3. *Empty id or name.* The header allows both; the host sends an empty string.
   `ext-clap-project-location.amb#3`
4. *Groups.* The header writes the path as PROJECT > TRACK_GROUP+ > TRACK, with at least
   one group. A track directly in the project has none, so the host takes zero or more.
   (practice, not in the header) `ext-clap-project-location.amb#4`

## 4. Hosting

1. The same in both hostings; out of process the path is carried to the server as a
   level. `ext-clap-project-location.hosting#1`

## 5. Notices and counters

This extension raises no notice.

| id | counter | counts |
|---|---|---|
| `ext-clap-project-location.counter#1` | `ext-clap-project-location.text-cut` | texts cut to the header's field size (`model#6`) |

## 6. Differences from the code today

- Absent. The extension is not queried; the app has no path to give. **Missing**.
  Track info is told through `track-info` (`services.track#1`).
