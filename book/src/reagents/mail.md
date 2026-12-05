# `mail` reagent

Scoped fixture-mailbox operations over `mail_root` configured in `config.yaml`. Messages must be selected by `mail.search` within the current summon before `mail.read`, `mail.move`, or `mail.locate` may access them. Symlinks in the mailbox directory are refused.

## Operations

| Operation | Effect | Purpose |
| --- | --- | --- |
| `mail.search` | read | List the newest messages in a granted folder and add their IDs to the summon's selection. |
| `mail.read` | read | Read one selected message from a granted folder. |
| `mail.locate` | read | Report which folder a selected message is currently in. |
| `mail.move` | idempotent write | Move one selected message from a granted source folder to a granted destination folder. |

## Grant scope keys

- `mail.search`, `mail.read`: `on: {folder: FOLDER}`.
- `mail.move`: `on: {folder: SOURCE_FOLDER}` and `into: {folder: DEST_FOLDER}`.
- `mail.locate`: requires no folder scope (still requires the message to be in the summon's selection).

```bash
summonr allow inbox-triage --from mail --select search,read --on folder=Inbox
summonr allow inbox-triage --from mail --select move --on folder=Inbox --into folder=Receipts
```

## Held-write binding

`mail.move` is bound to the message ID, its current folder, and its file SHA-256 digest at hold time. Permitting re-checks that the exact message is still in that folder unchanged before moving it.

Next: [`cmd`](cmd.md) · See [Configuration and providers](../runtime/config.md).

---

*Replaces `reference/mail.md`.*
