# Desmonika

Desmonika is a GitHub App for issue triage, disposable Actions runners and incremental Rust mutation testing. Each service runs a subcommand of the same Rust binary.

* `webhook` authenticates push and workflow job deliveries and wakes the appropriate service.
* `demand` polls GitHub for queued jobs. `runner` and `tart` provision single-job VMs. `snapshots` prepares QEMU templates. With a `cpuBudget` in their config, runners share the host's vCPUs: a VM boots only when its vCPUs fit the budget, and the oldest waiting run goes first, so concurrent projects take turns at full width instead of oversubscribing the host. An optional `priority` (0 first, 9 last, default 5) puts a pool's jobs ahead of older jobs from other pools; it never stops a running VM.
* `triage` maintains issue history and supports dry runs and historical evaluation.
* `schedule` discovers installed repositories, records default-branch revisions and admits work when compute is available. A newer head can supersede pending work.
* `worker` runs cargo-mutants at the selected revision. It can ask Claude to add tests and compares the same mutants before and after the edit. The scheduler checks the head and existing PRs before publishing a qualifying improvement as a draft.
* `history`, `history --runs` and `history --mutants` inspect the SQLite ledger.

## Incremental testing

The worker fingerprints mutation locations relative to their functions, source dependencies, tests, build inputs and tool versions. It retries timeouts and ambiguous matches. Identifier-based dependency tracking is approximate, particularly around macros and dynamic dispatch. A full refresh is due after 30 days.

## Build and test

Run `nix build` or `cargo build --locked --release`. Run `cargo test --locked` for offline tests. With cargo-mutants installed, run `cargo test --locked real_incremental_passes -- --ignored` to exercise a real workspace across edits.

## Deployment

The [NixOS configuration](https://github.com/blockgameentity/nixos-config) supplies service accounts, credentials, VM definitions, resource limits and timers. Keep the GitHub App private key in the scheduler and outside the worker. Only enable automated builds for trusted repositories. See [examples](examples) for optional Podman profiles. Set DESMONIKA_PROFILES to the path of a JSON array of profiles, with more specific repository matches first.
