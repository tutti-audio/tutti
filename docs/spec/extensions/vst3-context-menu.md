# Extension `tutti.ext.vst3.context-menu`

Status: draft. Short name: `ext-vst3-context-menu`. Format: VST3 (`IComponentHandler3`,
`IContextMenu`, `IContextMenuTarget`, `IContextMenuItem`; ivstcontextmenu.h). CLAP has a
context menu of its own, a different shape (the host owns the menu and asks the plugin for
its entries and then for the one chosen: `tutti.ext.clap.context-menu`); the spec does not
join them until the app asks for a neutral menu model. AU and VST2 have none (`services`
§5). Promoted to a neutral `services` section when that model exists.

## 1. Model

```wit
flags menu-item-flags { separator, disabled, checked, group-start, group-end }
  // group-start also sets disabled; group-end also sets separator (ivstcontextmenu.h)
record vst3-menu-item { name: string, tag: s32, flags: menu-item-flags, from-host: bool }
record vst3-menu-request {
  id: u64, param: option<param-id>,       // none: a generic menu
  items: list<vst3-menu-item>,                 // the host's pre-filled items, then the plugin's
  position: tuple<s32, s32>,              // relative to the top-left of the plugin's view
}
// on a VST3 instance whose host offers IComponentHandler3:
//   vst3-context-menu: func() -> result<context-menus, absent>
resource context-menus {
  next: func() -> option<vst3-menu-request>;     // in the order popped up
  changed: func() -> future<_>;             // ready when a request is waiting
  set-items: func(param: option<param-id>, items: list<vst3-menu-item>);  // a level: none is the generic menu
  choose: func(request: u64, index: u32);   // the user chose item `index`
  dismiss: func(request: u64);
}
```

1. The facet exists for every VST3 instance; a plugin asks for a menu through the
   component handler, never through a query. For any other format it is absent as
   `not-expressible`. `ext-vst3-context-menu.model#1`
2. A menu has two sources: the host (the items it may pre-fill: the header says "The host
   may pre-fill this context menu" and names "show automation for parameter" and "MIDI
   learn") and the plugin (the items it adds). A host with no items is allowed. A host
   item has no target; its choice is the app's. A plugin item has its target, called back
   with the item's tag. (ivstcontextmenu.h) `ext-vst3-context-menu.model#2`
3. The one source of the host's items is the app: it sets, per instance, the items for a
   parameter menu and for a generic menu as levels (`fund.wanted#2`), and the host copies
   the current set into each menu. The host has no items of its own: with none set, a menu
   starts with the plugin's items alone. (ivstcontextmenu.h: "The host may pre-fill this
   context menu with specific items", such as "show automation for parameter" and "MIDI
   learn")
   `ext-vst3-context-menu.model#3`
4. A request, the choice and the dismissal are commands, in the order made, never merged.
   `ext-vst3-context-menu.model#4`

## 2. Operations

```
tags: [plugin -> host, main]              // createContextMenu, every IContextMenu method
      [app -> host, main]                   // next, choose, dismiss
      [host -> plugin, main]                // executeMenuItem
```
1. `createContextMenu(view, param)` gives a new menu holding the host's items, or none when
   `view` is not the open editor view of this instance (the header requires a valid view), or
   when the host's open menus are at their capacity, counted in
   `ext-vst3-context-menu.refused`. A null `param` makes a generic menu.
   (ivstcontextmenu.h) `ext-vst3-context-menu.op#1`
2. `addItem` appends the item and its target; `getItemCount` and `getItem` give the items
   with their targets, a host item with none; `removeItem` removes the item. A plugin may
   read the host's items and put them into a menu of its own. (ivstcontextmenu.h)
   `ext-vst3-context-menu.op#2`
3. `popup(x, y)` takes coordinates relative to the top-left of the plugin's view, in the
   editor's units (`editor.vst3#3`). It does not wait for the user (`fund.wait#1`): it
   records a `vst3-menu-request` for the app and returns. (ivstcontextmenu.h)
   `ext-vst3-context-menu.op#3`
4. The app answers a request once: `choose(request, index)` or `dismiss(request)`. A
   plugin item chosen is run as `executeMenuItem(tag)` on its target, on `main`; a host item
   chosen calls nothing of the plugin's: "it will not be called for items of the host".
   (ivstcontextmenu.h) `ext-vst3-context-menu.op#4`
5. The host takes its own reference to each target at `addItem` and keeps it until the menu
   is answered or dismissed: a plugin releases its own reference at once after adding.
   (ivstcontextmenu.h, example) `ext-vst3-context-menu.op#5`
6. A request left open when the editor closes or the instance is closed or lost is
   dismissed, with no call to a target, and raises `ext-vst3-context-menu.dismissed`.
   `ext-vst3-context-menu.op#6`
7. A call made off `main` is counted (`fund.off-context-calls`) and not run: the menu
   answers none or the format's failure result (`fund.context#9`; it would have to do work
   and answer on the calling thread). `ext-vst3-context-menu.op#7`

## 3. Format obligations

1. The plugin releases the menu object the host returned. (ivstcontextmenu.h)
   `ext-vst3-context-menu.vst3#1`
2. A host that answers `isPlugInterfaceSupported` for `IComponentHandler3` offers menus
   (`services.vst3#1`); until it does, it answers no. (ivstpluginterfacesupport.h)
   `ext-vst3-context-menu.vst3#2`

*Ambiguous or silent.*
1. What `removeItem` matches: the header gives an item and a target. The host removes the
   first item with that tag and that target. (practice, not in the header)
   `ext-vst3-context-menu.amb#1`
2. Whether `popup` returns after the choice: the example's comment says it "waits a user
   interaction". The host returns at once (`op#3`); a plugin that needs the choice reads it
   in `executeMenuItem`. `ext-vst3-context-menu.amb#2`
3. How many menus may be open: the header says nothing. The host allows a capacity fixed at
   load. `ext-vst3-context-menu.amb#3`

## 4. Hosting

1. The same in both hostings; out of process the menu object and its targets stay in the
   server, the request crosses to the app, and the choice crosses back as a command.
   `ext-vst3-context-menu.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-vst3-context-menu.notice#1` | `ext-vst3-context-menu.dismissed` | a request was dismissed by the host (`op#6`); carries its id | ordered |

| id | counter | counts |
|---|---|---|
| `ext-vst3-context-menu.counter#1` | `ext-vst3-context-menu.refused` | `createContextMenu` calls refused (`op#1`) |

## 6. Differences from the code today

- Absent: `createContextMenu` answers null (`IComponentHandler3` is implemented and listed in
  `isPlugInterfaceSupported`'s answers, so the host says yes to an interface whose one call
  gives nothing; `vst3#2` and `services.vst3#1` call for no until the menu exists).
- `IContextMenu` and `IContextMenuTarget` are not implemented. No app surface.
