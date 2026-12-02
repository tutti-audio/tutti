# Extension `tutti.ext.vst3.channel-context`

Status: draft. Short name:
`ext-vst3-channel-context`. Format: VST3 (`IInfoListener`, the keys of
`ChannelContext`; ivstchannelcontextinfo.h). The name and the colour of the channel are
neutral track info (`services.track#1`, also CLAP's `track-info` and AU's context name); the
rest has one format, VST3. CLAP's `project-location` (draft) is a different fact. Promoted to
`services` if a second format tells a plugin its index, namespace or place in the channel.
Name and colour are carried by the same call and are not restated here.

## 1. Model

```wit
enum channel-location { pre-fader, post-fader, used-as-panner }
record index-namespace { name: string, order: u32 }        // order from 1
record channel-context {
  uid: option<string>,            // stable text id of the channel
  runtime-id: option<u64>,        // may change when the project is reloaded
  index: option<u32>,             // from 1, within the namespace
  namespace: option<index-namespace>,
  image: option<list<u8>>,        // a PNG
  location: option<channel-location>,
}
// on a VST3 instance whose controller answers IInfoListener:
//   vst3-channel-context: func() -> result<channel-context-facet, absent>
resource channel-context-facet { set: func(c: channel-context); }  // refusals: `model#3`
```

1. The facet is offered when the controller answers the interface (authoritative
   `queryInterface`, learned at load); otherwise absent as `declined`; other formats
   `not-expressible`. `ext-vst3-channel-context.model#1`
2. Its one source is the app. It is a per-instance level with wanted and applied, carried
   latest-wins; the fields are optional and an unset field is not told. `set` replaces the
   whole value. `ext-vst3-channel-context.model#2`
3. An index and a namespace order start at 1; a 0 is refused at the call by name
   (`fund.error#2`). An image past the host's limit is refused as a host limit
   (`fund.error#11`). `ext-vst3-channel-context.model#3`
4. The runtime id is the app's for the session; the uid is the app's stable one. The host
   neither mints nor checks either. `ext-vst3-channel-context.model#4`
5. The value is kept in the host's record whether or not the plugin takes it; a read answers
   wanted else applied (`fund.wanted#1`). `ext-vst3-channel-context.model#5`

## 2. Delivery

```
tags: [host -> plugin, main]        // setChannelContextInfos, any stage after initialisation
```
1. One call carries the whole list: the keys of this value and those of the track info
   (`services.track#1`), name and colour included. There is one call per change of either,
   never one for each source: the host builds the list from both records.
   `ext-vst3-channel-context.deliver#1`
2. The list carries, for each field the app has set: `channel uid` and `channel uid length`;
   `channel runtime id`; `channel name` and `channel name length`; `channel color` as an
   ARGB word, alpha in the high byte; `channel index`; `channel index namespace order`;
   `channel index namespace` and its length; `channel image`; `channel plugin location` as
   0 pre-fader, 1 post-fader, 2 used as panner. A length is a count of characters, the
   terminator not counted. A field not set has no key. (ivstchannelcontextinfo.h)
   `ext-vst3-channel-context.deliver#2`
3. The host calls once when the facet first applies, after initialisation, with every field
   known, and again for each later change; changes made before the next call are coalesced
   to the latest. (ivstchannelcontextinfo.h) `ext-vst3-channel-context.deliver#3`
4. Each call gets a new list that the host never changes afterwards: the plugin may keep it
   by taking a reference. (ivstchannelcontextinfo.h) `ext-vst3-channel-context.deliver#4`
5. Applied is published after the call returns on `main` (`services.track#2`); a plugin that
   declines a list raises `fund.level-declined` once, the list is given up.
   `ext-vst3-channel-context.deliver#5`
6. The track's kind and audio width have no key and are not told. `ext-vst3-channel-context.deliver#6`

## 3. Format obligations

1. The host calls `setChannelContextInfos` for each change that occurs to the channel (a new
   name, colour or index) once the plugin provides the interface. (ivstchannelcontextinfo.h)
   `ext-vst3-channel-context.vst3#1`
2. The index is counted from 1, and so is the order of the index namespace.
   (ivstchannelcontextinfo.h) `ext-vst3-channel-context.vst3#2`
3. The index namespace names the counting the index is in ("Input", "Output", "Channel"),
   and the order ranks the namespaces (Input 1, Channel 2, Output 3). (ivstchannelcontextinfo.h)
   `ext-vst3-channel-context.vst3#3`
4. The image is a PNG. (ivstchannelcontextinfo.h) `ext-vst3-channel-context.vst3#4`

*Ambiguous or silent.*
1. Whether a list names only what changed or everything: the header's example reads every
   key. The host names everything the app has set. (practice, not in the header)
   `ext-vst3-channel-context.amb#1`
2. The string's capacity: the header's example reads into a 128-character buffer. A string
   is given whole and a plugin's smaller buffer cuts it (`ext-vst3-message.op#4`).
   `ext-vst3-channel-context.amb#2`
3. What `used-as-panner` asks of the host: the header names the value only. It is a
   statement of where the plugin sits, and the host routes nothing differently.
   `ext-vst3-channel-context.amb#3`

## 4. Hosting

1. The same in both hostings; the value crosses as a level and the server makes the call.
   `ext-vst3-channel-context.hosting#1`

## 5. Counters and notices

This extension raises no notice (a plugin's no is `fund.level-declined`) and has no counter.

## 6. Differences from the code today

- Wired for the name and the colour only: `set_channel_context` builds a list with
  `channel name`, `channel name length` and `channel color`, sent from the track info
  (`services.track`), the same in both hostings.
- Absent: the uid and its length, the runtime id, the index, the namespace, its order and
  length, the image and the plugin location; no app surface for them.
