---
writer-chat-id: 5328964b-5fe4-4e06-8843-5cf92bdc9e7c
writer-chat-title: Plan the Q4 review
writer-chat-backend: claude
writer-chat-session-id: 5328964b-5fe4-4e06-8843-5cf92bdc9e7c
writer-chat-project: Demo
writer-chat-project-path: Projects/Demo
writer-chat-cli-version: "2.1.325"
writer-chat-model: claude-sonnet-5-5
writer-chat-created: 1794906725123
writer-chat-updated: 1794906785123
writer-chat-turns: 1
writer-chat-pinned: false
writer-chat-usage:
  inputTokens: "120"
  outputTokens: 45
  costUsd: 0.0123
writer-chat-preview: "Summarise the notes tagged #client."
---

<!-- writer:trimmed {"messages":2.0} -->
<!-- writer:session-changes {"files":[{"path":"Good.md","status":"modified","added":1,"removed":0},{"path":"Bad.md","status":"bogus","added":1,"removed":0}]} -->

## user · 2026-11-17 09:12
<!-- writer:msg {"id":"m-user-1","at":1794906725123,"selections":[{"path":"A.md","from":2.0,"to":3,"text":"ok"},{"path":"B.md","from":"2","to":3,"text":"str"}]} -->

Hello numbers.

<!-- writer:handoff {"from":"dev-a","to":"dev-b","epoch":2.0,"at":5000.0,"source":"agent","summary":"ok"} -->
<!-- writer:handoff {"from":"dev-a","to":"dev-b","epoch":2.0,"at":9007199254740993,"source":"agent","summary":"bad"} -->

## assistant · 2026-11-17 09:13
<!-- writer:msg {"id":"m-asst-1","at":1794906785123,"reason":"completed"} -->

Changed notes with a malformed changes summary.

<!-- writer:changes {"files":"x"} -->

## user · 2026-11-17 09:14
<!-- writer:msg {"id":"m-huge-at","at":9007199254740993} -->

Huge at falls back to the header time.
