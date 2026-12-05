# `sight` reagent

Scoped image reading for vision-capable model steps. `sight.read_image` opens a PNG, JPEG, or WebP beneath a granted directory (descriptor-relative with `O_NOFOLLOW`, refusing `..` and symlinks), checks magic bytes and size limits, and returns an opaque handle (`kind`, `root`, `path`, `sha256`, `mime`, `bytes`, `width`, `height`)—never raw bytes. Pass up to 8 handles to a model step's `images:` list; run records store only the image digests.

## Operations

| Operation | Effect | Purpose |
| --- | --- | --- |
| `sight.read_image` | read | Read a PNG, JPEG, or WebP image beneath a granted directory into a digest-and-metadata handle; no symlinks. |

## Grant scope keys

- Required `on`: exactly one of `on: {root: DIR}` or `on: {under: DIR}`.
- Destination `into`: must be empty.

```bash
summonr allow describe-image --from sight --select read_image --on root=/home/me/scans
```

## Held-write binding

None (`sight` has only read operations).

Next: [`trial`](trial.md) · See [Configuration and providers](../runtime/config.md).

---

*Replaces `reference/sight.md`.*
