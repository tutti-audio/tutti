# Extension `tutti.ext.vst3.wayland-frame`

Status: draft. Short name:
`ext-vst3-wayland-frame`. Format: VST3 (`IWaylandHost`, `IWaylandFrame`,
`kPlatformTypeWaylandSurfaceID`; iwaylandframe.h, iplugview.h, released 3.8.0). CLAP's
Wayland API is a window handle only and carries no connection or frame query (`editor` §6);
no other format has this. Promoted if a second format embeds a Wayland view.

## 1. Model

No facet and no app operation: the app gives a `wayland(surface)` window handle at
`editor.open` (glossary: `window-handle`) and the rest is the host's.

1. A native Wayland host acts as a client of the system compositor and as a compositor for
   the plugin: the plugin does not connect to the system compositor but to the host, through
   `IWaylandHost::openWaylandConnection`. (iwaylandframe.h) `ext-vst3-wayland-frame.model#1`
2. The editor is attached with the parent given as a `wl_surface` of the host's frame, whose
   role the host leaves unset; the plugin creates its own `wl_surface` and gives it the
   `wl_subsurface` role under the parent, and resizes the subsurface itself. (iwaylandframe.h,
   iplugview.h) `ext-vst3-wayland-frame.model#2`
3. An embedded open with a Wayland parent attaches the view under the platform type
   `WaylandSurfaceID`; a plugin that does not support that type refuses the open
   (`editor.open#4`). `ext-vst3-wayland-frame.model#3`

## 2. What the host owes

```
tags: [plugin -> host, main]       // IWaylandHost, IWaylandFrame (header: UI thread)
```
1. `IWaylandHost` is a singleton of the host, made by `IHostApplication::createInstance`, and
   the host passes its host application to the plugin at `setHostContext` of the factory, as
   the interface may be needed early. (iwaylandframe.h) `ext-vst3-wayland-frame.op#1`
2. `openWaylandConnection` answers a `wl_display` of the host's compositor; each call must
   be matched by `closeWaylandConnection` with that display. (iwaylandframe.h)
   `ext-vst3-wayland-frame.op#2`
3. `IWaylandFrame` is implemented by the host's frame object (`IPlugFrame`): it answers the
   parent `wl_surface` for the display; the first `xdg_surface` found in the surface
   hierarchy from the parent, with the parent's size and position relative to the top left
   of the plugin's surface; and the `xdg_toplevel` that holds the frame. The plugin must not
   change the state of anything it is given. (iwaylandframe.h) `ext-vst3-wayland-frame.op#3`
4. Where the host is not a Wayland host, it offers none of this and answers no for
   `IWaylandHost` (`services.vst3#1`); a plugin then gets only the other platform types.
   `ext-vst3-wayland-frame.op#4`
5. In process, the app is the Wayland host the plugin connects to (`model#1`). Out of
   process the plugin's view lives in the server and a Wayland parent is not given to it
   (`editor.hosting#2`): the editor opens in a server-owned top-level window, tied to the
   app's window by xdg-foreign where the compositor has it (`editor.hosting#3`).
   (iwaylandframe.h describes a native Wayland host only)
   `ext-vst3-wayland-frame.op#5`

## 3. Format obligations

1. The plugin uses the host's connection and not the system compositor's. (iplugview.h)
   `ext-vst3-wayland-frame.vst3#1`
2. The plugin gives the parent surface no state change and takes its own surface under it.
   (iwaylandframe.h) `ext-vst3-wayland-frame.vst3#2`

*Ambiguous or silent.*
1. Whether a host that embeds in an X11 window must also offer `IWaylandHost`: the header
   describes a native Wayland host only. It offers it only when it is native.
   `ext-vst3-wayland-frame.amb#1`

## 4. Hosting

1. The same in both hostings, except as `op#5` states. `ext-vst3-wayland-frame.hosting#1`

## 5. Counters and notices

This extension raises no notice and has no counter.

## 6. Differences from the code today

- Absent: no `IWaylandHost` or `IWaylandFrame`, and the editor's platform types the format
  crate offers do not include `WaylandSurfaceID` (the glossary's `wayland(surface)` has no
  VST3 mapping).
