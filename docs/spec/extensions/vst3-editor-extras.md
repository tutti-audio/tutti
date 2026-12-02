# Extension `tutti.ext.vst3.editor-extras`

Status: draft. Short
name: `ext-vst3-editor-extras`. Format: VST3 (`IParameterFinder`, ivstplugview.h;
`IComponentHandler2::requestOpenEditor`, ivsteditcontroller.h; `IEditController2`,
ivsteditcontroller.h). Boundary: what a VST3 editor offers or asks beyond opening and sizing
it (`editor`). No other format has a hit test of the view, a request to open the editor, a
knob mode or a help and about box (`editor` §6 has no row for any). Each part is promoted to
`editor` when a second format gains it.

## 1. Model

```wit
enum knob-mode { circular, relative-circular, linear }   // kCircularMode (jump to the click),
                                                         // kRelativCircularMode, kLinearMode
variant ask-result { done, declined }
// parameter-at: a facet of an opened embedded editor (fund.capability#14), when the view
// answers IParameterFinder
resource parameter-finder { at: func(x: s32, y: s32) -> future<result<option<param-id>, ask-error>>; }
// the others: a facet of the VST3 instance whose controller answers IEditController2
resource controller-ui {
  set-knob-mode: func(m: knob-mode);                     // a level, wanted and applied
  has-help: func() -> capability-answer;
  has-about: func() -> capability-answer;
  open-help: func() -> future<result<_, ask-error>>;
  open-about: func() -> future<result<_, ask-error>>;
}
```

1. `parameter-at` is offered by an opened embedded editor whose view answers
   `IParameterFinder` (authoritative `queryInterface`, learned at open); otherwise absent as
   `declined`; for another format `not-expressible`. `ext-vst3-editor-extras.model#1`
2. `controller-ui` is offered when the controller answers `IEditController2` (learned at
   load); otherwise absent as `declined`; for another format `not-expressible`.
   `ext-vst3-editor-extras.model#2`
3. An editor's request to open is a notice `ext-vst3-editor-extras.open-requested`; its one
   source is the plugin, and the app decides whether to open (`editor.open`).
   `ext-vst3-editor-extras.model#3`

## 2. Operations

```
tags: [app -> host, main]          // at, set-knob-mode, has-*, open-*
      [plugin -> host, main]       // requestOpenEditor
```
1. `at(x, y)` asks the view which parameter lies at a position relative to the view, in the
   editor's units (`editor.vst3#3`); the answer is the parameter, or none when the view
   answers `kResultFalse`. It is an answer filled later (`fund.wait#1`) and changes nothing.
   The header says all Steinberg hosts need the interface for the "AI Knob".
   (ivstplugview.h) `ext-vst3-editor-extras.op#1`
2. `set-knob-mode(m)` is a level with wanted and applied: applied after the call returns on
   `main`. A plugin that answers `kResultFalse` does not support the mode; the level is
   given up with `fund.level-declined`, once. The facet's certainty is `unknown`
   (`fund.capability#13`). (ivsteditcontroller.h) `ext-vst3-editor-extras.op#2`
3. `has-help` and `has-about` ask with `onlyCheck` true and answer `supported` on
   `kResultTrue`, `declined` on `kResultFalse`; they open nothing. The host asks at load.
   (ivsteditcontroller.h) `ext-vst3-editor-extras.op#3`
4. `open-help` and `open-about` ask the plugin to open its help (a document or a web page)
   or its about box; `declined` when the plugin answers `kResultFalse`. They are answers
   filled later and the plugin opens what it opens, in its own window.
   (ivsteditcontroller.h) `ext-vst3-editor-extras.op#4`
5. `requestOpenEditor(name)` records one request; requests that arrive before the app reads
   the notice fold into one. A `name` other than the editor view type `"editor"` is refused
   with the format's invalid-argument result and counted in
   `ext-vst3-editor-extras.unknown-view`. The call is kept wherever it arrives, since it only
   records (`fund.context#9`). (ivsteditcontroller.h) `ext-vst3-editor-extras.op#5`

## 3. Format obligations

1. A plugin uses `requestOpenEditor` instead of an alert that blocks the program flow,
   especially when a project loads; the host opens the editor "the next time it's possible".
   (ivsteditcontroller.h) `ext-vst3-editor-extras.vst3#1`
2. The position `findParameter` takes is relative to the plugin's view. (ivstplugview.h)
   `ext-vst3-editor-extras.vst3#2`

*Ambiguous or silent.*
1. What the host does with a request when no app window is ready: the header says "the next
   time it's possible". The request stays recorded until the app reads it.
   `ext-vst3-editor-extras.amb#1`
2. What `kResultFalse` means for `findParameter`: the header gives no result code. It is
   taken as no parameter at the position. (practice, not in the header)
   `ext-vst3-editor-extras.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the view and the controller are in the server,
   the questions cross as answers and the request as a notice. `ext-vst3-editor-extras.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-vst3-editor-extras.notice#1` | `ext-vst3-editor-extras.open-requested` | the plugin asked the host to open its editor (`op#5`) | coalesced level |

| id | counter | counts |
|---|---|---|
| `ext-vst3-editor-extras.counter#1` | `ext-vst3-editor-extras.unknown-view` | `requestOpenEditor` calls naming another view type (`op#5`) |

## 6. Differences from the code today

- `IParameterFinder`: absent. The format crate documents it as a plugin-side interface the
  host would call and does not call it; the host application object does not claim it.
- `requestOpenEditor`: wired to the format host's queue as `RequestOpenEditor`, popped with
  the plugin's edits; whether anything above reads it is unverified. The `name` is ignored.
- `IEditController2`: absent (no call to `setKnobMode`, `openHelp` or `openAboutBox`).
