#!/usr/bin/env bash
# Read-only live facts for the server-mode campaign state file.
# Usage: bash .agents/skills/writer-server-mode-campaign/scripts/snapshot.sh (repo checkout) or the Hermes profile copy
set -u
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
MAIN="$HOME/workspace/writer-computer"
WT="$MAIN/.claude/worktrees/server-mode"
STATE="$MAIN/.claude/worktrees/server-mode-state.md"
REPO="Belphemur/writer-computer"
BASE="${BASE_REF:-origin/writer-computer-agents}"

echo "== time"; date '+%Y-%m-%d %H:%M %Z'
echo "== main"; git -C "$MAIN" rev-parse --abbrev-ref HEAD; git -C "$MAIN" rev-parse --short HEAD; git -C "$MAIN" fetch origin -q 2>/dev/null || true
echo "base($BASE)=$(git -C "$MAIN" rev-parse --short "$BASE")"
echo "state_file_exists=$(test -f "$STATE" && echo yes || echo no) ignored=$(git -C "$MAIN" check-ignore -q .claude/worktrees/server-mode-state.md && echo yes || echo no)"
echo "== lane"; test -d "$WT" || { echo "NO WORKTREE"; exit 0; }
echo "branch=$(git -C "$WT" branch --show-current) head=$(git -C "$WT" rev-parse --short HEAD) dirty=$(git -C "$WT" status --short | wc -l)"
echo "-- commits since base"
MB=$(git -C "$WT" merge-base "$BASE" HEAD 2>/dev/null || echo "$BASE")
git -C "$WT" log --format='%h %G? %s' "$MB..HEAD" 2>/dev/null | head -30
echo "coauthored=$(git -C "$WT" log "$MB..HEAD" --format=%B 2>/dev/null | grep -c Co-Authored-By)"
echo "== task board(s)"
for f in "$WT"/.pi/tasks/tasks-*.json; do test -f "$f" || continue; python3 - "$f" <<'EOF'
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
echo "== jobs"
for jf in "$HOME"/.pi/supervisor/jobs/wc-server-mode-p*.json; do test -f "$jf" || continue; j=$(basename "$jf" .json); s=$(pi-supervisor status "$j" 2>/dev/null || echo '{}'); python3 -c "import sys,json;d=json.loads(sys.argv[1] or '{}');print('$j', {k:d.get(k) for k in ('state','round','current_model','marker_found','final_report_exists')})" "$s" 2>/dev/null || echo "$j status-unreadable"; done
echo "== reports"
ls -1t "$HOME"/.pi/supervisor/reports/wc-server-mode-p*.md 2>/dev/null | head -20
echo "== issue 117"
gh issue view 117 --repo "$REPO" --json state,title --jq '"#117 \(.state) \(.title)"' 2>/dev/null || echo "issue #117 unreadable"
echo "== open server-mode PRs"
gh pr list --repo "$REPO" --head feat/server-mode --state open --json number,url --jq '.[] | "#\(.number) \(.url)"' 2>/dev/null || true
echo "== watches"
pgrep -af 'pi-supervisor watch wc-server-mode' || echo none
