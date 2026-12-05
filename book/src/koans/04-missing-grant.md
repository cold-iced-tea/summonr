# Koan 04: Missing grant

**Goal:** Fix the refusal on `examples/koans/04-missing-grant/ritual.yaml` **without editing the YAML**. The ritual is valid—the owner has not granted it permission to read `/tmp/koan-04`.

## Run it broken

```console
$ mkdir -p /tmp/koan-04 && printf 'hello from koan 04\n' > /tmp/koan-04/hello.txt
$ summonr inscribe examples/koans/04-missing-grant/ritual.yaml
$ summonr run koan-04 --arg name=hello.txt --wait
summonr: ritual `koan-04` requires authority it has not been granted:
  file.read_text on root=/tmp/koan-04
  to grant it:
    summonr allow koan-04 --from file --select read_text --on root=/tmp/koan-04
```

The run exits `4` (`not_authorized`) before touching the filesystem.

## Hint

Run the exact `summonr allow` command printed in the refusal yourself (never let an agent grant permissions on your behalf).

## Verify your fix

```console
$ summonr allow koan-04 --from file --select read_text --on root=/tmp/koan-04
$ summonr run koan-04 --arg name=hello.txt --wait
{
  "text": "hello from koan 04\n"
}
* ELEGY AT REST (returned) · 00:00 · 0 requests · 0 tokens
```

**Concept:** [Authority model](../schools/abjuration/authority.md) and [The `file` reagent](../reagents/file.md).

Next: [Koan 05: Use code, not a model](05-use-code-not-model.md).
