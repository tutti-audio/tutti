# Editor

Status: draft. Chapter short name: `editor`.
Extensions named: `tutti.ext.clap.webview` (the `webview` arm of `editor.open`).

## 1. Model

```wit
// the plugin's presence facets (`fund.capability#14`), each answering whether that window
// API exists on the plugin: embedded-editor() / floating-editor() -> result<_, absent>
variant open-api {
  embedded(embedded-open),
  floating(floating-open),
  webview,                    // CLAP, `tutti.ext.clap.webview`: no window handle
}
record embedded-open { parent: window-handle, scale: option<content-scale>,
                       follows: option<size-limits> }
record floating-open { owner: option<window-handle>, title: option<string> }
variant opened-editor { embedded(opened-embedded), floating(opened-floating), webview(webview) }

// on the plugin handle: one operation, one window API chosen per call
open: func(plugin: borrow<plugin>, api: open-api)
        -> future<result<opened-editor, editor-error>>;

resource opened-embedded {
  size: func() -> editor-size;
  requested-size: func() -> option<editor-size>;      // latest plugin request
  resize: func() -> result<editor-resize, absent>;      // facet: host-initiated resize, hints
  scale: func() -> result<editor-scale, absent>;        // facet: content scale
  keys: func() -> result<editor-keys, absent>;          // facet: key forwarding
  close: func() -> future<_>;
}
resource opened-floating { close: func() -> future<_>; }
```

1. Embedded and floating are two presence facets of the plugin and two window APIs of the
   one `editor.open`; an instance may offer either, both or none, and the app chooses when
   both exist. `editor.model#1`
2. Presence at description is advisory (`unknown` where the catalog did not instantiate);
   at load the host learns it authoritatively and keeps it. `editor.model#2`
3. Scale, resize and keys are facets of an opened embedded editor (`fund.capability#14`).
   `editor.model#3`
4. Every editor operation runs on `main`. `editor.model#4`
5. At most one editor of an instance is open at a time; opening another is refused by
   name. `editor.model#5`

## 2. Operations

### editor.open   [draft]
```
tags: [app -> host, main]
```
1. The open is an answer; the calling thread never waits (`fund.wait#1`). `editor.open#1`
2. An embedded open attaches the plugin's view to `parent`; a floating open asks the
   plugin to show its own window, owned by `owner` where the OS and format allow.
   `editor.open#2`
3. The editor is always the instance that processes the audio: no copy is made.
   `editor.open#3`
4. A refusal names its cause (no such window API, the plugin refused, the instance lost,
   already open); no catch-all. `editor.open#4`
5. Releasing the answer before it completes closes the editor if it opened.
   `editor.open#5`
6. `editor.open` takes one window API choice (`open-api`). For a CLAP instance whose plugin
   declares the window API `webview` (`editor` §6, row "window APIs"), `webview` is one arm:
   it takes no window handle and its result is the `webview` facet of
   `tutti.ext.clap.webview` (`extensions/clap-webview.md`, `ext-clap-webview.model#7`)
   instead of an editor window. For any other instance or window API the arm is absent and
   the open is refused by name (`editor.open#4`). `editor.open#6`

### editor.close   [draft]
```
tags: [app -> host, main]
```
1. Closing detaches and destroys the plugin's view; completing the answer means it is
   gone. Releasing an opened editor closes it. `editor.close#1`
2. The app closes an embedded editor before it destroys the parent window; the host
   cannot check this. `editor.close#2`
3. A close by release is carried out on `main`. `editor.close#3`

### editor.request   [draft]
```
tags: [plugin -> host, any]
```
1. A plugin's size request is answered at the call, without waiting for the app.
   `editor.request#1`
2. The answer is *accepted* when the app's parent can take the size, and otherwise
   *rejected* with the size that stands. The app states at open whether its parent
   follows requests, and its limits (`follows`: none, or `size-limits`).
   `editor.request#2`
3. After accepting, the host applies the size before the request returns where the
   format requires it; the mapping row says where. `editor.request#3`
4. The app is told afterwards by the notice `editor.requested-size`, with the size
   asked and the answer given. `editor.request#4`

### editor.resize, editor.scale, editor.keys   [draft]
```
tags: [app -> host, main]
```
1. `resize` offers the plugin's hints (resizable per axis, aspect) and a host-initiated
   size the plugin may adjust; the answer is the size it took. `editor.resize#1`
2. `scale` tells the content scale of the parent window. `editor.scale#1`
3. `keys` forwards a key event and answers whether the plugin used it. `editor.keys#1`

## 3. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `editor.notice#1` | `editor.requested-size` | the plugin asked to be resized and the host answered (`editor.request#1`); carries the size asked and the answer | coalesced level (latest wins) |
| `editor.notice#2` | `editor.closed` | the plugin closed its own window, or the host closed the editor because the instance was lost; carries the reason | ordered |

3. The host raises `editor.closed` when the plugin closes its own window (CLAP `closed`
   from the plugin) or when the instance is lost, carrying the reason.
   `editor.notice#3`

This chapter has no counter.

## 4. Servicing

1. The host services an open editor's timers, file descriptors and idle calls on `main`
   within the main pump; the app calls nothing per editor (a VST2 editor's idle call is
   `editor.amb#4`). `editor.service#1`

## 5. Hosting

1. Out of process, the server shows the real instance's editor in a window it owns, or
   the plugin's own floating window. `editor.hosting#1`
2. Embedded out of process is offered only where the OS embeds a window of another
   process (X11; Windows child windows); elsewhere `embedded-editor` is absent in that
   hosting as `not-expressible` and the editor opens as a server-owned top-level window, owned by the app's
   window where the OS allows. This is a stated hosting difference (`fund.hosting#2`).
   `editor.hosting#2`
3. Where the OS cannot embed across processes, an out-of-process instance has the
   `floating-editor` facet for every format: the window is the server's own, holding the
   plugin's view. The app may give it a position and an owner window where the OS
   allows. This is a hosting difference in which facets exist (`fund.hosting#2`).
   `editor.hosting#3`

## 6. Format mapping

| concept | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| embedded | Mapped `gui.create(api, false)` | Mapped `IPlugView::attached` | Mapped `CocoaUI` `NSView` | Mapped `effEditOpen` |
| floating | Mapped `gui.create(api, true)` | N/A (`iplugview.h`: a view is attached to a parent; no floating call) | N/A (`AUCocoaUIView.h`: the factory returns an `NSView`, not a window) | N/A (`aeffect.h`: `effEditOpen` takes the parent window) |
| presence | `get_extension("clap.gui")` + `is_api_supported` | `createView(kEditor)` | `CocoaUI` property (after instantiation) | `effFlagsHasEditor` |
| resize (host) | Mapped `adjust_size` + `set_size` | Mapped `checkSizeConstraint` + `onSize` | N/A (`AUCocoaUIView.h`: the size is passed once, to `uiViewForAudioUnit:withSize:`) | N/A (`aeffect.h`: `effEditGetRect` reads the size; no resize opcode) |
| resize hints | Mapped `can_resize`, `get_resize_hints`; **Missing** `resize_hints_changed` | Mapped `canResize` | N/A (`AUCocoaUIView.h` has no hint call) | N/A (`aeffect.h` has no hint opcode) |
| plugin-requested size | Mapped `request_resize`, answered true or false at the call | Mapped `IPlugFrame::resizeView` | N/A (`AUCocoaUIView.h` has no host callback for a size) | Mapped `audioMasterSizeWindow`, answered 1 only if the host will apply it |
| after an accepted request | the host need not call `set_size` | `onSize` in the same call stack | N/A (no request: the row above) | the host applies the size |
| close | Mapped `gui.destroy` | Mapped `IPlugView::removed` | N/A (`AUCocoaUIView.h` has no close call) | Mapped `effEditClose` (`aeffect.h`: "no arguments"), dispatched once per open editor |
| knob mode | N/A (`gui.h` has no knob-mode call) | **Missing** `IEditController::setKnobMode`, `KnobModes` (`ivsteditcontroller.h`) | N/A (`AUCocoaUIView.h` has no knob-mode call) | **Missing** `effSetEditKnobMode` (`aeffectx.h`: "knob mode 0: circular, 1: circular relativ, 2: linear") |
| scale | Mapped `set_scale` (physical-pixel APIs only: `editor.clap#4`) | Mapped `IPlugViewContentScaleSupport::setContentScaleFactor` | N/A (`AUCocoaUIView.h` has no scale call) | N/A (`aeffect.h` has no scale opcode) |
| keys | N/A (`gui.h` has no key call) | Mapped `onKeyDown`/`onKeyUp`; **Missing** `onWheel`, `onFocus` | N/A (`AUCocoaUIView.h` has no key call) | Mapped `effEditKeyDown`/`Up` |
| floating owner | **Missing** `set_transient` | N/A (`iplugview.h` has no floating window) | N/A (`AUCocoaUIView.h` has no window) | N/A (`aeffect.h` has no floating window) |
| show/hide requests | **Missing** `request_show`/`request_hide` | N/A (`iplugview.h` has no such call) | N/A (`AUCocoaUIView.h` has no such call) | N/A (`aeffect.h` has no such opcode) |
| plugin closed window | Mapped `gui.closed` | N/A (`iplugview.h`: the plugin cannot close its view) | N/A (`AUCocoaUIView.h` has no such call) | N/A (`aeffect.h` has no such opcode) |
| window APIs | win32, cocoa, x11, wayland; **Missing** uikit, `get_preferred_api`, draft `clap.webview` | HWND, NSView, X11; **Missing** Wayland (`tutti.ext.vst3.wayland-frame`), `UIView`; N/A `HIView` (`iplugview.h` names it a Mac OS X `HIViewRef`; the OS removed it) | NSView; **Missing** AUv3 view controller | HWND, NSView, X11 |

## 7. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### CLAP

1. A request made from a thread other than `main` is answered as acknowledged; where it
   cannot be satisfied the host calls `set_size` to revert it. (gui.h) `editor.clap#1`
2. An embedded editor is shown in the header's order: `is_api_supported`, `create`,
   `set_scale` (physical-pixel APIs), `can_resize`, `set_size` where the plugin is resizable
   and a size is known, else `get_size`, `set_parent`, `show`; a floating editor calls
   `set_transient` and `suggest_title` after `create` instead; `get_size` is asked only
   after `create`; `destroy` ends it. (gui.h) `editor.clap#2`
3. When the plugin reports `closed` with `was_destroyed` true, the host calls `destroy` on
   `main`; the report may arrive from any thread. (gui.h) `editor.clap#3`
4. A size is physical pixels for `win32`, `x11` and `wayland` and logical for `cocoa` and
   `uikit`; for a logical API the host does not call `set_scale`. (gui.h) `editor.clap#4`
5. An X11 parent is a window that supports XEmbed. (gui.h) `editor.clap#5`

### VST3

1. The content scale factor may be set before or after the view is attached, and again
   whenever the scale changes while it is attached. (iplugviewcontentscalesupport.h)
   `editor.vst3#1`
2. When a plugin that takes a scale factor requests its new size, the host calls
   `onSize`. (iplugviewcontentscalesupport.h) `editor.vst3#2`
3. A view's size is in logical points on macOS and in pixels on Windows and Linux.
   (iplugview.h) `editor.vst3#3`
4. An X11 parent given to `attached` is a window that supports XEmbed. (iplugview.h)
   `editor.vst3#4`

### AU

1. The host reads the size of the `CocoaUI` property to learn how many view factories the
   unit publishes. (AudioUnitProperties.h) `editor.au#1`
2. Each open asks the factory for its own view, passing the preferred size; the view comes
   back retained once and the host releases it when the editor closes, and never reuses
   one view for two opens. (AUCocoaUIView.h) `editor.au#2`

## 8. Format text is ambiguous or silent

1. *CLAP.* Who resizes the parent after an accepted `request_resize`: the header says
   the host "doesn't have to call set_size()". The app resizes its parent, and the host
   does not call `set_size`. `editor.amb#1`
2. *VST3.* Whether the frame is set before the view is attached: the header allows a
   scale factor before the frame is set and gives no order of the two. The host sets
   the frame before it attaches. (practice, not in the header) `editor.amb#2`
3. *VST2.* When the editor rectangle is read: the header gives `effEditGetRect` and no
   stage. The host reads it after the editor opens as well as before. (practice, not in
   the header) `editor.amb#3`
4. *VST2.* When `effEditIdle` is called: the header gives the opcode with no arguments
   and no rule. The host calls it from its main pump while an editor is open and never
   otherwise. (practice, not in the header) `editor.amb#4`

## 9. Differences from the code today

- CLAP: a plugin's size request is always answered true (`editor.request#2`).
- VST3: the size is applied later on `main`, not in the request's call stack
  (`editor.request#3`).
- VST2: a size request is stored and answered 1 at once; the app applies it when it next polls (`editor.request#3`).
- Out of process, CLAP/VST3/AU editors are an editor-only second instance in the app
  (mirror, baseline, forwarding, deliberate leak): replaced by `editor.hosting#1`.
- Opening blocks the main thread (`block_on`, deadline-bounded served open).
- One trait with refusal defaults; presence in three places; `EditorCapabilities` all
  false by default; the plugin, not the app, picks floating.
- `PluginError(String)` catch-all in `EditorError`.
- A plugin-initiated close is not an app notice.
- Embedding across processes on Windows is not built.
- No contract case drives open, resize or scale in every format.
