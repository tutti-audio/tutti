# Extension `tutti.ext.vst3.wrappers`

Status: draft. Short name:
`ext-vst3-wrappers`. Format: VST3 (`IVst3ToVst2Wrapper`, `IVst3ToAUWrapper`,
`IVst3ToAAXWrapper`, `IVst3WrapperMPESupport`, `IInterAppAudioHost`,
`IInterAppAudioConnectionNotification`, `IInterAppAudioPresetManager`, `ITestPlugProvider`,
`ITestPlugProvider2`). Each is a host-side class that exists for one kind of host: a wrapper
that carries a VST3 plugin into another plugin format, an inter-app audio wrapper, or the
SDK's validator. No other format has the idea (a CLAP or AU plugin is told nothing of the
host that wraps it). Boundary: the interfaces a plugin may ask of its host to learn what the
host is; none is a plugin ability the app uses.

## 1. Model

1. tutti is not a wrapper of any of these kinds, so the host implements none of
   `IVst3ToVst2Wrapper`, `IVst3ToAUWrapper`, `IVst3ToAAXWrapper`, `IInterAppAudioHost` and
   answers each query and `isPlugInterfaceSupported` for them as "no" (`services.vst3#1`).
   The marker interfaces have no method: they say only that a wrapper of that kind sits
   between the plugin and the real host, and each header says it is "implemented by" its own
   wrapper: **N/A** for tutti, which is none. (ivsthostapplication.h, ivstinterappaudio.h)
   `ext-vst3-wrappers.model#1`
2. A plugin that learns that no wrapper is present behaves as it does under a plain host;
   the host never answers a wrapper interface to get a wrapper's behaviour.
   `ext-vst3-wrappers.model#2`
3. `IVst3WrapperMPESupport` is the one wrapper interface that is a service: a plugin asks the
   host to translate MPE input to note expression. It is stated in
   `tutti.ext.vst3.physical-ui-map`. `ext-vst3-wrappers.model#3`
4. `IInterAppAudioConnectionNotification` and `IInterAppAudioPresetManager` are implemented
   by the plugin for an inter-app audio host; the host has none, so it never calls them.
   (ivstinterappaudio.h) `ext-vst3-wrappers.model#4`
5. `ITestPlugProvider` and `ITestPlugProvider2` are the helpers a unit test of the SDK's
   validator is given to reach a plugin's component, controller and factory; a host session
   has no test and gives none. (ivsttestplugprovider.h) `ext-vst3-wrappers.model#5`
6. There is no facet: this extension adds no app surface. `ext-vst3-wrappers.model#6`

## 2. Format obligations

1. A wrapper marker interface is passed to the plugin as the context of `initialize` by the
   wrapper that implements it. (ivsthostapplication.h) `ext-vst3-wrappers.vst3#1`
2. The host's answer to whether an interface is supported is truthful
   (`services.vst3#1`): "no" for every interface of this file but the MPE one, and for that
   one "no" until the host translates. (ivstpluginterfacesupport.h)
   `ext-vst3-wrappers.vst3#2`

*Ambiguous or silent.*
1. Whether a plugin can tell a plain host from a wrapper when the host context object lacks a
   marker: the header says a wrapper implements the marker; it does not say a plain host
   must lack it. The host lacks it. (practice, not in the header) `ext-vst3-wrappers.amb#1`

## 3. Hosting

1. The same in both hostings: the host context a plugin is given has the same interfaces
   wherever the plugin runs. `ext-vst3-wrappers.hosting#1`

## 4. Counters and notices

This extension raises no notice and has no counter.

## 5. Differences from the code today

- Absent, and correctly so: the host application object implements `IHostApplication`,
  `IPlugInterfaceSupport` and (Linux) `IRunLoop` only; none of these interfaces is in the
  list `isPlugInterfaceSupported` answers yes to.
- No contract case asks a plugin's `initialize` context for a wrapper marker.
