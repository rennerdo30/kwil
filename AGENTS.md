# Kwil repository rules

Read `E:/Development/AGENTS.md` and `E:/Development/general-agent-rules.md` first; they win over anything here unless this file is stricter.

- **License:** MIT (owner, 2026-10-23); only permissively licensed dependencies.
- **Product:** plain, very fast text editor in Rust; GUI and TUI in one binary. **P0 is speed.** v1 scope is fixed in `docs/SPEC.md`; no features beyond its v1 list (owner, 2026-10-23).
- **Remote-friendly drawing:** event-driven, no frame loop, no idle frames, damage-only presents, scroll by copy (owner, 2026-10-23; spec §6).
- **Pair Desk:** project `kwil` (ids `KW-n`).
- **Identity:** commit only as `rennerdo30 <9086097+rennerdo30@users.noreply.github.com>`.
- **Review limit** (owner, 2026-10-27): at most three review rounds per change. Renaming the change or starting a new review job does not reset the count; after round three, ROOT resolves the remaining findings or reports the concrete blocker instead of continuing review loops.
- **No loops** (owner, 2026-10-29: "be careful to not be in a forever loop ... document that we don't get into loops again"):
  - **The goal outranks the gates.** Work toward the owner's stated goal (now: KW-85, finish v1). Before starting any new job or round, ask: does this move that goal? If not, record it on the desk and do not start it.
  - **Fix rounds:** at most **two** fix rounds per PR. After that the coordinator either merges with the open point recorded as an issue, or stops and asks the owner with options. A new job on the same problem counts as the same rounds.
  - **Flaky CI tests:** a failure in code the PR does not touch is **re-run once**. If the re-run is green, merge and record the flake on the desk. Open a fix job only when the same test fails on `main` itself twice. Never chain flake jobs (fixing one flake is not a reason to hunt the next).
  - **Required CI** for a merge or the beta tag is one green run on the exact commit; a green re-run of a flaky job counts. Do not demand several consecutive green runs.
  - **No new qualification layers** (proof harnesses, extra deadline or ownership frameworks, installer qualification) unless the owner's goal needs them; say so first and ask.
  - **Report the loop:** if the same problem comes back a third time, stop all work on it and tell the owner in one message: what failed each time, and the options.
- **Repository:** public at `https://github.com/rennerdo30/kwil` (owner, 2026-10-23). Push with explicit refs (`git push origin HEAD:refs/heads/<branch>`). Releases are drafts made by `.github/workflows/release.yml` (`docs/RELEASING.md`).
- **Merges and betas** (owner, 2026-11-17: "You can merge anything you want, just do it, and then when everything is done, yeah, you can publish the next release"): the coordinator merges reviewed PRs with green CI without asking, including local patches to vendored shared tools that unblock Kwil (report them in `general` too). It publishes a beta prerelease itself once the draft passes its checks. Stable (non-beta) releases still need the owner's yes.
- **CI runners:** GitHub-hosted (owner, 2026-10-23: public repo). This is an exception to the shared self-hosted rule: a public repo must never run fork pull requests on the owner's machines, hosted runners are free for public repositories, and Windows/macOS/ARM builds need those runners anyway.
- **Build:** output goes to `E:/Development/_cache/cargo-target/kwil*` (`.cargo/config.toml`); toolchain pinned in `rust-toolchain.toml`. Use `rustup ... --no-self-update`; rustup self-updates belong to the owner.
- **Load** — Run Cargo directly on the owner PC. Keep the installed compiler limiter, use at most eight build jobs and run focused tests with at most four threads (`-- --test-threads=4`). Use a timeout and below-normal priority. No stress loops or full suites. Generate fixtures over 1 MB by script in `fixtures/` (ignored).
- **Spikes:** `spike/*` are separate workspaces; their dependencies never enter `crates/*`.
- Paths: always `E:`; `D:` is the same drive. Branch limit: active branch = commit in last 24 h; ≤10 normal, 11–20 with a recorded reason, 20 max.

## Document map

- Use `docs/SPEC.md` for affected requirements, budgets and owner decisions in §12. Read it fully for cross-cutting work or unclear scope.
- `docs/decisions/0001-renderer.md` (path B: winit + softbuffer CPU first frame, wgpu DX12-only later) and `0002-text-engine.md` (own `core-text`).
- `spike/`: M0 measurement code (`textbench`, `renderer-a`, `renderer-b`, `spiketrace`, `compile_times.sh`). Reference only; production code goes into `crates/*`.
- Work packages: Pair Desk `kwil`, one item per feature area grouped by milestone; owner wishes are `source: owner` and their plans are binding.
- **GUI iteration** — `scripts/ui-shot.py [probe]` builds `frame-harness` directly with Cargo, runs a cloaked probe and writes PNGs plus SHA-256s. Use `--list` for probes. Inspect every changed screen and compare hashes for pixel-identical refactors.
- **Agent-launched windows:** DWM-cloaked or off-screen, unfocused, no taskbar entry (see `spike/renderer-b`, `cloak_and_show`). Never on the owner's screen.
