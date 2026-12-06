# Plugin hosting spec

This is the contract between an app and a plugin host over CLAP, VST3, Audio Units and
VST2. It is written without reference to any language or format: each concept is stated
once as an operation, its failure rules and its real-time obligations, and a mapping table
says how each format carries it. tutti's Rust API derives from it.

## How to read it

- `00-conventions.md` fixes the form: conformance words, statement ids, context tags,
  operation blocks and mapping tables. Read it first.
- `01-fundamentals.md` (`fund`) holds what every chapter relies on: parties, contexts,
  stages, capability, errors, waiting, the real-time contract and hosting.
- `06-glossary.md` declares every shared term and type once.
- `chapters/` has one file per concept. Each has a short name that prefixes its ids.

| short name | file |
|---|---|
| `load` | `chapters/loading.md` |
| `life` | `chapters/lifecycle.md` |
| `process` | `chapters/processing.md` |
| `transport` | `chapters/transport.md` |
| `notes` | `chapters/notes.md` |
| `params` | `chapters/parameters.md` |
| `ports` | `chapters/ports.md` |
| `state` | `chapters/state.md` |
| `editor` | `chapters/editor.md` |
| `midimap` | `chapters/midi-mapping.md` |
| `timing` | `chapters/latency-tail.md` |
| `services` | `chapters/host-services.md` |

- `extensions/` has one file per concept that one format alone has, named
  `tutti.ext.<format>.<name>`. `extensions/INDEX.md` lists them with the chapter that names
  each and the status of the feature in its format's headers.
- `appendix-a.md` is the grammar of the blocks a tool reads, `appendix-b-unplaced.md` the
  format features no chapter or extension has placed yet, and `appendix-c-vst2-opcodes.md`
  every VST2 opcode with where it is mapped.

## Statement ids

A numbered statement carries an id such as `fund.lifecycle#3`: the file's short name, the
section, and the statement's number. Tests and other statements cite a rule by its id. An
id is never renumbered or reused; a removed statement keeps its id with a note that it is
retired.

## Mapping tables

A row of a mapping table is one concept and each cell is one format's answer. Mapped means
the format carries it, with the header's own name for it, and the spec's model covers it
(a mapping row or a statement names it). **Missing** means the format has it and the
spec's model does not cover it yet: work to do in the spec first. Neither word speaks of
the code: what the code issues, reads or answers is in the chapter's "Differences from the
code today". N/A means the format's own header rules it out, with the citation. No cell is
empty and no feature is declined by choice.

## Differences from the code today

A section of this name in a chapter or an extension says where the code does not yet
follow the statements. It names the crates and items concerned and states each gap
plainly; the statements stand either way.
