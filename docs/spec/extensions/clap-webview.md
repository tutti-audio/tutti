# Extension `tutti.ext.clap.webview`

Status: draft. Short name: `ext-clap-webview`.
Format: CLAP only (`clap.webview/3` and the window API `webview` of `clap.gui`; draft in
CLAP 1.2.10, `ext/draft/`). No other format has a plugin editor that is a web page the
host shows: VST3, AU and VST2 editors are native windows (`editor` §6). Promoted to the
Editor chapter if a second format has a web editor.

## 1. Model

The editor of a plugin that uses it is not a window the plugin draws in a parent handle:
the plugin supplies a start page and the resources of that page, and exchanges messages
with it. The app owns the web view.

```wit
record web-resource { mime: string, data: list<u8> }
// facet of an open editor (fund.capability#14), opened with the window API `webview`:
resource webview {
  uri: func() -> string;                                  // the start page, read at open
  resource: func(path: string) -> future<result<web-resource, webview-error>>;
  post: func(message: list<u8>) -> result<_, webview-error>;   // the page to the plugin
  next: func() -> option<list<u8>>;                       // the plugin to the page, in order
  changed: func() -> future<_>;
}
```

`webview-error` is a variant over the classes of `fund.error#4`-`#7` (refused: not open,
carrier full, lost; declined; failed: a resource streamed in part).

1. The facet is a facet of the open editor, obtained when the editor is opened with the
   window API `webview` and not otherwise; for another window API it is absent as
   `not-expressible`. The plugin's declared window APIs say whether it offers `webview` (`editor` §6, row
   "window APIs").
   `ext-clap-webview.model#1`
2. The size of the editor is the logical size the window API gives; the host sets no
   content scale on a web editor (the scale of `editor.scale#1` is not told). The host uses
   the plugin's sizing methods for it as for any window API (webview.h: "The pointer in
   clap_window must be NULL, but sizing methods are useful").
   `ext-clap-webview.model#2`
3. The start page is read once, at open, at its full length: a read that was truncated is
   repeated with the length the plugin returned, so the app never sees a cut address. A
   `get_uri` that answers 0 or less (an error) fails the open of the editor as *declined*:
   no message is sent or accepted. `ext-clap-webview.model#3`
4. A resource the web view asks for is read from the plugin by absolute path, with any
   path prefix the app's view added removed; the answer is the media type and the whole
   content. A resource the plugin gives in part is *failed* and not delivered.
   `ext-clap-webview.model#4`
5. Messages are commands carried in order in both directions, never merged, bounded and
   never waited on: a message to the plugin that finds the carrier full is refused at the
   call by name; a message from the plugin past the capacity fixed at load is refused and
   counted in `ext-clap-webview.dropped`. `ext-clap-webview.model#5`
6. A message to the web view is refused (false to the plugin) while the web view is not
   open; no message is sent or accepted before the plugin has been asked for its start
   page. `ext-clap-webview.model#6`

7. An editor is opened one way: `editor.open` takes the window API, and `webview` is one
   arm of it. That arm takes no window handle, and its result is this facet instead of a
   window (`editor.open#6`). `ext-clap-webview.model#7`

## 2. Operations

```
tags: [app -> host, main]                      (uri, resource, post)
      [host -> plugin, main]                   (get_uri, get_resource, receive)
      [plugin -> host, main]                   (send)
```

1. The calls on the plugin are made on `main`; out of process they are answers filled by
   the server (`fund.wait#1`). `ext-clap-webview.op#1`
2. A resource crosses the process edge whole, bounded by the host's limit
   (`fund.error#11`); one past it is refused before it is handed.
   `ext-clap-webview.op#2`
3. A plugin `send` made off `main` is not run: it is counted in `fund.off-context-calls`
   and answers false (`fund.context#9`). `ext-clap-webview.op#3`
4. A `send` while the editor is not open answers false. `ext-clap-webview.op#4`

## 3. Format obligations

1. `get_uri` is called at least once before any message is sent or accepted.
   (webview.h) `ext-clap-webview.header#1`
2. An absolute URI, `data:` and, on local systems, `file:` ones included, is always
   supported; a relative URI with an absolute path is resolved by `get_resource`. The host
   may serve those under any scheme or prefix and may translate `file:` URIs to another
   scheme or root. (webview.h) `ext-clap-webview.header#2`
3. A page assumes no particular absolute path, only the relative paths between its
   resources. (webview.h) `ext-clap-webview.header#3`
4. `get_uri` returns the full length of the address with its terminator, or 0 or less for
   an error; a value above the capacity means the result was truncated; capacity 0 may
   pass a null buffer to ask the length. (webview.h) `ext-clap-webview.header#4`
5. `get_resource` is given an absolute path with the host's prefix removed, writes the
   media type if the capacity is enough and streams the content; it returns true only if
   the media type and the whole content were given. (webview.h)
   `ext-clap-webview.header#5`
6. A message reaches the web view as a standard `MessageEvent` with an `ArrayBuffer`; the
   page posts back through `window.parent.postMessage` with an `ArrayBuffer` or a typed
   array. (webview.h) `ext-clap-webview.header#6`
7. `receive` is called for a web view that is open and ready to receive replies; `send`
   fails when the web view is not open. (webview.h) `ext-clap-webview.header#7`
8. The window API `webview` takes a window whose pointer is null and a logical size; the
   host does not call `set_scale`; "sizing methods are useful" (`model#2`). (webview.h)
   `ext-clap-webview.header#8`

### Ambiguous or silent

1. *Media type buffer.* The header gives the buffer's capacity to the plugin and no size.
   The host gives room for a media type's longest registered form; one longer is *failed*.
   (practice, not in the header) `ext-clap-webview.amb#1`
2. *Message size.* No limit is named. A message past the host's limit fixed at load is
   refused by name (`fund.error#11`). `ext-clap-webview.amb#2`
3. *Ready.* The header says the web view must be "open and ready to receive replies" and
   does not say how the host knows. The app says so with its first `post`; a `send` before
   it answers false. (practice, not in the header) `ext-clap-webview.amb#3`

## 4. Hosting

1. The same in both hostings; out of process the editor is the server's editor
   (`editor.hosting#1`) and the page, the resources and the messages cross the edge in
   order. `ext-clap-webview.hosting#1`

## 5. Notices and counters

This extension raises no notice; `changed` is a wake for `next`.

| id | counter | counts |
|---|---|---|
| `ext-clap-webview.counter#1` | `ext-clap-webview.dropped` | plugin messages refused at a full capacity |

## 6. Differences from the code today

- Absent. The window API `webview` is not offered by the editor and the extension is not
  queried; the editor handles one native window API per target (`win32`, `cocoa` or `x11`; `wayland` and `uikit` are not bound; `editor` §6).
  **Missing**.
