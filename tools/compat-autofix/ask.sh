#!/usr/bin/env bash
# Asks Claude Code once, without a shell, web access or any token but its own sign-in, and keeps
# its structured answer (.github/workflows/compat-autofix.yml).
#
#   ask.sh PROMPT SCHEMA TOOLS ANSWER [more claude options]
#
# Claude Code's output goes to a file, never to the log: this repository's logs are public.
set -euo pipefail

prompt="$1" schema="$2" tools="$3" answer="$4"
shift 4
[[ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]] || { echo '::error::The secret CLAUDE_CODE_OAUTH_TOKEN is not set.'; exit 1; }

raw="$(mktemp)"
trap 'rm -f "$raw"' EXIT
code=0
# --restricted: no tool that runs commands, no web access, no project settings, and the file tools
# stay inside this folder. The budget is counted at API prices, also with a subscription's token.
claude -p --max-budget-usd 15 --restricted --strict-mcp-config --no-session-persistence --permission-mode acceptEdits \
  --tools "$tools" --output-format json --json-schema "$schema" "$@" < "$prompt" > "$raw" 2> /dev/null || code=$?
if ((code != 0)) || ! jq -e '.is_error == false and (.structured_output | type == "object")' "$raw" > /dev/null 2>&1; then
  echo "::error::Claude Code gave no usable answer (exit $code, $(jq -r '.subtype // "no result"' "$raw" 2> /dev/null | tr -cd 'a-z_ ' | head -c 60))."
  exit 1
fi
jq '.structured_output' "$raw" > "$answer"
# The answer is published: it must not hold the sign-in. (No `grep -q` after the pipe: it ends
# early, and pipefail would then read a match as none.)
if grep -Fq -- "$CLAUDE_CODE_OAUTH_TOKEN" "$answer" || git diff | grep -F -- "$CLAUDE_CODE_OAUTH_TOKEN" > /dev/null; then
  rm -f "$answer"
  echo '::error::The answer held the sign-in: it was thrown away.'
  exit 1
fi
