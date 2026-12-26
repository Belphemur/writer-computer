---
writer-chat-id: 5328964b-5fe4-4e06-8843-5cf92bdc9e7c
writer-chat-title: Malformed headers
writer-chat-created: 1794906725123
writer-chat-updated: 1794906785123
writer-chat-turns: 1
writer-chat-pinned: false
---

## user · 2026-1-1 0:0

Non-padded header.

## assistant · 2026-13-01 00:00

Month 13 rolls to the next year.

## user · 1000000000-01-01 00:00

Huge year is not accepted.

## assistant · 0005-02-03 04:05

Small year maps like Date.UTC.

## user · 2026-01-99 99:99

Day/hour/minute roll over.

## assistant · 2026-11-17 09:12 trailing text

Trailing text after the minute is ignored.
