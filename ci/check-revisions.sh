#!/usr/bin/env bash
# usage: ci/check-revisions.sh <Cargo.lock>
#
# The lockfile takes one revision of each tutti-audio repository. Two revisions of one repository
# are two sets of crates whose types do not unify, and one can come in through an upstream's own
# manifest, so the lockfile is read and not this repository's manifest. A repository is one
# `source` in the whole lock, the requested revision and the commit alike, and a tutti-audio
# package is in it once, whatever it comes from.
set -euo pipefail

lock=${1:?usage: ci/check-revisions.sh <Cargo.lock>}

awk -v organization='git+https://github.com/tutti-audio/' '
  function value(line) {
    sub(/^[a-z]+ = "/, "", line)
    sub(/"$/, "", line)
    return line
  }

  # Counts the [[package]] table that was being read.
  function record(    repository) {
    if (!inside) return
    inside = 0
    copies[name]++
    if (index(source, organization) != 1) return
    ours[name] = 1
    repository = substr(source, length(organization) + 1)
    sub(/[?#].*/, "", repository)
    sub(/\.git$/, "", repository)
    repository = tolower(repository)
    if ((repository, source) in seen) return
    seen[repository, source] = 1
    if (repository in ways) sources[repository] = sources[repository] ", " source
    else sources[repository] = source
    ways[repository]++
  }

  { sub(/\r$/, "") }
  /^\[/ {
    record()
    if ($0 == "[[package]]") { inside = 1; name = ""; source = "" }
  }
  inside && /^name = "/ { name = value($0) }
  inside && /^source = "/ { source = value($0) }

  END {
    record()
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
    print "check-revisions: " repositories + 0 " tutti-audio repositories, " findings + 0 " finding(s)"
    exit findings > 0
  }
' "$lock"
