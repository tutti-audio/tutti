# Extensions index

Status: draft. Every extension a chapter names or the spec defines.
Spelling: `tutti.ext.<format>.<name>`, file `extensions/<format>-<name>.md`, statement-id
prefix `ext-<format>-<name>` (`00-conventions.md` §0.7). "Format feature status" is the
status of the underlying feature in its format's own headers: CLAP draft features live
under `ext/draft/`; VST3, AU and VST2 have no draft status.

| extension | format | named by | file exists | format feature status |
|---|---|---|---|---|
| `tutti.ext.clap.transport-control` | CLAP | `transport` | yes (`clap-transport-control.md`) | draft |
| `tutti.ext.vst3.harmony` | VST3 | `transport` | yes (`vst3-harmony.md`) | stable |
| `tutti.ext.vst3.midi-learn` | VST3 | `midimap` | yes (`vst3-midi-learn.md`) | stable |
| `tutti.ext.au.hot-map` | AU | `midimap` | yes (`au-hot-map.md`) | stable |
| `tutti.ext.au.parameter-midi-mapping` | AU | `midimap` (appendix B) | yes (`au-parameter-midi-mapping.md`) | stable |
| `tutti.ext.clap.live-port-activation` | CLAP | `ports` | yes (`clap-live-port-activation.md`) | stable |
| `tutti.ext.vst3.presentation-latency` | VST3 | `ports` | **promoted** to `timing` (`timing.presentation`); `vst3-presentation-latency.md` is a retirement note | stable |
| `tutti.ext.au.buffer-allocation` | AU | `ports` | yes (`au-buffer-allocation.md`) | stable |
| `tutti.ext.clap.voice-info` | CLAP | `notes` | yes (`clap-voice-info.md`) | stable |
| `tutti.ext.vst3.note-text` | VST3 | `notes` | yes (`vst3-note-text.md`) | stable |
| `tutti.ext.vst3.physical-ui-map` | VST3 | `notes` | yes (`vst3-physical-ui-map.md`) | stable |
| `tutti.ext.clap.process-status` | CLAP | `timing` | yes (`clap-process-status.md`) | stable |
| `tutti.ext.vst3.prefetch` | VST3 | `timing` | yes (`vst3-prefetch.md`) | stable |
| `tutti.ext.vst2.total-samples` | VST2 | `timing` | yes (`vst2-total-samples.md`) | stable |
| `tutti.ext.au.render-quality` | AU | `timing` | yes (`au-render-quality.md`) | stable |
| `tutti.ext.au.presentation-latency` | AU | appendix B (`timing`) | **promoted** to `timing` (`timing.presentation`); `au-presentation-latency.md` is a retirement note | stable |
| `tutti.ext.au.diagnostics` | AU | appendix B (`timing`, `process`) | yes (`au-diagnostics.md`) | stable |
| `tutti.ext.clap.per-note-params` | CLAP | `params` | yes (`clap-per-note-params.md`) | stable |
| `tutti.ext.clap.remote-controls` | CLAP | `params` | yes (`clap-remote-controls.md`) | stable |
| `tutti.ext.clap.param-indication` | CLAP | `params` | yes (`clap-param-indication.md`) | stable |
| `tutti.ext.vst3.function-roles` | VST3 | `params` | yes (`vst3-function-roles.md`) | stable |
| `tutti.ext.vst3.param-remap` | VST3 | `params` | yes (`vst3-param-remap.md`) | stable |
| `tutti.ext.vst2.param-properties` | VST2 | `params` | yes (`vst2-param-properties.md`) | stable |
| `tutti.ext.au.parameter-info` | AU | appendix B (`params`) | yes (`au-parameter-info.md`) | stable |
| `tutti.ext.clap.thread-pool` | CLAP | `services` | yes (`clap-thread-pool.md`) | stable |
| `tutti.ext.clap.context-menu` | CLAP | `services` | yes (`clap-context-menu.md`) | stable |
| `tutti.ext.vst3.context-menu` | VST3 | `services` | yes (`vst3-context-menu.md`) | stable |
| `tutti.ext.vst3.message` | VST3 | `services` | yes (`vst3-message.md`) | stable |
| `tutti.ext.vst3.data-exchange` | VST3 | `services` | yes (`vst3-data-exchange.md`) | stable |
| `tutti.ext.vst3.progress` | VST3 | `services` | yes (`vst3-progress.md`) | stable |
| `tutti.ext.clap.undo` | CLAP | `services` | yes (`clap-undo.md`) | draft |
| `tutti.ext.clap.event-registry` | CLAP | `services` | yes (`clap-event-registry.md`) | stable |
| `tutti.ext.vst2.file-selector` | VST2 | `services` | yes (`vst2-file-selector.md`) | stable |
| `tutti.ext.au.async-instantiation` | AU | `load` | yes (`au-async-instantiation.md`) | stable |
| `tutti.ext.au.presentation` | AU | appendix B (`load`, `params`) | yes (`au-presentation.md`) | stable |
| `tutti.ext.clap.octave-number` | CLAP | no chapter yet | yes (`clap-octave-number.md`) | draft |
| `tutti.ext.clap.project-location` | CLAP | no chapter yet | yes (`clap-project-location.md`) | draft |
| `tutti.ext.clap.tuning` | CLAP | no chapter yet | yes (`clap-tuning.md`) | draft |
| `tutti.ext.clap.triggers` | CLAP | `params` (appendix B) | yes (`clap-triggers.md`) | draft |
| `tutti.ext.clap.extensible-audio-ports` | CLAP | `ports` (appendix B) | yes (`clap-extensible-audio-ports.md`) | draft |
| `tutti.ext.clap.scratch-memory` | CLAP | `services` (appendix B) | yes (`clap-scratch-memory.md`) | draft |
| `tutti.ext.clap.background-activation` | CLAP | `life` (appendix B) | yes (`clap-background-activation.md`) | draft |
| `tutti.ext.clap.background-progress` | CLAP | `services` (appendix B) | yes (`clap-background-progress.md`) | draft |
| `tutti.ext.clap.background-state-context` | CLAP | `state` (appendix B) | yes (`clap-background-state-context.md`) | draft |
| `tutti.ext.clap.flush-events` | CLAP | `notes` (appendix B) | yes (`clap-flush-events.md`) | draft |
| `tutti.ext.clap.gain-adjustment-metering` | CLAP | `services` (appendix B) | yes (`clap-gain-adjustment-metering.md`) | draft |
| `tutti.ext.clap.mini-curve-display` | CLAP | `editor` (appendix B) | yes (`clap-mini-curve-display.md`) | draft |
| `tutti.ext.clap.param-hovered` | CLAP | `params` (appendix B) | yes (`clap-param-hovered.md`) | draft |
| `tutti.ext.clap.params-origin` | CLAP | `params` (appendix B) | yes (`clap-params-origin.md`) | draft |
| `tutti.ext.clap.resource-directory` | CLAP | `services` (appendix B) | yes (`clap-resource-directory.md`) | draft |
| `tutti.ext.clap.webview` | CLAP | `editor` (appendix B) | yes (`clap-webview.md`) | draft |
| `tutti.ext.vst3.channel-context` | VST3 | no chapter yet | yes (`vst3-channel-context.md`) | stable |
| `tutti.ext.vst3.editor-extras` | VST3 | `editor` (appendix B, `IParameterFinder`; also `requestOpenEditor`, `IEditController2`) | yes (`vst3-editor-extras.md`) | stable |
| `tutti.ext.vst3.xml-representation` | VST3 | `params` (appendix B) | yes (`vst3-xml-representation.md`) | stable |
| `tutti.ext.vst3.units` | VST3 | `params`, `state` (appendix B, `IUnitHandler2`; also `IUnitInfo` selection, program data) | yes (`vst3-units.md`) | stable |
| `tutti.ext.vst3.routing-info` | VST3 | `ports` (`getRoutingInfo`; also `setIoMode`) | yes (`vst3-routing-info.md`) | stable |
| `tutti.ext.vst3.system-time` | VST3 | `services` | yes (`vst3-system-time.md`) | stable |
| `tutti.ext.clap.plugin-invalidation` | CLAP | `load` | yes (`clap-plugin-invalidation.md`) | draft |
| `tutti.ext.clap.plugin-state-converter` | CLAP | `load` | yes (`clap-plugin-state-converter.md`) | draft |
| `tutti.ext.vst3.wrappers` | VST3 | `load` (appendix B, `IVst3To*Wrapper`; also inter-app audio, test provider) | yes (`vst3-wrappers.md`) | stable |
| `tutti.ext.vst3.note-expression-types` | VST3 | `notes` (`INoteExpressionController`) | yes (`vst3-note-expression-types.md`) | stable |
| `tutti.ext.vst3.stream-attributes` | VST3 | `state` (`IStreamAttributes`) | yes (`vst3-stream-attributes.md`) | stable |
| `tutti.ext.vst3.wayland-frame` | VST3 | `editor` (`IWaylandHost`, `IWaylandFrame`) | yes (`vst3-wayland-frame.md`) | stable |

