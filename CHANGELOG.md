# Changelog

All notable changes to Solana Microscope will be documented in this file.

The project follows [Semantic Versioning](https://semver.org/). Releases are git
tags of the form `vX.Y.Z`; the tag must match the `microscope-indexer` crate
version and the section heading below.

## [Unreleased]

### Added

- Program upgrades are recorded and can alert. Every deployment decodes the BPF
  Upgradeable Loader and logs a `program_upgrade` record when an `Upgrade`,
  `SetAuthority`, `SetAuthorityChecked` or `Close` changes a configured
  program, also when a multisig runs it as an inner instruction. The record
  names the program, its ProgramData account, the signing `authority`, and
  `new_authority`, `buffer`, `spill` or `recipient` where the action has them.
  Alert with `kind = "program_upgrade"` and one of `program_upgraded`,
  `upgrade_authority_changed`, `program_made_immutable` or `program_closed`;
  these alerts match successful transactions only, like multisig alerts.
  Deployments without such an alert provision the same rules and contact
  points as before. In Terraform, set `kind = "program_upgrade"` on an
  `alerts` object.
- `label_fields` on an `[[alerts]]` entry shows record fields in the alert, for
  example `label_fields = ["data.group", "data.refunded_total"]`. Each path
  becomes an alert label (`data_group`), and a `fields` annotation lists them
  as `data.group=<value> · …`. Slack and PagerDuty show both in their default
  message; Telegram shows the fields under the description, or in place of it
  when a message holds several alerts. A transaction whose matching records
  differ in a field sends one alert per value. Rule UIDs do not change, and a
  deployment without `label_fields` provisions the same rules and contact
  points as before. In Terraform, set `label_fields` on an `alerts` object.
- Slack alerts can tag someone. Set `slack_mention` on an `[[alerts]]` entry to
  a Slack user ID, `"@here"` or `"@channel"`, and
  `[alerting] health_slack_mention` to tag someone on every health alert. Each
  distinct mention gets its own `microscope-slack-<mention>` contact point,
  which Grafana Cloud exports as `<deployment>-slack-<mention>`. Rule UIDs do
  not change. In Terraform, set `slack_mention` on an `alerts` object and
  `health_slack_mention` in `alerting`.
- `alerting.own_policy_tree = true` groups health alerts on Slack and Telegram:
  the health rules that fire in one outage arrive as one message instead of
  one each. Alerts that fire later and recoveries come as follow-up messages
  for the group, at most one a minute, so recoveries that happen apart
  still arrive apart. It is off by default, because it routes those alerts
  through Grafana's notification-policy tree, which is org-wide on Grafana
  Cloud: with it on, `<deployment>-routes.json` holds the health routes, and
  they have to be merged into the tree before the rules are pushed. PagerDuty
  and activity alerts are unchanged. In Terraform, set
  `alerting.own_policy_tree`.

### Changed

- Each program is now two monitored addresses, the program and its ProgramData
  account, because upgrade-authority changes name only the ProgramData account.
  The Yellowstone filter holds two accounts per program plus one per multisig,
  and the indexer warns at startup above 10, the reference server's cap; the RPC
  poller makes one more `getSignaturesForAddress` call per program on each poll,
  and backfill crawls one more address per program. An existing RPC checkpoint
  keeps loading. Rolling back to an earlier release moves the checkpoint aside
  as corrupt once, and upgrading again can repeat recent authority-change alerts
  (see "After rolling back to a release without program upgrade alerts" in
  `docs/operations.md`).
- Terraform rejects a `failed` condition on `multisig` and `program_upgrade`
  alerts at plan time instead of failing the reconcile on the VM.
- A Telegram message that holds several health alerts keeps 350 characters of
  each description instead of 100, with or without `own_policy_tree`. Event,
  instruction and multisig alerts keep 100. On Grafana Cloud, push the
  Telegram contact points again to get the longer descriptions.
- A Telegram message with more than five health alerts lists all of them, one
  line each with icon, signal and severity, instead of the first five, so a
  critical alert is never left out. Event, instruction and multisig alerts
  still show the first five and count the rest.

## [0.2.0-rc.1] - 2026-11-24

### Added

- One deployment can monitor several programs. Write one `[[programs]]` table
  per program in `microscope.toml`, each with its own `program_id` and
  `idl_path`; one decoder per program is generated and compiled into the image.
  The top-level `program_id` and `idl_path` keys keep working for one program,
  and such a deployment keeps its alert rule UIDs, RPC checkpoint and shipped
  journal. Event and instruction alerts cover every program unless they set
  `program_id`, and name the program that matched in a `program_id`
  annotation. Adding a program to a running deployment changes the monitored
  addresses, so RPC recovery stays disabled until the RPC checkpoint is removed
  (see "RPC recovery disabled itself" in `docs/operations.md`). In Terraform,
  set the new `programs` list instead of `program_id`; the `Publish Docker
  Image` workflow takes comma-separated `program_id` and `idl_path` lists.
- One deployment can monitor several Squads multisigs, of mixed versions. Write
  one `[[multisig]]` table per multisig in `microscope.toml`, or set the new
  `multisigs` Terraform list instead of `multisig`. Existing single-multisig
  configs load unchanged and keep their alert rule UIDs. Multisig alerts cover
  every configured vault and name the one that matched in a `vault_address`
  annotation; a `vault_address` condition narrows one to a single multisig.
  Adding a multisig to a running deployment changes the monitored addresses,
  so RPC recovery stays disabled until the RPC checkpoint is removed (see
  "RPC recovery disabled itself" in `docs/operations.md`).
- `MICROSCOPE_METRICS_ADDR` and `MICROSCOPE_PROBE_ADDR` set the addresses the
  metrics exporter and the health probes listen on, for example
  `127.0.0.1:9090` on a host without Docker. Unset, they stay `0.0.0.0:9090`
  and `0.0.0.0:9091`; a value that does not parse stops startup.
- Telegram alerts arrive as a compact message: a severity icon, the signal
  name, the severity, the description, and one link each to the transaction
  and to its dashboard panel, or to the rule when the alert has no panel.
  A recovered health alert is one `✅ resolved: <signal>` line. With several
  programs or several multisigs, a line names the one that matched. A message
  shows at most five alerts and counts the rest, and cuts a long description,
  so it stays inside Telegram's 4096-character limit. Slack and PagerDuty are
  unchanged. On Grafana Cloud, push the Telegram contact points again to get
  the message.
- Event, instruction and multisig alerts carry a `transaction_url` annotation
  holding the explorer link alone, for notification templates. `transaction`
  is unchanged.

### Changed

- `microscope_instructions_total` and `microscope_program_events_total` carry a
  `program_id` label.
- The Yellowstone subscription uses one transaction filter that includes every
  monitored address, instead of one filter for the program and one for the
  multisig state accounts.
- The VM reconciler (`infra/deploy-microscope.sh`) changed to fetch one IDL per
  program. It ships in the VM's bootstrap data, so the next `terraform apply`
  replaces an AWS VM, and a GCP VM needs
  `terraform apply -replace=google_compute_instance.this` before it can deploy
  several programs. A replaced VM loses its local history and RPC checkpoint
  (see "Updating a deployment" in `infra/README.md`).
- The generated program decoder moved from `crates/program-decoder` to
  `crates/programs/0`, beside a generated `crates/programs` crate that lists
  every configured program. Run `just generate` after pulling.

### Fixed

- `scripts/export-grafana-cloud.sh` merges the deployment into a series'
  existing label matchers instead of adding a second selector. The
  `yellowstone_fallback_active` and `rpc_fallback_active` rules were exported
  as invalid PromQL such as
  `microscope_rpc_active_endpoint{deployment="x"}{role="fallback"}`.
- The AWS module gzip-compresses the VM's user data. Uncompressed, the
  bootstrap with its embedded reconciler was larger than the 16 KB EC2 accepts.
- Event, instruction and multisig alerts on Slack and Telegram no longer send
  a second "resolved" notification after every match. They go to a new
  `microscope-<channel>-activity` contact point with resolved messages off;
  health alerts keep `microscope-<channel>` and still notify on recovery.
  PagerDuty is unchanged.
- The notification-policy tree no longer declares per-channel routes. Rules
  with a channel name their contact point, and Grafana routes them before the
  tree, so those routes were never used. `<deployment>-routes.json` now holds
  only the route that mutes alerts without a channel, so Grafana Cloud users
  have nothing per channel to merge.
- `scripts/export-grafana-cloud.sh` fails before writing anything when the
  dashboard or a contact point UID would exceed Grafana's 40-character limit.
  The dashboard UID alone caps deployment names at 29 characters; with
  `-telegram-activity`, names longer than 22 characters hit it.
- A Telegram alert whose description has `<` in it, for example from a
  condition on the value `"<memo>"`, no longer fails to arrive. Grafana's
  default message did not escape it and Telegram rejected the message; the
  compact message escapes every value.

## [0.1.0] — 2026-09-14

Initial public release.

### Added

- Rust indexer that decodes one Solana program, and optionally the Squads
  account controlling it, into Prometheus metrics and Loki logs. Decoder crates
  are generated from the program IDL by `scripts/generate-decoder.sh`, so no
  program-specific code is checked in.
- Two datasources: a Yellowstone gRPC stream with reconnect, `from_slot` replay
  and replay dedup, and an RPC poller with a persisted cursor that covers
  restarts, poison transactions and RPC-only deployments. Either can run alone.
- Squads v3, v4 and smart-account decoding, so multisig proposals, approvals and
  executions on the controlling account are indexed alongside program activity.
- Datasource liveness checks, a from-scratch Yellowstone probe, and a health
  endpoint, because a returned datasource leaves the process alive with nothing
  flowing.
- Grafana dashboards, alert rules, contact points and notification policies
  generated from `microscope.toml` at stack start, covering indexer health, the
  datasources, and the program's own events.
- `just backfill` for historical ingest through Loki or, for Grafana Cloud
  stacks, through Alloy.
- Docker Compose stack (indexer, Prometheus, Loki, Grafana, Alloy) for local and
  single-VM deployments, a `Publish Docker Image` workflow for registry-pull
  runtimes, and a Kubernetes reference in [`docs/kubernetes.md`](docs/kubernetes.md).
- Terraform configurations for [AWS](infra/aws) and [Google Cloud](infra/gcp),
  each deploying the stack into the operator's own account.
- Operations guide in [`docs/operations.md`](docs/operations.md).

[Unreleased]: https://github.com/solana-foundation/solana-microscope/compare/v0.2.0-rc.1...HEAD
[0.2.0-rc.1]: https://github.com/solana-foundation/solana-microscope/compare/v0.1.0...v0.2.0-rc.1
[0.1.0]: https://github.com/solana-foundation/solana-microscope/releases/tag/v0.1.0
