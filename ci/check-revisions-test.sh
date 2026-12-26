#!/usr/bin/env bash
# usage: ci/check-revisions-test.sh
#
# The test of check-revisions.sh: each case is a lockfile, and for some a README, written here,
# and pins what the check says of them.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
failed=0
git -C "$scratch" init -q

registry='registry+https://github.com/rust-lang/crates.io-index'

# git <repository> <revision asked for> [commit]: the source of a package of it.
git_source() {
  echo "git+https://github.com/tutti-audio/$1?rev=$2#${3:-$2}"
}

# package <name> [source]: a table of the lockfile; a package of a path has no source.
package() {
  printf '[[package]]\nname = "%s"\nversion = "0.1.0"\n' "$1"
  if [ -n "${2:-}" ]; then printf 'source = "%s"\n' "$2"; fi
  printf 'dependencies = [\n "serde",\n]\n\n'
}

# lock: writes the lockfile of the next case from the tables on standard input.
lock() {
  { printf 'version = 4\n\n'; cat; } >"$scratch/Cargo.lock"
}

# readme: writes the tracked README of the next cases from standard input.
readme() {
  cat >"$scratch/README.md"
  git -C "$scratch" add README.md
}

# expect <pass|fail> <case> [text the output holds]
expect() {
  local got=pass output
  output=$("$here/check-revisions.sh" "$scratch/Cargo.lock" 2>&1) || got=fail
  if [ "$got" != "$1" ] || ! grep -qF -- "${3:-}" <<<"$output"; then
    echo "FAILED: $2: expected $1 with '${3:-}', got $got:"
    echo "$output"
    failed=1
  else
    echo "ok: $2"
  fi
}

units=$(git_source tutti-units aaa)

lock < <(
  package tutti-units "$units"
  package tutti-tempo "$units"
  package tutti-rt-slot "$(git_source tutti-rt bbb)"
  # Two versions of a crate of the registry are not this check's concern.
  package syn "$registry"
  package syn "$registry"
  printf '[[patch.unused]]\nname = "tutti-units"\nversion = "0.1.0"\n'
)
expect pass "one revision of each repository" "2 tutti-audio repositories, 0 finding(s)"

lock < <(
  package tutti-units "$units"
  package tutti-tempo "$(git_source tutti-units ccc)"
)
expect fail "two revisions of a repository" \
  "tutti-units is taken 2 ways: $units, $(git_source tutti-units ccc)"

lock < <(
  package tutti-units "$(git_source tutti-units aaa000 aaa000)"
  package tutti-tempo "$(git_source Tutti-Units.git aaa aaa000)"
)
expect fail "one commit asked for two ways" "tutti-units is taken 2 ways: "

lock < <(
  package tutti-units "$units"
  package tutti-units "$registry"
)
expect fail "a crate from git and from the registry" "tutti-units is in Cargo.lock 2 times"

lock < <(
  package tutti-units
  package tutti-units "$units"
)
expect fail "a crate from git and from a path" "tutti-units is in Cargo.lock 2 times"

lock < <(package syn "$registry")
expect fail "no tutti-audio package" "Cargo.lock has no package of a tutti-audio repository"

commit=0123456789abcdef0123456789abcdef01234567
organization='https://github.com/tutti-audio'
lock < <(package tutti-units "$(git_source tutti-units "$commit")")

# dependency <repository> <rev>: a line of a manifest in a README.
dependency() {
  printf 'a-crate = { git = "%s/%s", rev = "%s" }\n' "$organization" "$1" "$2"
}

readme < <(dependency tutti-units "$commit")
expect pass "a README at the revision of the lockfile" "1 rev(s) in *.md compared, 0 skipped"

readme < <(dependency tutti-units 0123456)
expect pass "a short revision" "1 rev(s) in *.md compared, 0 skipped"

readme < <(printf 'text\n\n'; dependency tutti-units 0123457)
expect fail "a README at another revision" \
  "README.md:3: tutti-units at rev \"0123457\", Cargo.lock has $commit"

readme < <(dependency tutti-units "")
expect fail "an empty revision" "README.md:1: tutti-units at rev"

readme < <(printf '[dependencies.a-crate]\ngit = "%s/tutti-units.git"\nrev = "fff"\n' "$organization")
expect fail "a table of its own" "README.md:3: tutti-units at rev \"fff\""

readme < <(dependency tutti-graph fff)
expect pass "a repository the lockfile has not" "0 rev(s) in *.md compared, 1 skipped"

printf 'repository = "%s/tutti-units"\n' "$organization" >"$scratch/Cargo.toml"
readme < <(dependency tutti-units fff)
expect pass "the repository itself" "0 rev(s) in *.md compared, 1 skipped"
rm "$scratch/Cargo.toml"

readme < <(printf 'a-crate = { git = "%s/tutti-units" }\n' "$organization")
dependency tutti-units fff >"$scratch/untracked.md"
expect pass "no rev, and an untracked file" "0 rev(s) in *.md compared, 0 skipped"

rm "$scratch/Cargo.lock"
expect fail "no lockfile" "Cargo.lock"

exit $failed
