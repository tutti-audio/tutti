# Extension `tutti.ext.vst3.stream-attributes`

Status: draft. Short name: `ext-vst3-stream-attributes`. Format:
VST3 (`IStreamAttributes`, `PresetAttributes`, `StateType`; ivstattributes.h,
vstpresetkeys.h). No other format tells a plugin, while it reads or writes its state, the
name or the file the state comes from: CLAP's contexts and AU's class-info contexts carry a
kind only (`state` §6). Promoted to `state` if a second format does.

## 1. Model

```wit
record stream-meta {
  name: option<string>,         // the preset's name
  file-name: option<string>,    // its file name, with the extension
  file-path: option<string>,    // the full path of the file, where there is one
}
// no facet resource: the app gives the record as the optional `meta` argument of
// `state.save` and `state.load` (`state.save#4`, `state.load#4`)
```

1. The host's state stream answers `IStreamAttributes` (optional, on `IBStream`): the
   component's and the controller's alike, on a save and on a load. (ivstattributes.h)
   `ext-vst3-stream-attributes.model#1`
2. The attribute list carries, beyond the state type (`state` §6, row "context"): `Name`,
   `FileName`, `FilePathString` for each field the app has set, and no key for one it has not.
   (vstpresetkeys.h) `ext-vst3-stream-attributes.model#2`
3. The state type is the neutral `state-context` in the format's words: `Project`,
   `Default` or `TrackPreset`; the mapping is `state` §6's, and this extension does not
   restate it. `ext-vst3-stream-attributes.model#3`
4. The `stream-meta` of a state call is the optional `meta` argument of `state.save` and
   `state.load`, given per call; the host keeps no level for it, so no value outlives its
   call. The app owns the names and paths: the host has no file of its own
   (`fund.state#3`). `ext-vst3-stream-attributes.model#4`
5. The app says, per state call, which preset a state is for by that argument alone
   (`state.save#4`, `state.load#4`); with none given, no key of `model#2` is in the list.
   `ext-vst3-stream-attributes.model#5`

## 2. Delivery

```
tags: [host -> plugin, main]     // the stream the plugin's getState and setState read or write
```
1. The list is built per stream and never changed after the call that took it.
   `ext-vst3-stream-attributes.deliver#1`
2. `getFileName` answers the file name without the extension, `kResultFalse` where there is
   none; the key `FileName` carries the name with it. (ivstattributes.h, vstpresetkeys.h)
   `ext-vst3-stream-attributes.deliver#2`
3. A string is UTF-16, null terminated, cut to the plugin's buffer at a character boundary
   (`ext-vst3-message.op#4`); a plugin asking for a path uses a buffer of 1024 characters.
   (vstpresetkeys.h) `ext-vst3-stream-attributes.deliver#3`

## 3. Format obligations

1. The stream's attribute list tells the plugin the context in which a preset loads or
   saves. (ivstattributes.h) `ext-vst3-stream-attributes.vst3#1`
2. The full file path is given "if available", and the plugin handles its absence.
   (vstpresetkeys.h) `ext-vst3-stream-attributes.vst3#2`

*Ambiguous or silent.*
1. The two file-name rules differ: `getFileName` is "without file extension", the key
   `FileName` is "including extension". The host follows each. (ivstattributes.h,
   vstpresetkeys.h) `ext-vst3-stream-attributes.amb#1`
2. Whether the keys of `PlugInName` and `PlugInCategory` are given on a state stream: they
   are the preset file's keys. The host gives neither. (practice, not in the header)
   `ext-vst3-stream-attributes.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the `stream-meta` crosses with the state call.
   `ext-vst3-stream-attributes.hosting#1`

## 5. Counters and notices

This extension raises no notice and has no counter.

## 6. Differences from the code today

- Absent: the state stream does not answer `IStreamAttributes`; no state type, name or path
  is given, so `state` §6's row "context project" (**Missing**, `kStateType` "Project")
  agrees with the code, which tells the plugin no context.
