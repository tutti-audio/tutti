# Appendix C. VST2 opcodes

Status: draft. Every `eff*` opcode and every `audioMaster*` opcode of the VST 2.4 SDK
headers `aeffect.h` and `aeffectx.h`, listed by script from the enums `AEffectOpcodes`,
`AEffectXOpcodes` (host to plugin) and `AudioMasterOpcodes`, `AudioMasterOpcodesX` (plugin
to host), deprecated ones included. The number is the enumerator's value; an opcode in a
section guarded by `VST_2_1_EXTENSIONS`, `VST_2_3_EXTENSIONS` or `VST_2_4_EXTENSIONS` says
so. The last column is one of: the statement id or the chapter section whose mapping row
carries it (**Mapped**: the format carries it and the spec's model covers it);
**Missing**, with the chapter it belongs to (the format has it and the spec's model does
not cover it yet: work to do in the spec first); N/A, with the header's own marking. None
of the three words speaks of the code: what the code issues, reads or answers is in a
chapter's "Differences from the code today". No opcode is declined by choice. A **Missing** row not in a
chapter's mapping is also listed in `appendix-b-unplaced.md` where Appendix B names it.

Counts: 129 opcodes: Mapped 55, **Missing** 37, N/A 37.


## C.1 Host to plugin (`eff*`)

| value | opcode | header section | status | carried by, or the header's marking |
|---|---|---|---|---|
| 0 | `effOpen` | `AEffectOpcodes` (aeffect.h) | Mapped | `chapters/loading.md` §6, row "init"; `load.amb#1` |
| 1 | `effClose` | `AEffectOpcodes` (aeffect.h) | **Missing** | **Missing**, chapter `life` (the instance close: no mapping row names the VST2 call) |
| 2 | `effSetProgram` | `AEffectOpcodes` (aeffect.h) | Mapped | `chapters/state.md` §6, row "load" |
| 3 | `effGetProgram` | `AEffectOpcodes` (aeffect.h) | Mapped | `chapters/state.md` §6, row "current" |
| 4 | `effSetProgramName` | `AEffectOpcodes` (aeffect.h) | **Missing** | **Missing**, chapter `state` (renaming a program; no row) |
| 5 | `effGetProgramName` | `AEffectOpcodes` (aeffect.h) | **Missing** | **Missing**, chapter `state` (the current program's name; no row: the preset list is the indexed `effGetProgramNameIndexed`) |
| 6 | `effGetParamLabel` | `AEffectOpcodes` (aeffect.h) | Mapped | `params.vst2#1`; `chapters/parameters.md` §6, row "text, parse" |
| 7 | `effGetParamDisplay` | `AEffectOpcodes` (aeffect.h) | Mapped | `params.vst2#1`; `chapters/parameters.md` §6, row "text, parse" |
| 8 | `effGetParamName` | `AEffectOpcodes` (aeffect.h) | Mapped | `params.vst2#1`; `chapters/parameters.md` §6, rows "short name", "text, parse" |
| 9 | `effGetVu` | `AEffectOpcodes` (aeffect.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffect.h) |
| 10 | `effSetSampleRate` | `AEffectOpcodes` (aeffect.h) | Mapped | `chapters/lifecycle.md` §4, row "activate"; `life.amb#3` |
| 11 | `effSetBlockSize` | `AEffectOpcodes` (aeffect.h) | Mapped | `chapters/lifecycle.md` §4, row "activate"; `chapters/processing.md` §6, row "shortest, longest block" |
| 12 | `effMainsChanged` | `AEffectOpcodes` (aeffect.h) | Mapped | `chapters/lifecycle.md` §4, rows "activate", "deactivate" |
| 13 | `effEditGetRect` | `AEffectOpcodes` (aeffect.h) | Mapped | `editor.amb#3`; `chapters/editor.md` §6, row "resize (host)" (read only) |
| 14 | `effEditOpen` | `AEffectOpcodes` (aeffect.h) | Mapped | `chapters/editor.md` §6, row "embedded" |
| 15 | `effEditClose` | `AEffectOpcodes` (aeffect.h) | **Missing** | **Missing**, chapter `editor` (`editor.close` has no VST2 row) |
| 16 | `effEditDraw` | `AEffectOpcodes` (aeffect.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffect.h) |
| 17 | `effEditMouse` | `AEffectOpcodes` (aeffect.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffect.h) |
| 18 | `effEditKey` | `AEffectOpcodes` (aeffect.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffect.h) |
| 19 | `effEditIdle` | `AEffectOpcodes` (aeffect.h) | Mapped | `editor.amb#4` |
| 20 | `effEditTop` | `AEffectOpcodes` (aeffect.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffect.h) |
| 21 | `effEditSleep` | `AEffectOpcodes` (aeffect.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffect.h) |
| 22 | `effIdentify` | `AEffectOpcodes` (aeffect.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffect.h) |
| 23 | `effGetChunk` | `AEffectOpcodes` (aeffect.h) | Mapped | `chapters/state.md` §6, row "save/load" (index 1); the bank (index 0) is **Missing**, row "bank chunk" |
| 24 | `effSetChunk` | `AEffectOpcodes` (aeffect.h) | Mapped | `chapters/state.md` §6, row "save/load" (index 1); the bank (index 0) is **Missing**, row "bank chunk" |
| 25 | `effProcessEvents` | `AEffectXOpcodes` (aeffectx.h) | Mapped | `chapters/notes.md` §6; `notes.amb#6`; `chapters/ports.md` §6, row "event buses" |
| 26 | `effCanBeAutomated` | `AEffectXOpcodes` (aeffectx.h) | Mapped | `chapters/parameters.md` §6, row "automatable, read-only, hidden"; `ext-vst2-param-properties.model#6` |
| 27 | `effString2Parameter` | `AEffectXOpcodes` (aeffectx.h) | Mapped | `chapters/parameters.md` §6, row "text, parse" (parse) |
| 28 | `effGetNumProgramCategories` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 29 | `effGetProgramNameIndexed` | `AEffectXOpcodes` (aeffectx.h) | Mapped | `chapters/state.md` §6, row "preset list" |
| 30 | `effCopyProgram` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 31 | `effConnectInput` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 32 | `effConnectOutput` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 33 | `effGetInputProperties` | `AEffectXOpcodes` (aeffectx.h) | Mapped | `chapters/ports.md` §6, row "buses" (pins as one bus); the pin labels are **Missing**, row "names" |
| 34 | `effGetOutputProperties` | `AEffectXOpcodes` (aeffectx.h) | Mapped | `chapters/ports.md` §6, row "buses" (pins as one bus); the pin labels are **Missing**, row "names" |
| 35 | `effGetPlugCategory` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `load` (`chapters/loading.md` §6, row "class sub-categories"; Appendix B) |
| 36 | `effGetCurrentPosition` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 37 | `effGetDestinationBuffer` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 38 | `effOfflineNotify` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `services` (offline tasks: no row) |
| 39 | `effOfflinePrepare` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `services` (offline tasks: no row) |
| 40 | `effOfflineRun` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `services` (offline tasks: no row) |
| 41 | `effProcessVarIo` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `processing` (variable I/O: no row) |
| 42 | `effSetSpeakerArrangement` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `ports` (`chapters/ports.md` §6, row "propose") |
| 43 | `effSetBlockSizeAndSampleRate` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 44 | `effSetBypass` | `AEffectXOpcodes` (aeffectx.h) | Mapped | `params.bypass#2`; `chapters/parameters.md` §6, row "own bypass" |
| 45 | `effGetEffectName` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `load` (a plugin's name read after the load: the describe row is N/A for VST2) |
| 46 | `effGetErrorText` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 47 | `effGetVendorString` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `load` (as `effGetEffectName`) |
| 48 | `effGetProductString` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `load` (as `effGetEffectName`) |
| 49 | `effGetVendorVersion` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `load` (as `effGetEffectName`) |
| 50 | `effVendorSpecific` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `services` ("no definition, vendor specific handling": no row) |
| 51 | `effCanDo` | `AEffectXOpcodes` (aeffectx.h) | Mapped | `chapters/notes.md` §6, row "capability query"; `fund.capability#6` |
| 52 | `effGetTailSize` | `AEffectXOpcodes` (aeffectx.h) | Mapped | `chapters/latency-tail.md` §6, row "tail read"; `timing.amb#13` |
| 53 | `effIdle` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 54 | `effGetIcon` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 55 | `effSetViewPosition` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 56 | `effGetParameterProperties` | `AEffectXOpcodes` (aeffectx.h) | Mapped | `tutti.ext.vst2.param-properties` (`extensions/vst2-param-properties.md`) |
| 57 | `effKeysRequired` | `AEffectXOpcodes` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 58 | `effGetVstVersion` | `AEffectXOpcodes` (aeffectx.h) | **Missing** | **Missing**, chapter `load` (Appendix B) |
| 59 | `effEditKeyDown` | `AEffectXOpcodes` (aeffectx.h), `VST_2_1_EXTENSIONS` | Mapped | `chapters/editor.md` §6, row "keys" |
| 60 | `effEditKeyUp` | `AEffectXOpcodes` (aeffectx.h), `VST_2_1_EXTENSIONS` | Mapped | `chapters/editor.md` §6, row "keys" |
| 61 | `effSetEditKnobMode` | `AEffectXOpcodes` (aeffectx.h), `VST_2_1_EXTENSIONS` | **Missing** | **Missing**, chapter `editor` (no row) |
| 62 | `effGetMidiProgramName` | `AEffectXOpcodes` (aeffectx.h), `VST_2_1_EXTENSIONS` | **Missing** | **Missing**, chapter `notes` (`chapters/notes.md` §6, row "MIDI programs and channel counts") |
| 63 | `effGetCurrentMidiProgram` | `AEffectXOpcodes` (aeffectx.h), `VST_2_1_EXTENSIONS` | **Missing** | **Missing**, chapter `notes` (as `effGetMidiProgramName`) |
| 64 | `effGetMidiProgramCategory` | `AEffectXOpcodes` (aeffectx.h), `VST_2_1_EXTENSIONS` | **Missing** | **Missing**, chapter `notes` (as `effGetMidiProgramName`) |
| 65 | `effHasMidiProgramsChanged` | `AEffectXOpcodes` (aeffectx.h), `VST_2_1_EXTENSIONS` | **Missing** | **Missing**, chapter `notes` (as `effGetMidiProgramName`) |
| 66 | `effGetMidiKeyName` | `AEffectXOpcodes` (aeffectx.h), `VST_2_1_EXTENSIONS` | **Missing** | **Missing**, chapter `notes` (`chapters/notes.md` §6, row "note names") |
| 67 | `effBeginSetProgram` | `AEffectXOpcodes` (aeffectx.h), `VST_2_1_EXTENSIONS` | Mapped | `chapters/state.md` §6, row "load" (practice, not in the header) |
| 68 | `effEndSetProgram` | `AEffectXOpcodes` (aeffectx.h), `VST_2_1_EXTENSIONS` | Mapped | `chapters/state.md` §6, row "load" (practice, not in the header) |
| 69 | `effGetSpeakerArrangement` | `AEffectXOpcodes` (aeffectx.h), `VST_2_3_EXTENSIONS` | **Missing** | **Missing**, chapter `ports` (Appendix B) |
| 70 | `effShellGetNextPlugin` | `AEffectXOpcodes` (aeffectx.h), `VST_2_3_EXTENSIONS` | Mapped | `chapters/loading.md` §6, rows "create", "several per file" (shell) |
| 71 | `effStartProcess` | `AEffectXOpcodes` (aeffectx.h), `VST_2_3_EXTENSIONS` | Mapped | `chapters/lifecycle.md` §4, row "start"; `chapters/latency-tail.md` §6, rows "skip", "reset" |
| 72 | `effStopProcess` | `AEffectXOpcodes` (aeffectx.h), `VST_2_3_EXTENSIONS` | Mapped | `chapters/lifecycle.md` §4, row "stop"; `chapters/latency-tail.md` §6, rows "skip", "reset" |
| 73 | `effSetTotalSampleToProcess` | `AEffectXOpcodes` (aeffectx.h), `VST_2_3_EXTENSIONS` | Mapped | `tutti.ext.vst2.total-samples` (`ext-vst2-total-samples.deliver#1`) |
| 74 | `effSetPanLaw` | `AEffectXOpcodes` (aeffectx.h), `VST_2_3_EXTENSIONS` | **Missing** | **Missing**, chapter `ports` (Appendix B) |
| 75 | `effBeginLoadBank` | `AEffectXOpcodes` (aeffectx.h), `VST_2_3_EXTENSIONS` | **Missing** | **Missing**, chapter `state` (Appendix B) |
| 76 | `effBeginLoadProgram` | `AEffectXOpcodes` (aeffectx.h), `VST_2_3_EXTENSIONS` | **Missing** | **Missing**, chapter `state` (Appendix B) |
| 77 | `effSetProcessPrecision` | `AEffectXOpcodes` (aeffectx.h), `VST_2_4_EXTENSIONS` | Mapped | `chapters/ports.md` §6, row "f64" |
| 78 | `effGetNumMidiInputChannels` | `AEffectXOpcodes` (aeffectx.h), `VST_2_4_EXTENSIONS` | **Missing** | **Missing**, chapter `notes` (`chapters/notes.md` §6, row "MIDI programs and channel counts") |
| 79 | `effGetNumMidiOutputChannels` | `AEffectXOpcodes` (aeffectx.h), `VST_2_4_EXTENSIONS` | **Missing** | **Missing**, chapter `notes` (as `effGetNumMidiInputChannels`) |

## C.2 Plugin to host (`audioMaster*`)

| value | opcode | header section | status | carried by, or the header's marking |
|---|---|---|---|---|
| 0 | `audioMasterAutomate` | `AudioMasterOpcodes` (aeffect.h) | Mapped | `chapters/parameters.md` §6, row "plugin edits" |
| 1 | `audioMasterVersion` | `AudioMasterOpcodes` (aeffect.h) | Mapped | `load.amb#1` |
| 2 | `audioMasterCurrentId` | `AudioMasterOpcodes` (aeffect.h) | Mapped | `chapters/loading.md` §6, row "create" (shell by current id) |
| 3 | `audioMasterIdle` | `AudioMasterOpcodes` (aeffect.h) | **Missing** | **Missing**, chapter `services` (`chapters/host-services.md` §5, row "main callback": a request for main-thread service; the header gives it "no arguments") |
| 4 | `audioMasterPinConnected` | `AudioMasterOpcodes` (aeffect.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffect.h) |
| 6 | `audioMasterWantMidi` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 7 | `audioMasterGetTime` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `transport.deliver#8`; `chapters/transport.md` §6 |
| 8 | `audioMasterProcessEvents` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `chapters/notes.md` §6, row "plugin callback: allowed context" |
| 9 | `audioMasterSetTime` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 10 | `audioMasterTempoAt` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 11 | `audioMasterGetNumAutomatableParameters` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 12 | `audioMasterGetParameterQuantization` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 13 | `audioMasterIOChanged` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `chapters/ports.md` §6, row "change request"; `chapters/latency-tail.md` §6, rows "latency change", "tail change"; `timing.amb#13` |
| 14 | `audioMasterNeedIdle` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 15 | `audioMasterSizeWindow` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `chapters/editor.md` §6, row "plugin-requested size" |
| 16 | `audioMasterGetSampleRate` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `load.amb#1` (answered during `effOpen`) |
| 17 | `audioMasterGetBlockSize` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `load.amb#1` (answered during `effOpen`) |
| 18 | `audioMasterGetInputLatency` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `services.vst2#2` |
| 19 | `audioMasterGetOutputLatency` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `services.vst2#2` |
| 20 | `audioMasterGetPreviousPlug` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 21 | `audioMasterGetNextPlug` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 22 | `audioMasterWillReplaceOrAccumulate` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 23 | `audioMasterGetCurrentProcessLevel` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `services.vst2#3` |
| 24 | `audioMasterGetAutomationState` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `params.automation#3` |
| 25 | `audioMasterOfflineStart` | `AudioMasterOpcodesX` (aeffectx.h) | **Missing** | **Missing**, chapter `services` (offline tasks: no row) |
| 26 | `audioMasterOfflineRead` | `AudioMasterOpcodesX` (aeffectx.h) | **Missing** | **Missing**, chapter `services` (offline tasks: no row) |
| 27 | `audioMasterOfflineWrite` | `AudioMasterOpcodesX` (aeffectx.h) | **Missing** | **Missing**, chapter `services` (offline tasks: no row) |
| 28 | `audioMasterOfflineGetCurrentPass` | `AudioMasterOpcodesX` (aeffectx.h) | **Missing** | **Missing**, chapter `services` (offline tasks: no row) |
| 29 | `audioMasterOfflineGetCurrentMetaPass` | `AudioMasterOpcodesX` (aeffectx.h) | **Missing** | **Missing**, chapter `services` (offline tasks: no row) |
| 30 | `audioMasterSetOutputSampleRate` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 31 | `audioMasterGetOutputSpeakerArrangement` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 32 | `audioMasterGetVendorString` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `chapters/host-services.md` §5, row "identity" (`services.identity#1`); the app's setting of it is **Missing** |
| 33 | `audioMasterGetProductString` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `chapters/host-services.md` §5, row "identity" (as `audioMasterGetVendorString`) |
| 34 | `audioMasterGetVendorVersion` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `chapters/host-services.md` §5, row "identity" (as `audioMasterGetVendorString`) |
| 35 | `audioMasterVendorSpecific` | `AudioMasterOpcodesX` (aeffectx.h) | **Missing** | **Missing**, chapter `services` ("no definition, vendor specific handling": no row) |
| 36 | `audioMasterSetIcon` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 37 | `audioMasterCanDo` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `services.vst2#1` |
| 38 | `audioMasterGetLanguage` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `chapters/host-services.md` §6, row "language, directory" |
| 39 | `audioMasterOpenWindow` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 40 | `audioMasterCloseWindow` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 41 | `audioMasterGetDirectory` | `AudioMasterOpcodesX` (aeffectx.h) | **Missing** | **Missing**, chapter `services` (`chapters/host-services.md` §6, row "language, directory") |
| 42 | `audioMasterUpdateDisplay` | `AudioMasterOpcodesX` (aeffectx.h) | **Missing** | **Missing**, chapter `services` (Appendix B) |
| 43 | `audioMasterBeginEdit` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `chapters/parameters.md` §6, row "plugin edits" (begin/end) |
| 44 | `audioMasterEndEdit` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `chapters/parameters.md` §6, row "plugin edits" (begin/end) |
| 45 | `audioMasterOpenFileSelector` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `tutti.ext.vst2.file-selector` (`ext-vst2-file-selector.deliver#8`) |
| 46 | `audioMasterCloseFileSelector` | `AudioMasterOpcodesX` (aeffectx.h) | Mapped | `tutti.ext.vst2.file-selector` (`extensions/vst2-file-selector.md`) |
| 47 | `audioMasterEditFile` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 48 | `audioMasterGetChunkFile` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
| 49 | `audioMasterGetInputSpeakerArrangement` | `AudioMasterOpcodesX` (aeffectx.h) | N/A | N/A: the header marks it `DECLARE_VST_DEPRECATED`, "deprecated in VST 2.4" (aeffectx.h) |
