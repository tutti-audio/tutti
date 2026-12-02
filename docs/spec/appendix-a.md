# Appendix A. Grammar of the blocks a tool reads

Status: draft. A stub: fixed when the spec tool (an xtask) is written; until then the
examples in 00-conventions.md and the chapters are the form.

To fix here:
- the statement-id suffix (`` `fund.lifecycle#3` `` at the end of a statement or in a
  table's id column);
- the context tag grammar of §0.3 (ASCII);
- the operation block (signature, tag, capability, steps, errors, hosting, formats);
- the capability line (`capability: <name> (<tier>, learned at <when>)`);
- the format-mapping table (a row per concept, cited by chapter and concept because a row
  carries no statement id, `00-conventions.md` §0.2; the columns CLAP, VST3, AU, VST2,
  and where a hosting differs in/out of process; cells Mapped `<format spec id>`, N/A
  `<format spec citation>`, Missing; no cell is empty, and a bare N/A or a dash is not a
  cell);
- the retired statement (`*Retired: <why>*` in place of the statement, its id kept);
- the changelog.
