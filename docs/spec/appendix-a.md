# Appendix A. Grammar of the blocks a tool reads

Status: draft. The grammar `cargo xtask check-conformance` reads (the spec tool,
`xtask/src/gates/tutti_spec.rs`). The forms are defined in `00-conventions.md`; this
appendix says which of them the tool reads and how. The tool reads `01-fundamentals.md`,
`chapters/*.md` and `extensions/*.md`, and nothing else; a statement elsewhere is not a row.

## A.1 Statements

A statement is one of two blocks, outside a fenced block.

- A numbered list item: a line that starts (up to three spaces of indent) with a number, a
  point and a space. The item continues over the lines that start with a space and ends at
  a line that does not (a blank line, the next item, a heading, a table). Its text is its
  lines joined by single spaces. The text ends with the statement id in backticks:

      statement-id = "`" item "#" n "`"
      item         = one or more of a-z 0-9 . -
      n            = one or more digits

  Only the last backticked id is the item's. An id earlier in the text is a reference. A
  numbered item that does not end with an id is an error, and so is an id used twice
  anywhere in the three sources.
- A table row whose first cell is a statement id in backticks. Its text is the other
  non-empty cells joined by ` | `.

The inventory row's id is `tutti.` and the statement id as written
(`tutti.state.model#1`, `tutti.ext-clap-tuning.model#1`). `tutti.ext.<format>.<name>` in
prose (`00-conventions.md` §0.7) is not an id.

## A.2 Retired statements

A statement whose text, once its leading `*` are removed, starts with `Retired` has no
row. Its id stays reserved: another statement with it is an error, and a test tag naming
it names no row.

## A.3 Kind and negation

The kind is the strongest of the words `MUST` (required), `SHOULD` (recommended) and `MAY`
(permitted) written in capitals and outside quotes. `MUST NOT` and `SHOULD NOT` keep their
kind and carry the fact `neg=1`. A numbered item with none of the words is `required`
(`00-conventions.md` §0.1); a table row with none has no kind.

## A.4 Context tag and hosting

Inside a fenced block, a line that starts `tags:` holds a context tag in square brackets:

    tags: [<caller> -> <callee>, <context> (& <condition>)*]

The tool reads the conditions after the first comma, split at `&`. `in-process` and
`!out-of-process` name the in-process hosting; `out-of-process` and `!in-process` the
out-of-process one. Text after the closing bracket is a comment. The tags of a block apply
to the statements below them until the next heading of level three or less. When the tags
of a block name exactly one hosting, each of its statements carries the fact `hosting=1`
(in process) or `hosting=2` (out of process): it holds in that hosting only. Otherwise it
carries no hosting fact and the tool takes it to hold in both (`fund.hosting#1`). The tool
does not read a format's mapping rows (A.7), so a statement of a format whose mapping
marks a hosting N/A (`fund.hosting#3`) is still asked for both, and is reported as passing
in one hosting only.

## A.5 Section, maturity and side

- `section` is the text of the nearest heading, without its `[marker]`.
- `maturity` is `draft` for a `###` heading marked `[draft]`, `stable` for one marked
  `[since X]`, else the file's `Status:` word.
- `side` of a new row is `format` for a format obligation (`<chapter>.<format>#<n>`) and
  for every statement of an extension (`ext-<format>-..`), else `host`. A person may write
  `app`. A `format` row is covered only by that format's run of the plugin contract.

## A.6 Files

The rows of `01-fundamentals.md` are `testing/conformance/tutti-fund.txt`; a chapter's are
`tutti-<name>.txt`, `<name>` the chapter short name its `Status:` line gives; all
extensions' are `tutti-ext.txt`.

## A.7 Forms the tool does not read

These are fixed by the examples in `00-conventions.md` and the chapters until a tool reads
them: the operation block (signature, steps, errors, hosting, formats), the capability
line (`capability: <name> (<tier>, learned at <when>)`), the format-mapping table (a row
per concept, cited by chapter and concept; no cell is empty), and the changelog.
