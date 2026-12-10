# Discovery and loading

Status: draft. Chapter short name: `load`. Extensions named:
`tutti.ext.au.async-instantiation`, `tutti.ext.clap.plugin-invalidation`,
`tutti.ext.clap.plugin-state-converter`.

## 1. Model

```wit
variant plugin-id { clap(string), vst3(uid), au(au-triple), vst2(u32) }
record description {
  id: plugin-id, name: string, vendor: option<string>, version: option<version>,
  categories: list<string>,            // the format's own words, verbatim
  editor: option<bool>, widths: option<widths>, replaces: list<plugin-id>,
}
variant resolution { exact(entry), ambiguous(list<entry>), missing }
enum hosting { in-process, out-of-process }
enum load-stage { opening, entry, factory, instantiation, initialization }
```

1. A plugin is identified by its format and the format's own id; one id per class or
   sub-plugin. `load.id#1`
2. A fact the description did not read is none, never a default: none means *not read*.
   `load.describe#1`

## 2. Describe

1. Describing a file reads what its format lets a host read without creating an
   instance, and creates none, except as `load.vst2#1` states. `load.describe#2`
2. Every plugin the file lists is described; whether one instantiates is learned at
   load. `load.describe#3`
3. A description is stale when its file changed, when the plugin says its list is not
   to be cached, or when the format announces a change. `load.describe#4`
4. The formats' standard locations are a value the app may read; the host scans only
   where the app says. `load.locations#1`

## 3. Resolve

1. A saved id resolves to exactly one entry, to several (the app chooses), or to none;
   only an exact resolution loads. `load.resolve#1`
2. A crash's blacklisting of a file is lifted by the file changing; a user's exclusion
   is kept across a changed file and lifted only by the user. The two are told apart.
   `load.resolve#2`
3. An id with no entry resolves through a plugin that declares it replaces that id only
   when the app asks; the replacement converts the old state. `load.replace#1`

## 4. Load

### load.load   [draft]
```
tags:      [app -> host, main & in-process]
           [app -> host, control & out-of-process]
signature: load(entry, hosting, initial: option<plugin-state>) -> future<result<plugin, load-error>>
```
One tag per hosting: in process the load is work the app runs on `main`; out of process it
is an answer the app awaits from any thread (`fund.hosting#5`).
1. The hosting is the app's choice; one a format cannot have is refused at the call,
   before any file or process is touched. `load.load#1`
2. The steps are the format's (§6), ending with the instance loaded and not active
   (`fund.lifecycle#8`). `load.load#2`
3. An initial state is given before activation; a plugin's refusal of it is not a load
   failure and is said in the result (`state.initial#1`). `load.load#3`
4. A failure names its stage, its class (`fund.error`) and its cause: a file that is
   absent, of another architecture or will not map, or a server that did not start, is
   *unreached: unavailable*; a blacklisted or excluded file, an unknown id, or a hosting
   the format cannot have, is *refused*; the plugin's own no from its entry, create or
   init is *declined*; a null or empty factory is *failed*; the deadline is *unreached:
   stalled*. `load.load#4`
5. Releasing the answer before it completes ends the load and what it started.
   `load.load#5`
6. The result says what was learned only by loading (widths, editor, instantiability)
   and updates the description. An out-of-process instance answers every sample width it
   could process, not only one its load settled on (`fund.hosting#8`). `load.load#6`

## 5. Modules, loss and reload

1. A module's entry runs before any other call into it; its exit runs after its last
   instance is destroyed; neither on `audio`. Unloading is not promised.
   `load.module#1`
2. A lost instance (`fund.lifecycle`, lost) is replaced only by a new load; the new
   instance has a new identity, and what was listed by the old one is not the new one's.
   `load.reload#1`
3. Reloading after a loss is policy the app sets; the host states what it did, and
   whether it withheld a state that preceded the loss. `load.reload#2`

## 6. Format mapping

| concept | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| describe reads | factory descriptors (entry `init` runs) | factory and class info | registry, `Info.plist` | Mapped by loading the effect and closing it (`load.vst2#1`; aeffect.h defines no call before the effect exists); the strings read from the loaded effect are **Missing** `effGetEffectName`, `effGetVendorString`, `effGetProductString` (`aeffectx.h`: "buffer for effect name, limited to #kVstMaxEffectNameLen" and the like), `effGetVendorVersion` ("vendor-specific version") and `effGetVstVersion` ("VST version") |
| stale sources | file; **Missing** `tutti.ext.clap.plugin-invalidation` (draft) | file, `kClassesDiscardable`; **Missing** `moduleinfo.json` | file; **Missing** registrations-changed | file |
| locations | Mapped: `entry.h` paths and `CLAP_PATH` (`StandardLocations`) | Mapped: the SDK's `module_*` hosting paths (`StandardLocations`) | Mapped: the `Components` folders, from Apple's Audio Unit documentation (`StandardLocations`) | N/A (aeffect.h and aeffectx.h name no plugin location) |
| entry | `clap_entry.init`, version check | `ModuleEntry`/`bundleEntry`/`InitDll` | N/A (AudioComponent.h has no module entry: a component is found and instantiated through the registry) | `VSTPluginMain`, magic |
| create | `create_plugin` | `createInstance` | `AudioComponentInstanceNew`; **Missing** async | the entry call; shell by current id |
| init | `plugin.init` | `initialize` | (at activation) | `effOpen` |
| several per file | factory | classes | components | shell |
| replaces | **Missing** `tutti.ext.clap.plugin-state-converter` (draft), universal id | **Missing** `IPluginCompatibility`, `moduleinfo.json` | N/A (AudioComponent.h carries no replaced id) | N/A (aeffect.h carries no replaced id) |
| out of process (the host's server) | host's | host's | host's; **Missing** the request for an extension process (`tutti.ext.au.async-instantiation`) | N/A: a hosting the host does not offer for this format (`fund.hosting#3`; a host decision, the format rules nothing out); a load asking for it is refused by name (`load.load#1`) |
| loaded in an extension process by the OS | N/A (clap/ has no extension-process notion) | N/A (pluginterfaces/ has no extension-process notion) | **Missing** a version 3 unit's default, `isLoadedInProcess` (`load.au#1`) | N/A (aeffect.h has no extension-process notion) |
| class sub-categories | N/A (a descriptor's `features` carry no realtime-only or offline-only flag; the hard-realtime flag is `clap_plugin_render`, `timing.clap#1`) | Mapped `OnlyRT`, `NoOfflineProcess`, `OnlyOfflineProcess`, `OnlyARA`, `Analyzer` (`load.vst3#1`) | N/A (`AudioComponentDescription` has no sub-category field, AudioComponent.h) | **Missing** `effGetPlugCategory`, `kPlugCategOfflineProcess` (aeffectx.h: "[return value]: category") |
| vendor-defined call | **Missing** `clap_plugin.get_extension` with an id the spec does not define (`plugin.h`: "Query an extension") | **Missing** `FUnknown::queryInterface` for an interface the spec does not define (`funknown.h`) | **Missing** `AudioUnitGetProperty`, `AudioUnitSetProperty` with a property id the spec does not define (`AUComponent.h`) | **Missing** `effVendorSpecific` (`aeffectx.h`: "no definition, vendor specific handling") |
| unload | after `deinit` | after exit; process-wide lock | dispose | never |

## 7. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### CLAP

1. The host's record for an instance lives until after the instance's `destroy` has
   returned. (plugin-factory.h) `load.clap#1`
2. No host callback is served for an instance after its `destroy` has returned.
   (host.h) `load.clap#2`
3. A descriptor is owned by the plugin and read only until the module's exit.
   (plugin-factory.h) `load.clap#3`
4. A descriptor field other than the mandatory ones may be null; the host reads none
   unchecked. (plugin.h) `load.clap#4`
5. A module's entry and exit exclude every other call into the module, a scan included.
   (entry.h) `load.clap#5`
6. If the entry's `init` returns false, the module is taken as uninitialised: the host
   calls neither its `deinit` nor any other CLAP symbol of it. (entry.h) `load.clap#6`
7. For every entry `init` that returned true the host calls one `deinit`, after the
   module's last instance is destroyed (`load.module#1`). (entry.h) `load.clap#7`

### VST3

1. A class's sub-categories `OnlyRT`, `NoOfflineProcess`, `OnlyOfflineProcess`, `OnlyARA`
   and `Analyzer` are read at describe. (ivstaudioprocessor.h) `load.vst3#1`
2. `NoOfflineProcess` is a reading, not a refusal: the class is not used for plug-in
   offline processing and works as a normal insert, so an offline render of it is not
   refused. A plugin whose sub-categories say `OnlyRT` supports only realtime process
   calls and no processing faster than realtime: an offline render of it is refused by
   name. (ivstaudioprocessor.h) `load.vst3#2`
3. A plugin whose sub-category says `OnlyOfflineProcess`, `OnlyARA` or `Analyzer` is not
   offered as an insert. (ivstaudioprocessor.h) `load.vst3#3`
4. A module whose factory sets `kComponentNonDiscardable` on a class is not unloaded
   before process exit (`load.module#1`). (ipluginbase.h) `load.vst3#4`

### AU

1. A version 3 unit is loaded in a separate extension process by default, and an
   in-process request may fall back to it; the load result names the placement the unit
   got (**Missing**). (AudioComponent.h, AUAudioUnit.h) `load.au#1`

### VST2

1. Describing a VST2 file loads the effect and closes it again: the one format whose
   describe creates an instance, because the format has no call before the effect exists.
   The load enumerates a shell plugin's sub-plugins. (aeffect.h) `load.vst2#1`

## 8. Format text is ambiguous or silent

1. *VST2.* The host answers the plugin's `audioMasterVersion` during the entry call,
   with a null effect pointer (0 makes the plugin refuse). The sample rate and block size
   asked during `effOpen` are placeholders (44.1 kHz, 512): the plugin is not yet
   activated, and the figures it must use are sent by `effSetSampleRate` and
   `effSetBlockSize` before every `effMainsChanged(1)`. The header lists the opcodes and
   says nothing of when they are asked. (practice, not in the header)
   `load.amb#1`
2. *VST2.* Plugins below version 2.4: the header says "Disable for Hosts to serve Plug-ins
   below VST 2.4" (`VST_FORCE_DEPRECATED`), so a host may serve them. Serving one is
   **Missing**: the host refuses a plugin below 2.4 by name until it is served. A plugin
   without `effFlagsCanReplacing` is served through the accumulating call: the header
   calls replacing "the default mode in VST 2.4". (practice, not in the header)
   `load.amb#2`

## 9. Differences from the code today

- CLAP: a module's entry and exit are reference-counted; their exclusion of every other call is
  unverified (`load.clap#5`).
- The scan's probe loads every plugin of every format to read its widths
  (`PluginDescriptor.widths`), which `load.describe#2` forbids; a scan cannot show widths before a
  load. AU describe leaves out a unit the system
  has not registered (`load.describe#3`). A file the scan could not read is listed by name with no id.
- Load causes are text; classes are mixed.
- The code keeps one state for a user's exclusion and a crash's blacklisting, so a changed
  file lifts an exclusion (`load.resolve#2`).
- AU: an entry that requires asynchronous instantiation is refused by name at load, where
  the spec says at describe (`tutti.ext.au.async-instantiation`); the statement stands.
- Replacement is absent: the description has no `replaces` field and no resolution goes through a
  replaced id (`load.replace#1`). The recovery numbers are the app's:
  `SessionBuilder::plugin_recovery(RecoveryPolicy)`, `no_plugin_recovery` and `plugin_hang` set them,
  and every field of `RecoveryPolicy` is public.

## 10. Hosting

1. A load names its hosting (`load.load#1`); a description and a resolution (§2, §3) are
   the same for both. `load.hosting#1`
2. In process the load is work the app runs on `main` and its answer is a `future` the
   next main pump fills (`fund.wait#3`); out of process the load is an answer the app
   awaits from any thread, with a deadline set by the hosting, so it can end *unreached*
   (*unavailable* when the server did not start, *stalled* at the deadline). Releasing the
   answer ends the load, and out of process ends the server (`fund.hosting#5`,
   `load.load#5`). `load.hosting#2`
3. Out of process the module's entry and exit run in the server, for the instance it
   hosts (§6, row "out of process"). `load.hosting#3`
4. An out-of-process instance answers every sample width it could process (`fund.hosting#8`,
   `load.load#6`). `load.hosting#4`
