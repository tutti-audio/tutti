# Extension `tutti.ext.clap.context-menu`

Status: draft. Short name:
`ext-clap-context-menu`.
Format: CLAP only (`clap.context-menu/1`, compatibility id `clap.context-menu.draft/0`;
stable in CLAP 1.2.10, `ext/`). VST3's `IComponentHandler3` also builds menus but with a
different shape (a plugin-built menu object the host fills and shows); the two are not
joined until a neutral menu model is asked for. AU and VST2 have none.
Promoted to a neutral chapter when that model exists.

## 1. Model

```wit
variant menu-target { global, param(param-id) }
variant clap-menu-item {
  entry(menu-entry), check-entry(menu-check-entry), separator,
  begin-submenu(menu-label), end-submenu, title(menu-title),
}
record menu-entry       { label: string, enabled: bool, action: u32 }
record menu-check-entry { label: string, enabled: bool, checked: bool, action: u32 }
record menu-label       { label: string, enabled: bool }
record menu-title       { title: string, enabled: bool }
// facet of a CLAP instance:
resource context-menu {
  plugin-items: func(target: menu-target)
      -> future<result<list<clap-menu-item>, menu-error>>;       // the plugin's items
  perform: func(target: menu-target, action: u32) -> future<result<_, menu-error>>;
  // what the app gives the plugin's own menu, as a level per target kind:
  set-host-items: func(target: menu-target, items: option<list<clap-menu-item>>);
  popup-available: func(available: bool);
  // what the plugin asks of the app:
  next: func() -> option<clap-menu-request>;
  changed: func() -> future<_>;
}
variant clap-menu-request { perform(menu-target, u32), popup(menu-target, popup-place) }
record popup-place { screen: option<u32>, x: i32, y: i32 }   // x, y: see model#8
```

`menu-error` is a variant over the four classes of `fund.error#4`-`#7` (refused: wrong
stage, lost, undeclared parameter; declined: the plugin returned false; failed:
unbalanced submenu). The type names `clap-menu-item` and `clap-menu-request` are scoped
to this file: the VST3 menu file declares `vst3-menu-item` and `vst3-menu-request` of
other shapes. A `clap-menu-item` list is one flat sequence in the order the builder
received it.

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-context-menu.model#1`
2. A menu is the sequence of items one `populate` added. `begin-submenu` and
   `end-submenu` are balanced; a list that is not balanced is *failed* and is not
   shown. `ext-clap-context-menu.model#2`
3. An item's action id is the plugin's (or the host's) opaque number; the app gives it
   back with `perform` only for a menu it was given in. `ext-clap-context-menu.model#3`
4. The plugin's menu for a target is read when the app asks: the plugin's items depend
   on its state at that moment, so they are an answer and never a stored level.
   `ext-clap-context-menu.model#4`
5. The host's items for a target are a level the app gives (`set-host-items`), kept as
   wanted and answered to the plugin from the host's record without asking the app. With
   none given, the host adds no item. `ext-clap-context-menu.model#5`
6. A `perform` of a host action by the plugin and a `popup` request are commands carried
   to the app in order (`next`); neither waits for the app. `ext-clap-context-menu.model#6`
7. `popup-available` is a level the app gives: the answer to `can_popup`. It is false
   until set, and the app sets it again when it creates the plugin's window (the header:
   the answer "may depend upon the current windowing system ... invalidated after
   creating the plugin window"). The app sets it again when it closes the window too.
   (practice, not in the header) `ext-clap-context-menu.model#7`
8. A `popup` carries the position as the header gives it: relative to the plugin's
   window for an embedded editor, absolute otherwise, with the screen index.
   `ext-clap-context-menu.model#8`

## 2. Operations

```
tags: [app -> host, main & loaded]          (plugin-items, perform)
      [plugin -> host, main]                (populate, perform, can_popup, popup)
```

1. `plugin-items` and `perform` call the plugin on `main`; out of process they are answers
   filled when the server returns (`fund.wait#1`). `ext-clap-context-menu.op#1`
2. A host `populate` call from the plugin is answered at the call, on `main`, from the
   record of `model#5`; the host's items are added through the plugin's builder. It
   returns true. Off `main` it is not run: it is counted and answers false
   (`fund.context#9`). `ext-clap-context-menu.op#2`
3. A host `perform` call from the plugin returns true when it was queued to the app, and
   false when the capacity fixed at load is full (counted in
   `ext-clap-context-menu.overflow`). `ext-clap-context-menu.op#3`
4. `can_popup` answers `popup-available`; `popup` returns true when queued to the app and
   false when `popup-available` is false or the queue is full.
   `ext-clap-context-menu.op#4`
5. A builder item the host does not take is refused: `supports` answers true for every
   item kind the model has, so all six are taken. `ext-clap-context-menu.op#5`

6. A `perform` request a plugin makes on the app's own side carries the target and the
   action as the plugin gave them; the app maps them from the items it supplied
   (`model#5`). The host keeps no table of the items and gives the app no id of its own,
   because a fact has one record. `ext-clap-context-menu.op#6`

## 3. Format obligations

1. The builder is not thread-safe: it is used on the thread that provided it
   (context-menu.h: "must be used on the same thread as it was provided"), and only during
   the call that gave it. (practice, not in the header: the header names the thread, not
   the call) `ext-clap-context-menu.header#1`
2. `supports(kind)` answers whether the builder takes that item kind, and `add_item`
   returns true on success. (context-menu.h) `ext-clap-context-menu.header#2`
3. `populate` and `perform` with a null target mean the global context.
   (context-menu.h) `ext-clap-context-menu.header#3`
4. `perform` is given only an action that a `populate` before it provided. (context-menu.h)
   `ext-clap-context-menu.header#4`
5. A disabled entry is greyed out and not clickable; a disabled submenu is greyed out and
   shows no submenu. (context-menu.h) `ext-clap-context-menu.header#5`
6. `can_popup` is true only when the host can display a popup menu for the plugin; the
   value is read again after the plugin's window is created. (context-menu.h)
   `ext-clap-context-menu.header#6`
7. The host answers the extension by its stable and its compatibility id alike:
   `services.clap#1`. (context-menu.h) `ext-clap-context-menu.header#7`

### Ambiguous or silent

1. *Return values.* The header says "returns true on success" and defines nothing else.
   `populate` is true when the host added what it has, including nothing.
   `ext-clap-context-menu.amb#1`
2. *Order.* The header does not say where the host's items go among the plugin's. The
   host adds its items after the plugin's, and after a separator when both exist.
   (practice, not in the header) `ext-clap-context-menu.amb#2`
3. *A `perform` the plugin did not populate.* The header does not say what the plugin does;
   the host never sends one (`header#4`). `ext-clap-context-menu.amb#3`

## 4. Hosting

1. The same in both hostings: the plugin's callbacks are answered where the plugin runs
   from the host's record, so no callback waits for the app across the process edge.
   `ext-clap-context-menu.hosting#1`

## 5. Notices and counters

This extension raises no notice; `changed` is a wake for `next`.

| id | counter | counts |
|---|---|---|
| `ext-clap-context-menu.counter#1` | `ext-clap-context-menu.overflow` | menu requests refused at a full queue |

## 6. Differences from the code today

- Absent. The host does not offer the interface and does not query the plugin's: a
  plugin asking for the host's extension is answered null (`services.absent#1`).
  **Missing**.
