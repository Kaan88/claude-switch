#!/usr/bin/env bash
# What an automatic fix of the compatibility tests may change (.github/workflows/compat-autofix.yml):
# only scripts and expectations that are there already, and only those of the scripts that failed.
# Run on the commit before it is pushed and again before it is merged.
#
#   guard.sh FAILED BASE HEAD     FAILED: a file with the failed scripts' names, one per line
set -euo pipefail

failed="$1" base="$2" head="$3"
most=300

refuse() {
  echo "::error::$1" >&2
  exit 1
}

count=0
while IFS=$'\t' read -r meta path; do
  [[ -n "$meta" ]] || continue
  count=$((count + 1))
  read -r from to _ _ status <<< "$meta"
  # A plain file before and after: nothing new, deleted, renamed, executable or a link.
  [[ "$from" == ':100644' && "$to" == '100644' && "$status" == 'M' ]] ||
    refuse "Only existing test files may be changed: $path ($status, $from to $to)."
  [[ "$path" =~ ^tools/screen-recorder/(scripts/([a-z0-9-]+)\.txt|expect/([a-z0-9-]+)\.expect)$ ]] ||
    refuse "Not a compatibility script or expectation: $path."
  name="${BASH_REMATCH[2]}${BASH_REMATCH[3]}"
  grep -Fxq -- "$name" "$failed" || refuse "The script $name did not fail, so its files stay as they are."
done < <(git diff --raw --no-abbrev --no-renames "$base" "$head")
((count > 0)) || refuse 'The fix changes nothing.'

changed="$(git diff --no-color --no-ext-diff --no-textconv --no-renames --unified=0 "$base" "$head" | grep -E '^[+-]' | grep -Ev '^(\+\+\+|---) ' || true)"
lines="$(printf '%s\n' "$changed" | wc -l)"
((lines <= most)) || refuse "The fix changes $lines lines; at most $most are taken without a person."
# The header lines say how Claude Code is started (its arguments and variables). Only the time a
# script takes may change without a person.
# (No `grep -q` in a pipe: it ends early, and pipefail would then read a match as none.)
if printf '%s\n' "$changed" | grep -E '^[+-][[:space:]]*#:' | grep -Ev '^[+-][[:space:]]*#: seconds [0-9]+[[:space:]]*$' > /dev/null; then
  refuse 'The fix changes how a script starts Claude Code (a "#:" line).'
fi
echo "$count changed files, $lines changed lines: only tests of scripts that failed."
