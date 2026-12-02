# 0. Conventions

Status: draft.

## 0.1 Conformance words

MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are used as in RFC 2119 and RFC 8174, and only
in capitals. A numbered step with no keyword is a MUST. Steps in an `audio` group also
carry the real-time contract (`fund.rt`). Text marked *Note*, *Rationale* or *Open issue*
is informative; everything else in a chapter, tables included, is normative.

A statement binds one of three parties, and says which:

- **the host**: tutti, everything below the app;
- **the app**: the program that uses tutti;
- **a format mapping**: the host's mapping of one plugin format (CLAP, VST3, AU, VST2)
  onto this spec.

The spec never binds a plugin. A plugin is untrusted; what it may do wrong is stated as
what the host does when it does (`fund.failure`).

A **language binding** is this spec expressed in one programming language (the Rust API
is the first). It follows the spec's statements and that language's idiom where a
statement leaves the form open (§0.4).

## 0.2 Statement ids

Every normative statement, and every row of a normative table, carries an id:

    <chapter>.<item>#<n>          e.g.  fund.lifecycle#3,  params.set#1

- `<chapter>` is the chapter's short name (`fund`, `params`, `state`, `transport`, ...).
  `<item>` is a model fact, operation or event of that chapter. `<n>` is unique within
  the item.
- A **format obligation** is a host duty one format's own text states and the neutral
  statements do not already imply. It sits in its chapter's "Format obligations" section,
  one subsection per format, with the id form `<chapter>.<format>#<n>` (`params.clap#1`,
  `process.au#3`; `<format>` is `clap`, `vst3`, `au` or `vst2`), and ends with the file
  of that format's headers it comes from, in a parenthesis. A format obligation binds only
  the host's mapping of that format. Where a format's text is ambiguous or silent on a
  point, the chapter's "Format text is ambiguous or silent" list states the host's choice
  and why, under the id form `<chapter>.amb#<n>`; a choice the header does not state is
  marked "(practice, not in the header)".
- An id is never renumbered or reused. A removed statement keeps its id in place with a
  one-line note (*Retired: <why>*), and the chapter's changelog says it was removed.
- **Exceptions to the id forms**, kept so that no existing id changes:
  - An extension file whose statements have one item may omit the item part
    (`ext-au-hot-map#1`, `ext-vst3-midi-learn#2`); a file with several items writes it
    (`ext-au-presentation.au#2`).
  - An extension file's format obligations are written `ext-<format>-<name>.<format>#n`;
    the CLAP extension files write `.header#n` for the same thing.
  - A row of a format-mapping table carries no id of its own: it is cited by chapter and
    concept (`timing` §6, row "seek"). A mapping row's cell is Mapped, N/A (with its
    citation) or **Missing**, never empty.
- Statements cite each other only by id. Section numbers are for reading, not citing.
- A test cites the ids it checks on its doc line, beside format-spec ids:
  `/// Spec: tutti.params.set#1, clap.plugin.process`. The `tutti.` prefix separates this
  spec's ids from the format-spec ids the conformance suite already uses.

## 0.3 Context tags

Every operation and event carries one tag, in ASCII:

    [<caller> -> <callee>, <context> (& <condition>)*]

- caller, callee: `app`, `host`, `plugin`, `server`.
- context: one of the contexts defined by `fund.context` (`main`, `control`, `audio`,
  `any`, `server-main`, `server-audio`).
- condition: a stage or sub-stage defined by `fund.lifecycle` (`loaded`, `active`,
  `idle`, `processing`, `lost`) or a hosting (`in-process`, `out-of-process`),
  optionally negated with `!`. Several conditions all hold: the only connective is `&`,
  never `|`, and a context (`control`, `main`) is never written as a condition. A rule
  that holds in several stages names the stage that contains them (`active` for `idle` or
  `processing`) or no condition. An operation whose context differs by hosting carries one
  tag per hosting, each with its hosting condition.
  A tag names no condition that `fund.lifecycle` does not define; the spec tool checks
  this.
- An operation on a catalog entry (before any load) names no condition.
- No tag carries `!lost`. Every operation on an instance is refused as *lost* when the
  instance is `lost` (`fund.error#13`), except the reads `life.lost#1` and `state.last#1`
  allow and `life.close`. A tag names `lost` only for an event about the loss.

Examples: `[app -> host, main & loaded]`, `[plugin -> host, any]`,
`[host -> plugin, audio & active & !processing]`.

## 0.4 Signatures

Signatures are written in WIT (WebAssembly Interface Types) syntax as notation: it is
language-neutral and has the shapes the host needs (`resource`, `borrow<T>`,
`result<T, E>`, `option<T>`, `variant`, `enum`, `flags`, `record`). `future<T>` (from the
component model's async proposal, not yet in released WIT) is used as notation for "an
answer filled later" (`fund.wait`). Nothing is generated from the signatures.

Units are named in the glossary (`glossary`) and used as type names: `frames`,
`normalized`, `bpm`, `sample-rate`, `param-id`. A signature never uses a bare float for a
quantity a unit covers.

Each operation says which of its parts are fixed (what is refused and by which error,
context, ordering, what is counted) and which a language binding chooses (method or free
function, arguments or builder, a typestate in place of a stage check, the spelling of
names).

## 0.5 Steps

Behaviour is a numbered list of steps grouped by context:

    control:  1. If <condition>, refuse with <error>.            #1
              2. Record <fact> as wanted.                         #2
    audio:    3. At the head of the next block, ...               #3

Vocabulary: **Let** (name a value), **Set** (change a model fact), **Refuse with E**
(return error E now; nothing changed), **Count in C** (add one to counter C; the
operation goes on), **Raise N** (emit notice N to the app), **Answer** (fill the
operation's `future`), **Assert** (a fact the spec guarantees; a false assert is a bug in
this spec, not behaviour).

## 0.6 Stability and versions

Every item carries one marker: `[since X]`, `[draft]` or `[deprecated since X: use Y]`.
`X` is the spec's version (`fund.version`). A draft item may change or go; a format
mapping or language binding MAY implement it. An item is never deprecated before its
replacement is stable.

## 0.7 Extensions

A concept only one format has is an extension (`fund.capability#19`). It has one spelling
everywhere:

- in prose and tables: `tutti.ext.<format>.<name>`, e.g. `tutti.ext.clap.thread-pool`;
- its file: `extensions/<format>-<name>.md`;
- its statement ids: the prefix `ext-<format>-<name>`, e.g. `ext-clap-transport-control.model#1`.

`<format>` is `clap`, `vst3`, `au` or `vst2`. `extensions/INDEX.md` lists every extension
a chapter names, with whether its file exists.

## 0.8 Notices and counters

Every notice, event and counter a chapter or extension names is a row of that chapter's
"Notices" table (`<chapter>.notice#<n>`: name, when raised, coalesced or ordered) or
"Counters" table (`<chapter>.counter#<n>`: name, what it counts). A chapter that names none
has no table.

## 0.9 Blocks a tool reads

These have a fixed form, so an xtask can build the indexes and the compliance matrix and
check that tests cite real ids: the statement id suffix, the context tag, the operation
block, the capability line, the format-mapping table and the changelog. Their grammar is
in `appendix-a.md`.

## 0.10 Files

- `00-conventions.md` (this file), `01-fundamentals.md` (`fund`), `06-glossary.md`;
- `chapters/*.md`, one per concept chapter, each with a format-mapping table and a Hosting section;
- `extensions/*.md`, one per extension, listed in `extensions/INDEX.md`;
- `appendix-a.md` (grammar of the blocks a tool reads), `appendix-b-unplaced.md` (format
  features not yet placed), `appendix-c-vst2-opcodes.md` (every VST2 opcode, Mapped, **Missing** or N/A);
- `README.md`: what the spec is and how to read it.
