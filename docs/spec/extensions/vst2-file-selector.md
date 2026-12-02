# Extension `tutti.ext.vst2.file-selector`

Status: draft. Short
name: `ext-vst2-file-selector`. VST2 only: `audioMasterOpenFileSelector`,
`audioMasterCloseFileSelector`, `VstFileSelect`, `VstFileType`, `VstFileSelectCommand`
(`aeffectx.h`). No other format has a plugin ask the host for a file dialog: `services`
§5 row "file selector" is N/A for CLAP, VST3 and AU (the CLAP drafts that touch files are
`tutti.ext.clap.*`, not this). Promoted to `services` if a second format gains a plugin
request for a dialog.

## 1. Model

A VST2 plugin asks the host to show a file or directory selector and to give back the paths
chosen. The host hands the request to the app, which owns the dialog; the app's handler returns
the paths, or none.

```wit
enum file-command { load, save, load-multiple, select-directory }
record file-type {
  name: string, mac-type: string, windows-extension: string, unix-extension: string,
  mime-types: list<string>,
}
record file-request {
  command: file-command, title: string, initial-path: option<string>,
  types: list<file-type>, mac-creator: option<u32>,
}
resource file-selector {         // the facet; offered for every VST2 instance
  // The app's handler; `none` removes it. A level the app sets on `main`.
  set-handler: func(handler: option<file-handler>);
}
// Called by the host on `main`, inside the plugin's request; returns the selection.
// `none` is a cancelled selection.
type file-handler = func(request: file-request) -> option<list<string>>;
```

1. The facet exists for every VST2 instance; for any other format it is absent as
   `not-expressible`. `ext-vst2-file-selector.model#1`
2. A request is a command the handler answers by returning; the plugin makes one at a
   time, since its call does not return before the answer. `ext-vst2-file-selector.model#2`
3. A returned `none` is a cancelled selection. A `load`, `save` or `select-directory`
   request takes at most one path and `load-multiple` any number (more: `deliver#9`). The
   one path of `save` is practice, not in the header: the header gives `returnPath` for
   `load` and `select-directory` only. `ext-vst2-file-selector.model#3`
4. Retired with the polled form (an answer named a request id); the id is not reused.
   `ext-vst2-file-selector.model#4`
5. The host reads no file and writes none: the app does (`fund.state#3`).
   `ext-vst2-file-selector.model#5`

## 2. Delivery

```
open   [plugin -> host, main & active]    // audioMasterOpenFileSelector, from the editor
close  [plugin -> host, main]             // audioMasterCloseFileSelector
```

main:
1. A request that arrives off `main` is counted in `fund.off-context-calls` and answers 0
   (the header returns "1 if supported"), because it needs an answer on the calling thread (`fund.context#9`).
   `ext-vst2-file-selector.deliver#1`
2. A request whose structure the host cannot read is answered 0 and counted in
   `ext-vst2-file-selector.refused`: a negative or inconsistent count of file types, or a
   null list given with a positive count. Strings are read at most as far as their fields
   are long (`title` 1024; `name`, `mime` 128; the extensions and the Mac type 8).
   `ext-vst2-file-selector.deliver#2`
3. Otherwise the host calls the app's handler with the request, on `main`, inside the
   plugin's call, and answers 1 when the handler returns. The host starts no thread, runs
   no event loop and waits on nothing: the handler is the app's own code, which shows the
   app's dialog as the app's toolkit does. (practice, not in the header: aeffectx.h says
   only "1 if supported" and names no blocking) `ext-vst2-file-selector.deliver#3`
4. The paths the app gave are written into the plugin's own `returnPath` up to
   `sizeReturnPath` bytes, terminator included, when the plugin supplied one; otherwise
   the host keeps the memory for `returnPath` or `returnMultiplePaths` and frees it at
   `close`. A path that does not fit is refused: the host answers 0.
   `ext-vst2-file-selector.deliver#4`
5. `nbReturnPath` is the number of paths given; a cancelled selection answers 1 with
   `nbReturnPath` 0. (practice, not in the header) `ext-vst2-file-selector.deliver#5`
6. `close` frees what `open` allocated for that request, and nothing else; a `close` for a
   request that allocated nothing is ignored. `ext-vst2-file-selector.deliver#6`

7. With no handler set, a request answers 0 and `canDo("openFileSelector")` answers
   "no": the capability is the app's to give. `ext-vst2-file-selector.deliver#7`
8. This is the spec's one call the host makes into app code inside a plugin's call. The
   handler makes no call on the instance that asked: such a call is refused by name as
   `in-request`, a cause of every `*-error` (glossary, "Errors"). Other instances and the app's own state are the
   handler's to use. `ext-vst2-file-selector.deliver#8`
9. A handler that returns more than one path for a command other than `load-multiple`
   is a cancelled selection, counted in `ext-vst2-file-selector.refused`.
   `ext-vst2-file-selector.deliver#9`
10. A plugin lost while the handler runs has its selection dropped; the handler's return
    is ignored. `ext-vst2-file-selector.deliver#10`

*Note.* The handler is synchronous, as VST2 assumes. The polled form (`next`, `changed`,
`answer`) is gone: it could not answer a call that returns only after the selection.

## 3. Format obligations

Each statement binds the host's mapping of VST2 only.

1. The call returns 1 if the host supports file selection. (aeffectx.h)
   `ext-vst2-file-selector.vst2#1`
2. With `returnPath` null, the host allocates the memory and the plugin must call the
   close opcode; the same holds for `returnMultiplePaths`. (aeffectx.h)
   `ext-vst2-file-selector.vst2#2`
3. `returnPath` is used with `load` and `select-directory`, `returnMultiplePaths` with
   `load-multiple`; `sizeReturnPath` is the size of the memory allocated for return paths.
   (aeffectx.h) `ext-vst2-file-selector.vst2#3`
4. A host that answers "can do" to the file selector strings implements the call
   (`services.vst2#1`). (aeffectx.h) `ext-vst2-file-selector.vst2#4`

### Format text is ambiguous or silent

1. *Thread:* the header gives none. The host serves the call on `main` only, and where the
   plugin is in its editor (practice: that is where VST2 plugins call it).
   (practice, not in the header) `ext-vst2-file-selector.amb#1`
2. *What 1 means:* the header says "1 if supported", which says nothing about a cancelled
   dialog. `deliver#5` is the host's choice. (practice, not in the header)
   `ext-vst2-file-selector.amb#2`
3. *`save`:* the header does not say whether the path is of an existing file; the host
   passes on what the app gives and checks nothing. `ext-vst2-file-selector.amb#3`
4. *`macCreator`, `reserved`, `future`:* the host reads `macCreator` only to pass it on and
   writes none of the others. `ext-vst2-file-selector.amb#4`

## 4. Hosting

VST2 is in process only (`fund.hosting#3`). `ext-vst2-file-selector.hosting#1`

## 5. Counters

| id | counter | counts |
|---|---|---|
| `ext-vst2-file-selector.counter#1` | `ext-vst2-file-selector.refused` | requests answered 0 for a structure the host cannot read |
| `ext-vst2-file-selector.counter#2` | retired | the `unanswered` counter went with the polled form: no request outlives its call |
| — | off-thread calls | counted with every other callback in `fund.off-context-calls` |

This extension raises no notice.

## 6. Differences from the code today

- `OpenFileSelector` and `CloseFileSelector` are bound in tutti-vst2-ffi (audioMaster
  opcodes) and answered 0 at once: **Missing**. `canDo` answers "no" for both strings, which
  agrees with `vst2#4` while the call is Missing. No request reaches the app.
