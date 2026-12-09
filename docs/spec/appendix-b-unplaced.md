# Appendix B. Format features not yet placed

Status: draft. Format features found in no chapter or extension. A feature stays here
until a chapter row or an extension names it; a row that has been placed is kept, its
status reading "placed: <where>", so that the history reads. No feature is declined: each
is **Missing** work or becomes N/A with a citation. The chapter column is where it
belongs; it is a proposal where a feature could sit in two. An empty status is a row not
yet placed.

## CLAP

| feature | chapter | status |
|---|---|---|
| `triggers` | `params` | placed: `extensions/clap-triggers.md` |
| `extensible-audio-ports` | `ports` | placed: `extensions/clap-extensible-audio-ports.md` |
| `scratch-memory` | `services` | placed: `extensions/clap-scratch-memory.md` |
| `background-activation` | `life` | placed: `extensions/clap-background-activation.md` |
| `background-progress` | `services` | placed: `extensions/clap-background-progress.md` |
| `background-state-context` | `state` | placed: `extensions/clap-background-state-context.md` |
| `flush-events` | `notes` | placed: `extensions/clap-flush-events.md` |
| `gain-adjustment-metering` | `services` | placed: `extensions/clap-gain-adjustment-metering.md` |
| `mini-curve-display` | `editor` | placed: `extensions/clap-mini-curve-display.md` |
| `octave-number` | `notes` | placed: `extensions/clap-octave-number.md` |
| `param-hovered` | `params` | placed: `extensions/clap-param-hovered.md` |
| `params-origin` | `params` | placed: `extensions/clap-params-origin.md` |
| `project-location` | `services` | placed: `extensions/clap-project-location.md` |
| `resource-directory` | `services` | placed: `extensions/clap-resource-directory.md` |
| `webview` | `editor` | placed: `extensions/clap-webview.md` |

## VST3

| feature | chapter | now in | status |
|---|---|---|---|
| `IParameterFinder` | `editor` | | placed: `extensions/vst3-editor-extras.md` |
| `IXmlRepresentationController` | `params` | | placed: `extensions/vst3-xml-representation.md` |
| `IUnitHandler2` | `params` | | placed: `extensions/vst3-units.md` |
| `IRemapParamID` | `params` | | placed: `extensions/vst3-param-remap.md` |
| `getRoutingInfo` | `ports` | `ports` §5, row "routing info" | placed: `extensions/vst3-routing-info.md` |
| `IComponentHandlerSystemTime` | `services` | `services` §5, row "system time" | placed: `extensions/vst3-system-time.md` |
| the `IVst3To*Wrapper` family | `load` | | placed: `extensions/vst3-wrappers.md` |
| `INoteExpressionController` | `notes` | `notes` §5, row "expression types a plugin lists" | placed: `extensions/vst3-note-expression-types.md` |
| `IVst3WrapperMPESupport` | `notes` | `notes` §5, row "MPE" | placed: `extensions/vst3-physical-ui-map.md` and `extensions/vst3-wrappers.md` |

## AU

| feature | chapter | status |
|---|---|---|
| `NickName` | `params` | placed: `extensions/au-presentation.md` |
| `ParameterValueStrings` | `params` | placed: `chapters/parameters.md` §8, row "value names of a stepped parameter" |
| `ParameterClumpName` | `params` | placed: `chapters/parameters.md` §8, row "groups" |
| `ParameterIDName` | `params` | placed: `chapters/parameters.md` §8, row "short name" |
| `ParametersForOverview` | `params` | placed: `extensions/au-parameter-info.md` |
| `ParameterHistoryInfo` | `params` | placed: `extensions/au-parameter-info.md` |
| `DependentParameters` | `params` | placed: `extensions/au-parameter-info.md` |
| `IconLocation` | `load` | placed: `extensions/au-presentation.md` |
| `CPULoad` | `timing` | placed: `extensions/au-diagnostics.md` |
| `LastRenderError` | `process` | placed: `extensions/au-diagnostics.md` |
| `MaximumFramesPerSlice` | `life` | placed: `chapters/lifecycle.md` §4, rows "activate" and "changes needing a restart" |
| `PresentationLatency` | `timing` | placed: `chapters/latency-tail.md` §5a (`timing.presentation`) |
| `AddParameterMIDIMapping`, `RemoveParameterMIDIMapping` | `midimap` | placed: `extensions/au-parameter-midi-mapping.md` |

## VST2

| feature | chapter | now in | status |
|---|---|---|---|
| `effGetParameterProperties` flags | `params` | | placed: `extensions/vst2-param-properties.md` |
| `effBeginSetProgram`, `effEndSetProgram` | `state` | | placed: `chapters/state.md` §6, row "load" |
| `effCanDo` | `fund` (capability, advisory query) | | placed: `chapters/notes.md` §5, row "capability query" (`01-fundamentals.md` has no mapping table) |
| `audioMasterGetLanguage`, `audioMasterGetDirectory` | `services` | `services` §5, row "language, directory" | placed: `chapters/host-services.md` §5, row "language, directory" |
| `kVstTransportChanged` | `transport` | `timing` §6, row "seek" | placed: `chapters/latency-tail.md` §6, row "seek" |
| `effBeginLoadBank`, `effBeginLoadProgram` | `state` | | placed: `chapters/state.md` §6, row "load" |
| `effGetSpeakerArrangement` | `ports` | | placed: `chapters/ports.md` §5, row "propose" |
| `effGetNumMidiInputChannels`, `effGetNumMidiOutputChannels` | `notes` | | placed: `chapters/notes.md` §5, row "MIDI programs and channel counts" |
| `effGetPlugCategory` | `load` | | placed: `chapters/loading.md` §6, row "class sub-categories" |
| `effGetVstVersion` | `load` | | placed: `chapters/loading.md` §6, row "describe reads" |
| `effSetPanLaw` | `ports` | | placed: `chapters/ports.md` §5, row "pan law" |
| `audioMasterUpdateDisplay` | `services` | | placed: `chapters/host-services.md` §5, row "display update" |
| `effGetMidiProgramName`, `effGetMidiProgramCategory`, `effGetCurrentMidiProgram`, `effHasMidiProgramsChanged` | `notes` | | placed: `chapters/notes.md` §5, row "MIDI programs and channel counts"; `effGetMidiKeyName` is **Missing** in the same chapter, row "note names" |
| `effClose` | `life` | | placed: `chapters/lifecycle.md` §4, row "destroy" |
| `effEditClose` | `editor` | | placed: `chapters/editor.md` §6, row "close" |
| `effGetProgramName`, `effSetProgramName` | `state` | | placed: `chapters/state.md` §6, row "current" |
| `effGetEffectName`, `effGetVendorString`, `effGetProductString`, `effGetVendorVersion` | `load` | | placed: `chapters/loading.md` §6, row "describe reads" |
| `effVendorSpecific` | `load` | | placed: `chapters/loading.md` §6, row "vendor-defined call" |
| `effSetEditKnobMode` | `editor` | | placed: `chapters/editor.md` §6, row "knob mode" |
| `effOfflineNotify`, `effOfflinePrepare`, `effOfflineRun`, `audioMasterOfflineStart`, `audioMasterOfflineRead`, `audioMasterOfflineWrite`, `audioMasterOfflineGetCurrentPass`, `audioMasterOfflineGetCurrentMetaPass` | `services` | | placed: `chapters/host-services.md` §5, row "offline tasks" |
| `effProcessVarIo` | `processing` | | placed: `chapters/processing.md` §4, row "variable I/O" |
| `audioMasterVendorSpecific` | `services` | | placed: `chapters/host-services.md` §5, row "vendor-defined call" |

## Steinberg base interfaces and tests

Features of `pluginterfaces/base` and `pluginterfaces/test` that no chapter or extension
names. The status is a proposal, and each row stays until a chapter row,
an extension or a citation settles it. The last column is what the header says about who
implements the interface.

| feature | chapter | status | header: who implements it |
|---|---|---|---|
| `IErrorContext` | `load` or `state` | N/A candidate | "[plug imp]" (`base/ierrorcontext.h`) |
| `ISizeableStream` | `state` | N/A candidate | "[extends IBStream] when stream type supports it (like file and memory stream)" (`base/ibstream.h`) |
| `IUpdateHandler` | `services` | N/A candidate | "[host imp]", "[get this interface from IHostClasses]" (`base/iupdatehandler.h`) |
| `IDependent` | `services` | N/A candidate | "[plug imp]" (`base/iupdatehandler.h`) |
| `IPersistent` | `state` | N/A candidate | "[plug imp]" (`base/ipersistent.h`) |
| `IAttributes` | `state` | N/A candidate | "[host imp]" (`base/ipersistent.h`) |
| `IString` | `services` | N/A candidate | "[host imp] or [plug imp]" (`base/istringresult.h`) |
| `ICloneable` | `services` | N/A candidate | "[plug & host imp]" (`base/icloneable.h`) |
| `ITest`, `ITestFactory` (`pluginterfaces/test`) | `load` | N/A candidate | ITestFactory: "[plug imp]", "Class factory that any testable module defines for creating tests that will be executed from the host"; ITest carries no tag (`test/itest.h`) |
| `ITestResult`, `ITestSuite` (`pluginterfaces/test`) | `load` | N/A candidate | "[host imp]" (`test/itest.h`) |
