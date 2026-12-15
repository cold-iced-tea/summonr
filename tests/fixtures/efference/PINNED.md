# Efference fixtures (pinned from scry)

The `*.json` files here are byte-for-byte copies of scry `examples/efference/`
at rev `d2641588c7679bee3f65c9d44d75c484d9c1d2da` (branch
`feat/wave7-scry-residual`, cold-iced-tea/scry#6). scry owns both schemas;
update these only by copying from a newer pinned scry rev.

Build that scry: `cargo build --offline --release -j 4 -p scry --bin scry`,
then point `efference.scry` in `config.yaml` at the binary.
