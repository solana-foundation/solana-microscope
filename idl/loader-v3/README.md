# BPF Upgradeable Loader IDL

`idl.json` is the pinned input for the generated loader decoder in
`crates/loader-v3-decoder`, which turns `Upgrade`, `SetAuthority`,
`SetAuthorityChecked` and `Close` on a monitored program into
`program_upgrade` records.

| File | Upstream source | Commit | Program ID |
| --- | --- | --- | --- |
| `idl.json` | `solana-program/loader-v3/idl.json` (Shank) | `c5c210fe640324b877d5d74bf81fa8b20fa0fa72` | `BPFLoaderUpgradeab1e11111111111111111111111` |

Two values differ from upstream:

- `metadata.address` is the deployed loader ID. Upstream carries
  `CoreBPFLoaderUpgradeab1e1111111111111111111`, and carbon-cli takes the IDL's
  address over `--program-id`, so the decoder would ignore every real loader
  instruction.
- `name` is `loader_v3_program`, so the crate and type names match Carbon's
  `carbon-loader-v3-program-decoder`. When a Carbon release ships that crate,
  replace this path crate with it in the Carbon bump.

Upstream converted the file to a Codama IDL after this commit; carbon-cli 2.0.0
cannot read that version.

The generated `Write` instruction reads its byte length as a u32, while the
loader writes a u64. Microscope never reads `Write`.
