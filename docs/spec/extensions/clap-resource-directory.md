# Extension `tutti.ext.clap.resource-directory`

Status: draft. Short name: `ext-clap-resource-directory`.
Format: CLAP only (`clap.resource-directory/1`; draft in CLAP 1.2.10, `ext/draft/`). No
other format has a host-given directory for a plugin's files: VST3, AU and VST2 plugins
keep resources in their state or in locations of their own (`state` §6). Promoted to a
neutral chapter if a second format has a project resource directory.

## 1. Model

```wit
enum sharing { shared, exclusive }
// facet of a CLAP instance:
resource resource-directory {
  set: func(sharing: sharing, path: option<string>);     // the app's level; absolute path
  directory: func(sharing: sharing) -> option<string>;   // wanted, else applied
  collect: func(all: bool) -> future<result<_, resource-error>>;
  shared-files: func() -> future<result<list<string>, resource-error>>;
  next: func() -> option<directory-request>;             // the plugin's requests, in order
  changed: func() -> future<_>;
}
variant directory-request { request(sharing), release(sharing) }
```

`resource-error` is a variant over the classes of `fund.error#4`-`#7` (refused: not
`loaded` or `active`, lost; unreached; declined; failed: a path that is not relative).

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-resource-directory.model#1`
2. The source of a directory is the app. A directory is a level per sharing, with wanted
   and applied; a null or empty path clears it. The host creates, copies and deletes no
   file. `ext-clap-resource-directory.model#2`
3. A shared directory is shared by every instance of the project and is for content that
   is read; an exclusive directory belongs to one instance and is for content it reads and
   writes. `ext-clap-resource-directory.model#3`
4. A path is absolute; one that is not is refused by name at the call.
   `ext-clap-resource-directory.model#4`
5. The directory stays valid until it is replaced or the instance is destroyed; it is not
   part of the plugin's state, so a new instance (reload, duplicate) is told its wanted
   directories after it is created. `ext-clap-resource-directory.model#5`
6. A duplicate has a directory of its own: the app copies the exclusive directory's
   contents to the new instance's directory (`state.duplicate#1`); the host copies none.
   `ext-clap-resource-directory.model#6`
7. A plugin's `request_directory` is answered at the call: true when the host queued the
   request for the app, in order, so that the host will perform it (resource-directory.h:
   "Returns true if the host will perform the request"); false when the queue is full
   (`op#4`) or the call came off `main` (`op#3`). A `release_directory` is kept for the app
   as well, and the host deletes nothing: the app decides what to do with an exclusive
   directory that was released. `ext-clap-resource-directory.model#7`
8. `collect` asks the plugin to put its resources into the directories; `all` includes the
   plugin's factory content. It is an answer, filled when the plugin's call returns. The
   app calls it before it saves a project. `ext-clap-resource-directory.model#8`
9. `shared-files` lists the files the plugin uses in the shared directory, as paths
   relative to it, for an app that garbage collects the shared directory. The host never
   deletes from the list itself. `ext-clap-resource-directory.model#9`

## 2. Operations

```
tags: [host -> plugin, main & loaded]       (set_directory, collect, get_files_count,
                                             get_file_path)
      [plugin -> host, main]                (request_directory, release_directory)
```

1. Applied is published after `set_directory` returns (`fund.wanted#3`); the plugin cannot
   refuse it. `ext-clap-resource-directory.op#1`
2. A `get_file_path` that answers -1 is a failed list: `shared-files` is *failed*. A path
   longer than the buffer the host gave (a fixed limit) is *failed* as well.
   `ext-clap-resource-directory.op#2`
3. A call made off `main` is counted in `fund.off-context-calls`; the requests only record
   and are kept, but `request_directory` is answered false there (`fund.context#9`).
   `ext-clap-resource-directory.op#3`
4. Requests of the plugin are queued in a capacity fixed at load; one past it is refused
   and counted in `ext-clap-resource-directory.overflow`.
   `ext-clap-resource-directory.op#4`

## 3. Format obligations

1. The plugin stores relative paths toward the resource directories in its state.
   (resource-directory.h) `ext-clap-resource-directory.header#1`
2. A plugin duplicated has its exclusive directory duplicated too; the app does it
   (`model#6`) and the host copies nothing. (resource-directory.h)
   `ext-clap-resource-directory.header#2`
3. The exclusive directory's content is managed by the plugin instance and is deleted when
   the instance is removed from the project; the shared directory's content is not managed
   by the host until every plugin using it is removed. The app does the deletion
   (`model#2`): the host deletes no file. (resource-directory.h)
   `ext-clap-resource-directory.header#3`
4. The filesystem's copy-on-write is used for an exclusive directory's duplication where
   it can be; the app's copy (`model#6`) may use it, and the host copies nothing.
   (resource-directory.h) `ext-clap-resource-directory.header#4`
5. The host may garbage collect the shared directory through the file list and takes great
   care before deleting a resource. (resource-directory.h)
   `ext-clap-resource-directory.header#5`
6. `set_directory` gets an absolute path, and null or blank clears the location; the
   directory is valid until overridden or the plugin is destroyed. (resource-directory.h)
   `ext-clap-resource-directory.header#6`
7. `release_directory` with the exclusive sharing lets the host delete the directory's
   content. (resource-directory.h) `ext-clap-resource-directory.header#7`
8. `request_directory` returns true if the host will perform the request.
   (resource-directory.h) `ext-clap-resource-directory.header#8`

### Ambiguous or silent

1. *What happens on release.* The header lets the host delete an exclusive directory after
   a release and leaves the decision open. The host deletes nothing (`model#7`): it is the
   app's disk. `ext-clap-resource-directory.amb#1`
2. *When the plugin is asked to collect.* The header gives the call and not the moment.
   The app asks (`model#8`); the host never collects on its own.
   `ext-clap-resource-directory.amb#2`
3. *Both sharings at once.* A plugin may hold a shared and an exclusive directory at the
   same time; the header does not forbid it, and the host keeps one level per sharing.
   `ext-clap-resource-directory.amb#3`

## 4. Hosting

1. The paths are the app's and name files in the app's file system; out of process they
   must be readable and writable by the server's process. A directory the server cannot
   use is a plugin-side failure and not the host's. The rules are the same in both
   hostings. `ext-clap-resource-directory.hosting#1`

## 5. Notices and counters

This extension raises no notice; `changed` is a wake for `next`.

| id | counter | counts |
|---|---|---|
| `ext-clap-resource-directory.counter#1` | `ext-clap-resource-directory.overflow` | plugin requests refused at a full queue |

## 6. Differences from the code today

- Absent. The extension is not queried and the host's interface is not offered; a plugin
  asking is answered null (`services.absent#1`). **Missing**.
