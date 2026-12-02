# Extension `tutti.ext.vst3.message`

Status: draft. Short name:
`ext-vst3-message`. Format: VST3 (`IMessage`, `IAttributeList`, `IConnectionPoint`;
ivstmessage.h, ivstattributes.h, ivsthostapplication.h). VST3 splits a plugin into a
component and a controller that talk through private messages; no other format has two
halves that talk (CLAP, AU and VST2 plugins are one object; `services` §5). Promoted if a
second format splits a plugin. The app sees none of the traffic: this extension states what
the host owes the plugin, and one reading.

## 1. Model

```wit
variant connection-state { connected, unconnected(unconnected-cause) }
enum unconnected-cause { one-object, no-connection-point, refused }
// on a VST3 instance: vst3-message: func() -> result<messages, absent>
resource messages { connection: func() -> connection-state; }
```

1. A message is an id string and an attribute list; it travels from one half of the plugin
   to the other, and carries nothing the host reads. (ivstmessage.h)
   `ext-vst3-message.model#1`
2. `connection` is a reading the host keeps from the load: `connected` when both halves took
   the connection; `unconnected` otherwise, with its cause: the plugin is one object
   (`one-object`, `life.amb#1`), a half exposes no connection point, or a half refused.
   `ext-vst3-message.model#2`
3. A plugin that runs unconnected is not in error: the load succeeds and the reading says
   so. `ext-vst3-message.model#3`
4. The facet exists for every VST3 instance; for another format it is absent as
   `not-expressible`. `ext-vst3-message.model#4`

## 2. What the host owes

```
tags: [plugin -> host, main]     // createInstance (header: initialised)
      [plugin -> host, control]          // IMessage and IAttributeList methods (`control` includes `main`)
```
1. `createInstance` answers a new message for the message's interface id and a new attribute
   list for the list's interface id, each reference counted and owned by the plugin that
   asked; any other id answers "not implemented". (ivsthostapplication.h, ivstmessage.h)
   `ext-vst3-message.op#1`
2. A message gives its attribute list on every `getAttributes` and the same list each time.
   (ivstmessage.h) `ext-vst3-message.op#2`
3. An attribute list holds, per key, one value: a 64-bit integer, a double, a UTF-16 string
   or binary data. A set replaces the key's value, whatever its kind. A get of another kind
   than the stored one fails and writes nothing. (practice, not in the header: the header
   names the value kinds only) `ext-vst3-message.op#3`
4. A string set is null terminated; `getString` takes a size in bytes, not characters
   (ivstattributes.h), and the host writes at most that many bytes, cut at a character
   boundary and terminated. (practice, not in the header, for the cut)
   `ext-vst3-message.op#4`
5. Binary data is copied at the set; the pointer a get gives stays valid until the next get
   of that key or the list's release, even if the key is set again. `ext-vst3-message.op#5`
6. A `createInstance` made off `main` is counted (`fund.off-context-calls`) and answers
   "not implemented", for it must allocate (`fund.context#9`). `ext-vst3-message.op#6`
7. The methods of a message and of an attribute list are served on `control` (`main`
   included) only (`fund.context#10`). A call on `audio` is not run: it is counted in
   `fund.off-context-calls` and answers the format's failure result. (practice, not in
   the header: ivstmessage.h tags only the `IConnectionPoint` methods UI-thread and names
   no thread for `IMessage` or `IAttributeList`) `ext-vst3-message.op#7`
8. A message the plugin built beforehand is not sent from `audio` either: the send is a call
   of `IConnectionPoint::notify` or of the message's methods on `audio`, and is counted in
   `fund.off-context-calls` and answers the format's failure result as `op#7` says. The
   host offers no lock-free message or attribute list. (practice, not in the header)
   `ext-vst3-message.op#8`

## 3. Format obligations

1. The component and the controller are connected to each other; a disconnection needs the
   connected state (`IConnectionPoint::connect` is `[UI-thread & Initialized]`, `disconnect`
   and `notify` `[UI-thread & Connected]`; `life.vst3#14`). (ivstmessage.h)
   `ext-vst3-message.vst3#1`
2. Some hosts place a proxy between the two halves so they are not directly connected; the
   plugin must not rely on a direct connection. (ivstmessage.h) `ext-vst3-message.vst3#2`

*Ambiguous or silent.*
1. Whether the host places a proxy: the header allows either. The host connects the two
   halves to each other with no proxy, so it neither reads, copies nor counts a message.
   (practice, not in the header) `ext-vst3-message.amb#1`
2. The two connects succeed or fail together: if the second half refuses, the first is
   disconnected again. (practice, not in the header) `ext-vst3-message.amb#2`
3. How long the pointer `getMessageID` gives stays valid: the header gives none. It stays
   valid until the next `getMessageID` on that message or the message's release, and a
   `setMessageID` does not free it. (practice, not in the header) `ext-vst3-message.amb#3`
4. When the halves are disconnected: the header gives only the `[Connected]` stage of
   `disconnect`. The host disconnects them before `terminate` (`life.amb#2`). (practice,
   not in the header) `ext-vst3-message.amb#4`

## 4. Hosting

1. The same in both hostings; out of process both halves, the host's objects and the
   connection live in the server, and only `connection` crosses. `ext-vst3-message.hosting#1`

## 5. Counters and notices

This extension raises no notice and has no counter of its own: a call on `audio` is counted
in `fund.off-context-calls` (`op#7`). `ext-vst3-message.counter#1` (`refused`) is *Retired*: a call on `audio` is counted in `fund.off-context-calls`.

## 6. Differences from the code today

- Wired: `IMessage` and `IAttributeList` are host objects created by `createInstance`
  (other ids answer `kNotImplemented`); the two halves are connected directly with no proxy,
  both or neither (`connect_controller`); a half that exposes no connection point runs
  unconnected and the format host returns `false`.
- No `connection` reading reaches the app (`model#2`).
- An attribute list is a locked map: a set allocates and a lock is taken on whatever thread
  calls; a call on `audio` is not refused (`op#7`). A string get cuts and terminates; a binary get lends its value
  until the next get of the key (`op#4`, `op#5`).
- `createInstance` off `main` is not counted or refused (`op#6`).
