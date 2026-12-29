#!/usr/bin/env bash
# Live facts for the server-mode campaign state file. It changes nothing in a checkout and fetches
# nothing: `origin/...` is what the last `git fetch` left. The issue and the pull requests are read
# from GitHub with `gh`.
# Usage: bash .agents/skills/writer-server-mode-campaign/scripts/snapshot.sh
# Optional: BASE_REF, CAMPAIGN_TASKS (folder of the agent's task lists in the worktree),
# CAMPAIGN_SUPERVISOR (the job runner's command) and CAMPAIGN_SUPERVISOR_DIR (its folder).
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
MAIN=$(cd "$(git -C "$HERE" rev-parse --path-format=absolute --git-common-dir)/.." && pwd) || exit 1
WT="$MAIN/.claude/worktrees/server-mode"
STATE="$MAIN/.claude/worktrees/server-mode-state.md"
REPO="Belphemur/writer-computer"
BASE="${BASE_REF:-origin/writer-computer-agents}"
TASKS="${CAMPAIGN_TASKS:-}"
SUPERVISOR="${CAMPAIGN_SUPERVISOR:-}"
SUPERVISOR_DIR="${CAMPAIGN_SUPERVISOR_DIR:-}"

echo "== time"; date '+%Y-%m-%d %H:%M %Z'
echo "== main"; git -C "$MAIN" rev-parse --abbrev-ref HEAD; git -C "$MAIN" rev-parse --short HEAD
echo "base($BASE)=$(git -C "$MAIN" rev-parse --short "$BASE")"
echo "state_file_exists=$(test -f "$STATE" && echo yes || echo no) ignored=$(git -C "$MAIN" check-ignore -q .claude/worktrees/server-mode-state.md && echo yes || echo no)"
echo "== lane"; test -d "$WT" || { echo "NO WORKTREE"; exit 0; }
echo "branch=$(git -C "$WT" branch --show-current) head=$(git -C "$WT" rev-parse --short HEAD) dirty=$(git -C "$WT" status --short | wc -l)"
echo "-- commits since base"
MB=$(git -C "$WT" merge-base "$BASE" HEAD 2>/dev/null || echo "$BASE")
git -C "$WT" log --format='%h %G? %s' "$MB..HEAD" 2>/dev/null | head -30
echo "coauthored=$(git -C "$WT" log "$MB..HEAD" --format=%B 2>/dev/null | grep -c Co-Authored-By)"
echo "== task board(s)"
if [ -n "$TASKS" ]; then
for f in "$WT/$TASKS"/tasks-*.json; do test -f "$f" || continue; python3 - "$f" <<'EOF'
import json,sys
try:
    d=json.load(open(sys.argv[1]))
except Exception as e:
    print(sys.argv[1], 'unreadable', e); raise SystemExit
print('file:', sys.argv[1].rsplit('/',1)[-1])
for t in d.get('tasks', []):
    print(' ', t.get('id'), t.get('status'), '|', (t.get('subject') or '')[:80])
EOF
done
else echo "CAMPAIGN_TASKS is not set"; fi
echo "== jobs"
if [ -n "$SUPERVISOR" ] && [ -n "$SUPERVISOR_DIR" ]; then
for jf in "$SUPERVISOR_DIR"/jobs/wc-server-mode-p*.json; do
  test -f "$jf" || continue
  job=$(basename "$jf" .json)
  # the job's name and its status are arguments of the program, never part of its text
  python3 - "$job" "$("$SUPERVISOR" status "$job" 2>/dev/null)" <<'EOF'
import json,sys
job, status = sys.argv[1:]
try:
    d = json.loads(status)
except ValueError:
    print(job, 'status-unreadable'); raise SystemExit
print(job, {k: d.get(k) for k in ('state','round','current_model','marker_found','final_report_exists')})
EOF
done
echo "== reports"
ls -1t "$SUPERVISOR_DIR"/reports/wc-server-mode-p*.md 2>/dev/null | head -20
echo "== watches"
pgrep -af "$SUPERVISOR watch wc-server-mode" || echo none
else echo "CAMPAIGN_SUPERVISOR and CAMPAIGN_SUPERVISOR_DIR are not set"; fi
echo "== issue 117"
gh issue view 117 --repo "$REPO" --json state,title --jq '"#117 \(.state) \(.title)"' 2>/dev/null || echo "issue #117 unreadable"
echo "== open server-mode PRs"
gh pr list --repo "$REPO" --head feat/server-mode --state open --json number,url --jq '.[] | "#\(.number) \(.url)"' 2>/dev/null || echo "pull requests unreadable"
