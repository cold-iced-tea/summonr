# Owner presence

Owner presence gates safety-critical Summonr acts (grants, proposal accepts, petition approvals, fence clears, familiar admission, pact acceptance, org/role changes, witness/peer changes, and removing enrolled keys) behind a touch on an OpenSSH FIDO2 hardware key (`ssh-keygen -t ed25519-sk`).

Until a key is enrolled, nothing changes: every command works as before.

## Enrolment and daily use

```bash
# 1. Create an Ed25519 security key (touch required)
ssh-keygen -t ed25519-sk -f ~/.ssh/summonr_presence_sk

# 2. Validate the key and prove a fresh touch (prints the sudo command to install policy)
summonr presence enroll --key ~/.ssh/summonr_presence_sk.pub

# 3. Inspect status
summonr presence status
```

Once enrolled, the root-owned policy file `/etc/summonr/presence-policy` (mode `0644`, owner `root`) pins the enrolled keys, their exact OpenSSH application strings, user-verification policy, counter monotonicity policy, and governed core IDs. If the file is missing, non-root-owned, group/world-writable, or invalid after enrolment, the core **fails closed** on all gated acts.

When running a gated command, pass `--presence ~/.ssh/summonr_presence_sk` (keyword `presence ~/.ssh/summonr_presence_sk`). The CLI fetches a single-use 120-second challenge bound to the canonical manifest of the act, prints a one-line summary rendered from that manifest, invokes `ssh-keygen -Y sign -n summonr-presence-v1`, and sends the signature to the core. Power-reducing acts (`revoke`, `efface`, `petition deny`, `proposal reject`, `familiar revoke`) remain unsigned. Batch approval (`petition permit all`) cannot apply gated petitions once presence is enrolled; each gated petition requires an explicit ID.

Lost-key recovery: with a backup key enrolled, remove the lost key (`summonr presence remove KEY_ID`). If all keys are lost, run `sudo -k && sudo summonr presence reset`.

## Honest limits

Owner presence protects against an agent that **does not** run as the owner's computer user. It proves **presence, not informed approval**.

The attacker we design against first is a process running as the owner's own computer user (for example, a shell-capable agent). Until agents run under their own computer users, such a process can still: use every owner command that is not touch-gated; read the signing keys, key passphrase and process memory of the core; edit the database, memory files and other agents' key files directly; replace the Summonr binary or its configuration; and bait the owner into touching the key for the wrong action. The key proves the owner was present, not that they read what they approved. The witness makes some of this visible after the fact, for the history it has been shown; it does not stop it.

| The attacker can | Stopped by | Not stopped by |
| --- | --- | --- |
| Ask the core to do owner things on the socket | A touch, for the acts on our closed gated list | Every ungated act; baiting a touch |
| Rewrite database rows | Verify-at-use signatures (next slice), for grants | Deleting restrictions until policy state is signed and witnessed |
| Read the signing key | A hardware key, for key bytes | Using the core to sign (an oracle is not consent) |
| Rewrite history | The witness, for history already pushed | Anything after the last push; history the witness does not carry |
| Pose as an agent | Separate computer users per agent | Agents sharing one user |

**Run agents as separate OS users first** ([Isolating your agent](../../start/agent-isolation.md)). Everything here narrows what an agent can do from inside that wall.

*Review status: agent-reviewed; no third-party security audit.*
