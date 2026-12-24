#!/usr/bin/env bash
# What an automatic fix of the compatibility tests may change (.github/workflows/compat-autofix.yml):
# only scripts and expectations that are there already, and only those of the scripts that failed.
# Run on the commit before it is pushed and again before it is merged.
#
# A script is run beside the Claude sign-in before anyone has read it, and what it types can start
# commands. So a changed script may type only what the same script typed before, and bare keys;
# anything else is for a person.
#
#   guard.sh FAILED BASE HEAD     FAILED: a file with the failed scripts' names, one per line
set -euo pipefail
export LC_ALL=C

failed="$1" base="$2" head="$3"
most=300

refuse() {
  echo "::error::$1" >&2
  exit 1
}

# The lines that say how Claude Code is started, without the time a script takes.
starts() {
  git cat-file blob "$1" | { grep -E '^[[:space:]]*#[[:space:]]*:' || true; } | { grep -Ev '^#: seconds [0-9]+$' || true; }
}

# A line with the length of its `ping` left out: how long a command runs may change.
timeless() {
  sed -E 's/ping -n [0-9]{1,3} 127\.0\.0\.1/ping -n N 127.0.0.1/g'
}

name_='[A-Za-z0-9_-]+'
key_='\\(e(\[[ABCDZ])?|r|t|x03|x15|x18\\x13|x7f)'
quiet_line="^(start|sleep [0-9]+|quiet [0-9]+ [0-9]+|resize [0-9]+ [0-9]+|(wait|need|gone) .+ [0-9]+|idle [0-9]+ $name_|watch [0-9]+ $name_|(snap|tscopy|agentcopy|live|taskfiles) $name_|send ($key_)+)\$"

script() {
  local before="$1" after="$2" path="$3" line
  [[ "$(starts "$before")" == "$(starts "$after")" ]] ||
    refuse "The fix changes how a script starts Claude Code (a \"#:\" line): $path."
  declare -A known=()
  # Also a last line without a newline, which `read` calls a failure and the recorder still reads.
  while IFS= read -r line || [[ -n "$line" ]]; do known["x$line"]=1; done < <(git cat-file blob "$before" | timeless)
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ -z "${known["x$line"]:-}" ]] || continue
    [[ -n "$line" ]] || continue
    # A comment, or the time the script takes (every other "#:" line was compared above).
    [[ "$line" != '#'* ]] || continue
    [[ "$line" =~ $quiet_line ]] || refuse "The fix types or runs something new, which is for a person: $path."
  done < <(git cat-file blob "$after" | timeless)
}

count=0
while IFS=$'\t' read -r meta path; do
  [[ -n "$meta" ]] || continue
  count=$((count + 1))
  read -r from to before after status <<< "$meta"
  # A plain file before and after: nothing new, deleted, renamed, executable or a link.
  [[ "$from" == ':100644' && "$to" == '100644' && "$status" == 'M' ]] ||
    refuse "Only existing test files may be changed: $path ($status, $from to $to)."
  [[ "$path" =~ ^tools/screen-recorder/(scripts/([a-z0-9-]+)\.txt|expect/([a-z0-9-]+)\.expect)$ ]] ||
    refuse "Not a compatibility script or expectation: $path."
  name="${BASH_REMATCH[2]}${BASH_REMATCH[3]}"
  grep -Fxq -- "$name" "$failed" || refuse "The script $name did not fail, so its files stay as they are."
  # A NUL would make git show the change as "binary", and a control character can hide text.
  [[ "$(git cat-file blob "$after" | tr -d '\000-\010\013-\037\177' | wc -c)" -eq "$(git cat-file -s "$after")" ]] ||
    refuse "A control character in $path."
  if [[ "$path" == *.txt ]]; then script "$before" "$after" "$path"; fi
done < <(git diff --raw --no-abbrev --no-renames "$base" "$head")
((count > 0)) || refuse 'The fix changes nothing.'

lines="$(git diff --numstat --text --no-ext-diff --no-textconv --no-renames "$base" "$head" | awk '{ n += $1 + $2 } END { print n + 0 }')"
((lines <= most)) || refuse "The fix changes $lines lines; at most $most are taken without a person."
echo "$count changed files, $lines changed lines: only tests of scripts that failed."
