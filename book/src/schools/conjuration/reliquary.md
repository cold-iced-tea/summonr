# Reliquary

> *This thing of darkness I*<br>
> *Acknowledge mine.*
>
> — William Shakespeare, *The Tempest*

A **reliquary** (plain spelling: `registry`) packages a saved **ritual**, its complete pinned child dependency closure, and optional author-signed assay evidence into a content-hashed, Ed25519-signed pack (`summonr-pack-v1`). Packs travel peer-to-peer between cores over `summonr listen` or offline as portable `.pack.json` files.

## Trust boundaries

- **Pinned keys only:** `reliquary show`, `reliquary inscribe`, and `reliquary import` verify signatures against a pinned peer key or an explicit `--key` argument—never against a key embedded in the pack file.
- **Full closure verification:** every transitive child ritual is bundled and verified against its pinned content hash.
- **Zero-grant transfer:** grants never travel with a pack. Inscribing a pack prints the static effect plan and reports missing local grants for the owner to authorize explicitly.
- **Author-claimed evidence:** bundled assay results and touchstone baselines are stored separately as *author-claimed* evidence until you run `summonr assay` against your own backend.

## Commands

| Keyword form | Plain spelling | Effect |
| --- | --- | --- |
| `reliquary publish RITUAL [version N]` | `registry publish …` | Package and sign a saved ritual and its child closure |
| `reliquary retract NAME [version N] [because T]` | `registry retract …` | Mark a published pack retracted |
| `reliquary add PEER` / `remove PEER` | `registry add/remove PEER` | Subscribe to or remove a pinned peer's reliquary |
| `reliquary list [PEER]` | `registry list [PEER]` | List local packs or browse a peer's catalog |
| `reliquary show [PEER] NAME [version N]` | `registry show …` | Verify and inspect a pack's effects and author-claimed evidence |
| `reliquary inscribe [PEER] NAME [version N]` | `registry save …` | Verify and inscribe a pack's closure (with zero grants) |
| `reliquary export NAME FILE` | `registry export …` | Write a signed `.pack.json` bundle for offline transfer |
| `reliquary import FILE [key K]` | `registry import …` | Verify and inscribe an offline `.pack.json` bundle |

Next: [Abjuration, the study of wards](../abjuration/index.md).
