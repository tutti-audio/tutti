#!/usr/bin/env bash
# usage: ci/check-revisions.sh <Cargo.lock>
#
# The lockfile takes one revision of each tutti-audio repository. Two revisions of one repository
# are two sets of crates whose types do not unify, and one can come in through an upstream's own
# manifest, so the lockfile is read and not this repository's manifest. A repository is one
# `source` in the whole lock, the requested revision and the commit alike, and a tutti-audio
# package is in it once, whatever it comes from.
#
# A `rev` that a tracked *.md file gives a dependency on a tutti-audio repository is the revision
# the lockfile has, or a prefix of it: what a reader copies builds with the types used here. A
# dependency is read from one line, `{ git = .., rev = .. }`, or from the lines of a table of its
# own. One on this repository, as the `Cargo.toml` beside the lockfile names it, or on one the
# lockfile has no package of, is skipped and counted. The lockfile's directory is in a git
# repository.
set -euo pipefail

lock=${1:?usage: ci/check-revisions.sh <Cargo.lock>}

cd "$(dirname "$lock")"
lock=./$(basename "$lock")

own=
if [ -f Cargo.toml ]; then
  own=$(sed -n 's|^repository = "https://github.com/tutti-audio/\([^"]*\)".*|\1|p' Cargo.toml)
fi

git rev-parse --is-inside-work-tree >/dev/null
documents=()
while IFS= read -r -d '' file; do
  documents+=("./$file")
done < <(git ls-files -z -- '*.md')

awk -v organization='git+https://github.com/tutti-audio/' \
  -v url='https://github.com/tutti-audio/' \
  -v own="$own" '
  function value(line) {
    sub(/^[a-z]+ = "/, "", line)
    sub(/"$/, "", line)
    return line
  }

  # The name a repository is known by, from what follows the organization in its URL.
  function named(rest) {
    sub(/[?#].*/, "", rest)
    sub(/\/$/, "", rest)
    sub(/\.git$/, "", rest)
    return tolower(rest)
  }

  # Counts the [[package]] table that was being read.
  function record(    repository, commit) {
    if (!inside) return
    inside = 0
    copies[name]++
    if (index(source, organization) != 1) return
    ours[name] = 1
    repository = named(substr(source, length(organization) + 1))
    commit = source
    sub(/^[^#]*#?/, "", commit)
    commits[repository] = commits[repository] " " commit
    if ((repository, source) in seen) return
    seen[repository, source] = 1
    if (repository in ways) sources[repository] = sources[repository] ", " source
    else sources[repository] = source
    ways[repository]++
  }

  # The string that `key = "..."` gives in `line`, in `found`; 0 when the line has no such key.
  function given(line, key) {
    if (!match(line, "(^|[{,[:space:]])" key "[[:space:]]*=[[:space:]]*\"[^\"]*\"")) return 0
    found = substr(line, RSTART, RLENGTH)
    sub(/"$/, "", found)
    sub(/^[^"]*"/, "", found)
    return 1
  }

  # Holds the revision `rev`, at `place`, to the lockfile.
  function compare(repository, rev, place,    list, count, i) {
    if (repository == tolower(own) || !(repository in commits)) {
      skipped++
      return
    }
    compared++
    count = split(commits[repository], list, " ")
    for (i = 1; i <= count; i++)
      if (rev != "" && index(list[i], rev) == 1) return
    print place ": " repository " at rev \"" rev "\", Cargo.lock has " list[1]
    findings++
  }

  # Ends a table of a document, comparing the dependency its lines gave.
  function close_table() {
    if (table_repository != "" && table_place != "")
      compare(table_repository, table_rev, table_place)
    table_repository = table_place = table_rev = ""
  }

  { sub(/\r$/, "") }

  FILENAME == ARGV[1] {
    if (/^\[/) {
      record()
      if ($0 == "[[package]]") { inside = 1; name = ""; source = "" }
    }
    if (inside && /^name = "/) name = value($0)
    if (inside && /^source = "/) source = value($0)
    next
  }

  # The lockfile is read by now.
  FNR == 1 { record(); close_table() }
  /^[[:space:]]*($|\[|```)/ { close_table() }

  {
    path = FILENAME
    sub(/^\.\//, "", path)
    repository = ""
    if (given($0, "git") && index(found, url) == 1) repository = named(substr(found, length(url) + 1))
    has_rev = given($0, "rev")
    if (index($0, "{")) {
      if (repository != "" && has_rev) compare(repository, found, path ":" FNR)
    } else {
      if (repository != "") table_repository = repository
      if (has_rev) { table_rev = found; table_place = path ":" FNR }
    }
  }

  END {
    record()
    close_table()
    for (repository in ways) {
      repositories++
      if (ways[repository] > 1) {
        print repository " is taken " ways[repository] " ways: " sources[repository]
        findings++
      }
    }
    for (name in ours) {
      if (copies[name] > 1) {
        print name " is in Cargo.lock " copies[name] " times"
        findings++
      }
    }
    if (!repositories) {
      print "Cargo.lock has no package of a tutti-audio repository"
      findings++
    }
    print "check-revisions: " compared + 0 " rev(s) in *.md compared, " skipped + 0 " skipped"
    print "check-revisions: " repositories + 0 " tutti-audio repositories, " findings + 0 " finding(s)"
    exit findings > 0
  }
' "$lock" ${documents[@]+"${documents[@]}"}
