# Summonr’s language, from command to source

Someone who learns what a familiar is at the terminal should recognize it in a core function, a refusal, and a test. The command can read like an instruction in a grimoire. The source should tell the reader precisely what happens when someone gives that instruction.

## The first reading

Read these three phrases aloud. Each names a different relationship.

| Command | What the words commit us to |
| --- | --- |
| `summonr summon scratch through mock/keyword` | Open a live session called scratch using this model. |
| `summonr familiar new scribe` | Create a named signing identity on this device. The owner still chooses which rituals it may call. |
| `summonr mcp as scribe` | Serve MCP as that identity. The word *as* identifies who is calling. |

The handler name `familiar_new` makes the RPC easy to trace. Inside it, `signing_key`, `staged_key`, and `key_file` let the reader follow one key to its final location. The existing test `new_familiar_sees_no_rituals` finishes the thought. This is the scale at which to judge a name.

## Work in successive passes

1. **Identity.** Follow the owner's path through creating a familiar, allowing one ritual and connecting as the familiar. Check the human help, flag spelling, handler, error and signed-caller tests together. Read the examples as a newcomer would. Could someone tell which step first gives the familiar access?
2. **Making and using a ritual.** Trace `inscribe`, `rehearse`, and `invoke` from the command reference to their handlers. Compare them with opening a live summon. Identify the exact point where a saved definition becomes a run. Keep distinct names for distinct things a user can inspect.
3. **Permission and consequence.** Compare allowing a familiar to call a ritual, granting a ritual a tool, and permitting one held action. For each, have a reviewer identify the actor, the resource, and how long the permission lasts from one example and one paragraph of source. Repair ambiguous examples before considering new syntax.
4. **What survives a run.** Read `ledger`, `elegy`, and `epitaph` against their actual output. Ask a reader which one they would use to follow events, find a result or verify a receipt. Keep the names whose meanings hold up. Where a name surprises readers, first try a better help sentence and retest.
5. **Edit and verify.** For each family, review one small diff containing its public examples and any source passages those examples exposed. Compare keyword and flag spellings as parsed operations, check actual human and JSON help, and run the relevant behavior tests. Seek explicit examples of confusion before introducing or retiring a public spelling.

## Permission and consequence in practice

The Scribe review follows one file through three decisions. The familiar allowlist names the caller and ritual. The grant names the ritual, tool and scope. A held write names the run, file and proposed contents. A petition for `authority.grant` records a standing grant when permitted. A petition for `file.write_text` records the outcome of one attempted write. The core regression is `a_permitted_grant_writes_nothing_and_one_permitted_write_leaves_the_other_pending`.

## Editorial practice

- Let domain nouns travel across layers. A familiar can sign a request. A ritual declares its inputs. A grant limits an operation. Ordinary Rust verbs such as `parse`, `verify`, and `read` already say what the machinery does.
- Write comments where the reader needs a reason. The key-publication comment explains why registration uses a hard link. The call itself already says that it makes one.
- Make the refusal as precise as the invocation. Say which resource changed or which permission is missing, and give the narrowest applicable next command.
- Keep examples honest in both dialects. If the ritual spelling selects two mail operations, the flag spelling must select those same two.
- The implementer owns one command family. A second reader predicts its effects from the prose before reading the implementation. A third checks the examples against the parser. The manager resolves disagreements against actual behavior and reviews the integrated diff.
