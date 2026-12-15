# `file` reagent

> *For beauty is nothing but the beginning of terror*<br>
> *which we are barely able to endure, and it amazes us so,*<br>
> *because it serenely disdains to destroy us.*<br>
> *Every angel is terrible.*
>
> — Rainer Maria Rilke, *Duino Elegies*

Scoped, descriptor-relative filesystem operations. Every path component is opened relative to the granted `root` with `O_NOFOLLOW`: `..`, `.`, absolute paths, and symlinks anywhere beneath `root` are refused.

## Operations

| Operation | Effect | Purpose |
| --- | --- | --- |
| `file.walk` | read | Recursively list bounded, sorted regular-file paths beneath a granted root. Reports `truncated`, `depth_limited` (directories not entered because of `max_depth`, default 8) and `skipped_symlinks`, so a caller can tell a partial listing from a full one. |
| `file.read_text` | read | Read bounded UTF-8 text beneath a granted directory; no symlinks. |
| `file.read_json` | read | Read and parse bounded UTF-8 JSON beneath a granted directory; no symlinks. |
| `file.stat` | read | Inspect whether a path beneath a granted directory exists, its kind, size, and SHA-256; no symlinks. |
| `file.list` | read | List one directory, bounded and sorted; no recursive traversal (`path: ""` lists the root itself). |
| `file.write_text` | idempotent write | Write bounded UTF-8 text to a regular file beneath a granted directory; no symlinks. |
| `file.append_jsonl` | write | Append one canonical JSON line to a regular file beneath a granted directory; no symlinks. |
| `file.delete` | write | Delete one regular file beneath a granted directory; no symlinks. |

## Size bounds

`file.read_text` and `file.read_json` read at most `max_bytes` bytes (default and maximum 1 MiB). A larger file is refused as an ordinary `failed` outcome (`file is N+ bytes, over max_bytes M`), not as mana exhaustion, so a step's `fallback:` or an `each`'s `on_failure: continue` can catch it; no partial text is returned.

`file.stat` has no size bound: it streams the file through SHA-256, so `bytes` and `sha256` are reported for regular files of any size. Every read still honours the run's `time` mana; passing the deadline mid-read is `exhausted`.

## Grant scope keys

- Required `on`: exactly one of `on: {root: DIR}` (exact directory) or `on: {under: DIR}` (any directory beneath `DIR`, useful when `root` comes from an input).
- Destination `into`: must be empty.

```bash
summonr allow my-ritual --from file --select list,read_text --on root=/home/me/notes
summonr allow my-ritual --from file --select read_text --on under=/home/me/projects
```

## Held-write binding

All three write operations (`file.write_text`, `file.append_jsonl`, `file.delete`) are bound to the target file's SHA-256 digest at hold time (or `missing` if the file did not exist). The digest is computed by streaming, so a target of any size can be bound; it is the same SHA-256 that `file.stat` reports. Permitting the petition re-checks the digest right before writing; if the file changed or appeared/disappeared, approval is refused as `stale` (exit 5).

Next: [`http`](http.md) · See [Authority model](../schools/abjuration/authority.md).
