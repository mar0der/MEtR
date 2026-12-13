# METR status

## 2026-10-29
- PLAN.md written (incl. Guardian addendum A–G).
- 17:05 Petar decisions folded in: Codex tracking first (zstd, all Codex homes, format-drift check), per-provider only (no account attribution), Cursor dropped, Grok Bot research via Guardian. Push works (deploy key active, pushed 95ca2e2). Next: M1.1 baseline `cargo test`, then zstd.

## 2026-10-29 evening — M1 in progress (branch `fix/codex-zstd-homes`)
Done (tests: 30 pass + 2 ignored real-data smoke tests; baseline was 21):
- **zstd:** `*.jsonl.zst` rollouts are stream-decoded (zstd crate, long windows accepted). Real 60 MB rollout recompressed with `--long=31`: identical events (58/58).
- **Codex homes:** discovers `~/.codex`, `$CODEX_HOME`, `~/.codex-*`, `~/.codex-accounts/*` (only folders with sessions/archived_sessions/handoffs; `acct1` = auth only is skipped). Auto-registered at startup and on rescan unless an existing source already covers the folder. Inside a Codex home only those 3 rollout folders are scanned.
- **Dedupe:** Codex events reconcile on (provider, raw line hash) across files, so compression, archiving and overlapping homes add no events; startup cleanup removes existing local Codex copies. New local index `idx_usage_events_provider_raw_hash` (additive). Server already dedupes on the same hash.
- **Overcount fix:** Codex re-emits token_count with unchanged totals (28 of 13,674 lines on the20th, ~0.2%); those repeats are now skipped (fix-forward, see BUGS.md).
- **Real-data check on the20th:** scanner vs independent Python count on stable files: 13,362 events, identical input/output sums. All 3 homes: 13,678 events.
- **Format drift seen already:** rollouts since 2026-10-27 also carry a new `token_usage_record` (per response_id). Totals match token_count within 0.01%; we keep token_count as source of truth (no double counting). Drift check (M1.4) must alert if token_count disappears.
- **18:18 Petar go-ahead:** continue through milestones without waiting; ask only for destructive/risky actions.
- **M1.4 format-drift check done** (`0f0f625`): per source, the scanner reports unknown Codex record types, rollouts with usage only in token_usage_record, unreadable files (e.g. corrupt .zst), unscanned file types in rollout folders (e.g. `.jsonl.gz`), and token data outside sessions/archived_sessions/handoffs. Shown as "Format drift: …" in the source's status; kept per file so incremental scans keep reporting it. `fixtures/codex/<format>/expected.json` per known format. First real catch: new record type `inter_agent_communication_metadata` (no usage; now known). the20th homes: no drift.
- **M1.5 done** (`eeaa63d`): `.claude-accounts/account-N/projects` symlinks are not double counted (test; no code change needed).
- Codex quota ~exhausted (acct1 98%, acct2 94% weekly) → review + test by Claude subagents, running now.
Next: fold review/test findings, merge to main (src-tauri only, no backend deploy), then M2 (core crate split, Linux CLI/daemon, web UI) and the Mac/Windows release.

## 2026-10-29 ~18:45 — M1 merged + released; M2 CLI in review
- **M1 merged to main** (`6ee544c`) after review, test, and a re-review: zstd rollouts, every Codex home, dedupe by raw line, re-emit cleanup by hash (also repairs old rows wherever they live), format-drift report, `.claude-accounts` symlink test, 48 tests. Real data on the20th: scanner = independent count exactly (13,507 events on stable files).
- **Release 26.41.0 tagged** (`v26.41.0`) for Mac/Windows. CI run: https://github.com/mar0der/MEtR/actions/runs/40893433131. Watch: the previous release (26.40.2) built fine but its publish job failed at "Connect to Tailscale" (GitHub secret / Tailscale auth key), so it likely never reached the update server.
- **Petar 18:26** single Claude account: no multi-account code in METR; a `CLAUDE_CONFIG_DIR` that is only an alias of `~/.claude` is dropped; Mac cleanup steps below for the Guardian.
- **Petar 18:29** definition of done + **18:38** headless schedule folded into PLAN.md (M2 1b/1c, M3).
- **M2 on `feat/linux-cli`** (`2feb608`): Tauri behind an `app` feature (desktop unchanged), `metr` CLI: status/scan/usage/sync/login/logout, `run` (load-aware one-shot), `install`/`uninstall` (systemd timer hourly|daily, Nice 19, idle IO; optional web UI service), `serve` (127.0.0.1 + Tailscale only, Host-header check), `self-update` (builds latest tag from source). Review + test running (Claude subagents; Codex quota exhausted).
Next: fold findings → merge → install on the20th (timer + web UI) → Petar runs `! metr login --user <name>` → provide the18th build + steps to the Guardian → M3.

## 2026-10-29 ~19:05 — M2 done on the20th (pending login)
- **Merged to main:** headless CLI (`ba0287a`, reviewed + tested, 12 review and 4 test findings fixed), port 8790 (`71ef219`; 8765 is llama-server), portable build (`dc4019c`: rustls + glibc 2.17 via cargo-zigbuild; desktop keeps native TLS, identical reqwest features). Tests: 49 core + 8 CLI.
- **the20th installed:** `~/.local/bin/metr` (portable 26.41.0), user units `metr-sync.timer` (hourly, Nice 19, idle IO) + `metr-web.service`; linger on. Web UI: http://127.0.0.1:8790/ and http://100.115.64.43:8790/ (LAN address does not answer, verified). First scan 10 s: 13,929 Claude + 14,135 Codex calls from `~/.claude`, `~/.codex`, `~/.codex-acct2`, `~/.codex-accounts/acct2`. Scheduled pass verified (`metr status` shows last run).
- **Release 26.41.0 not published:** builds OK on all 3 platforms; publish job fails at "Connect to Tailscale" (same as 26.40.2) → asked Guardian to rotate `TAILSCALE_AUTH_KEY` and re-run (outbox 20261029-1910).
- **the18th:** package `src-tauri/target/dist/metr-26.41.0-linux-x86_64.tar.gz` (+ .sha256) and steps in `docs/linux-cli.md` handed to the Guardian (outbox 20261029-1915).
Next: M3 (incremental scan by offset, sync batching/retry, reconciliation endpoint + `metr reconcile`).

## 2026-10-29 ~19:15 — M3 in review (branch `feat/reconcile-endpoint`)
- **Incremental scan** (`92431b6`): growing logs resume at the last complete line (byte + line offset + parser state + 4 KB head hash); rewritten/compressed files parse from the start. Real data on the20th: incremental = fresh full scan exactly (13,948 Claude / 14,135 Codex calls); unchanged rescan ~0.1 s.
- **Sync** (`86ffd30`): 250-event batches, retries on network errors/5xx (backoff) and 429 (Retry-After), so a first upload rides out the 60 req/min limit.
- **Reconcile** (`040a708`): server `GET /api/v1/sync/reconcile` (read-only: per device × provider totals + duplicate checks) and `metr reconcile`. Backend change → merge auto-deploys; after merge I verify login, sync from the20th, dashboard, and that the Mac/Windows devices keep syncing.
- Backend test suite: new tests pass; 9 pre-existing SQLite-only failures noted in BUGS.md.

## 2026-10-29 ~19:25 — M3 merged (`dd79367`), backend deploy BLOCKED
- M3 review fixed (whole-JSON resume regression, desktop sync stays quick under rate limits, reconcile zero-token filter); merged to main. Incremental = full scan on real data again.
- **Deploy Backend failed at "Setup SSH"** (runner cannot reach DEPLOY_HOST over Tailscale) → production unchanged and healthy; reconcile endpoint not live yet. Same root cause as the release publish failure. Details + re-run steps in outbox `20261029-1910-release-blocked.md` (Guardian/Petar: Tailscale/secrets are off-limits for me).

## 2026-10-29 ~19:35 — handover state
- **the20th** runs the M3 CLI (`~/.local/bin/metr`, portable build): hourly timer + web UI on 127.0.0.1:8790 and 100.115.64.43:8790. Waiting for Petar's `! metr login --user <name>`; then `metr sync` uploads ~28k events (rides out the 60 req/min limit) and `metr reconcile` checks them (needs the reconcile endpoint deployed).
- **the18th package**: `~/Developer/_po/metr/outbox/files/metr-26.41.0-linux-x86_64.tar.gz` (+ .sha256), steps in outbox `20261029-1915-the18th-install.md` / `docs/linux-cli.md`.
- **Blocked on CI→deploy-host route**: release 26.41.0 (Mac/Windows) and the backend deploy (reconcile endpoint). Re-run steps in outbox `20261029-1910-release-blocked.md`.
- **Waiting on Guardian**: Grok Bot local-usage research (structure only), Claude desktop `local-agent-mode-sessions` sample, Mac `.claude-accounts` cleanup run, Windows sweep, the18th users/glibc.
- **Cleanup done**: removed src-tauri/target (16.2 GB), sync-server/backend/vendor (83 MB), node_modules (177 MB), dist, scratch tools; merged branches deleted; no worktrees. Kept: zig 0.13 in `~/.local/opt/zig-linux-x86_64-0.13.0` and `cargo-zigbuild` in `~/.cargo/bin` (needed by `scripts/build-linux-cli.sh`).
- **Next (M4 / follow-ups)**: one rejected event blocks later sync batches (quarantine bad events); per-machine reconciliation report once all 4 machines sync; Claude desktop agent sessions; Codex sqlite fallback only if the Mac re-sweep still shows a gap.

## 2026-10-29 ~19:45 — version numbering fixed (Petar 19:37)
- METR versions are **YY.WW.PATCH with WW = ISO week** (no leading zero). I had bumped 26.40.2 → 26.41.0 as if semver; this week is ISO week 44, so the next release is **26.44.0**.
- **Tag `v26.41.0` stays as is** (no history rewrite): built, never published (publish job blocked), superseded by 26.44.0.
- Nothing derived the version before (`build-release.sh` read tauri.conf.json; I bumped by hand). Now: `scripts/bump-version.sh` computes YY.WW from the ISO week and the next patch from existing tags and writes package.json, tauri.conf.json, both Cargo.toml and Cargo.lock (`--check`, `--set`, `--date`); `build-release.sh` uses it; release.yml rejects a tag that does not match the files or the ISO week of the tagged commit.
- Files bumped to 26.44.0. **Tag v26.44.0 is created only after the CI→deploy-host route is fixed.** the20th reinstalled and the18th package rebuilt as 26.44.0.

## 2026-10-29 ~20:05 — both Linux machines live (Guardian 19:50)
- the18th: Guardian installed 26.41.0 (root timer, device linux-the18th, 589 openai events). the20th: logged in, first sync matches server exactly (anthropic 14,154 / openai 14,437).
- **Cost mismatch fixed on `fix/price-parity`** (in review): headless sync pulls server prices after each upload (gpt-6.1-terra was unpriced locally), server stores + prices 1-hour cache writes like the client. Needs one additive `artisan migrate` after deploy, then full resync per device.
- app_version: works (re-registered every sync); the18th simply runs 26.41.0.

## 2026-10-29 ~20:20 — price parity merged (`cdfaec3`)
- Version scheme fixed (26.44.0 = ISO week 44; `scripts/bump-version.sh`; CI checks the week; tag v26.41.0 left as is, unpublished). Tag v26.44.0 waits for the CI route fix.
- Price parity merged (reviewed): the20th local costs now track the server (openai $96.16 local vs $94.60 server before the latest uploads). Server 1-hour cache pricing goes live with the next deploy + one `artisan migrate`.
- the20th reinstalled (26.44.0 with price pull). the18th upgrade package + steps: outbox `20261029-2015-the18th-26.44.0.md`.
- Cleanup: src-tauri/target, backend vendor, scratch files removed again.

## 2026-10-29 ~20:35 — reprice command merged (`4f1c365`, `499cd0d`)
- `metr:prices:reprice` (+ nightly after metr:prices:update); resolver tie-break fix. Reviewed + tested; waits for deploy. Run order in outbox `20261029-2030-reprice.md`.
- the20th vs server: 29,452 = 29,452 events; cost gap $65.87 = Anthropic 1-hour writes (closes after deploy + migrate + full resync). codex-auto-review left unpriced (no published price, 4 events in Petar's account).

## 2026-10-30 ~10:45 — pricing realism deployed (`7d32688`, Guardian 09:18)
- Daily duplicate price rows fixed (rounding + tolerant compare, one open row per model); prod: 0 new rows on a manual run, 30,915 unused duplicates pruned after a backup (`/opt/metr-sync/backups/model_prices-20261030T061421Z-pre-pricing-realism.sql.gz`); total cost unchanged.
- One shared lock for price jobs; scheduler `onOneServer()`.
- 1-hour cache writes: the20th full resync → server = local exactly; estimate applied (flagged, undoable) to windows-DESKTOP-PG7TRK4, son's MacBook Air, Windows Desktop: +$66.83. Mac + NX64 need Full Rescan + Full Resync on 26.44.0 (Petar).
- Guardian runs the full reprice; `fix/prune-message` (`d475c3e`, cosmetic) merges after it.
- Outbox: `_po/metr/outbox/20261030-0918-pricing-realism.md`.

## 2026-10-30 ~14:00 — "26.44.0 uploads no new calls" (Petar 13:17) → 26.44.1 merged, then PARKED
**Evidence** (outbox `20261030-1317-no-new-calls.md`):
- **Mac** (checked directly, read-only via `macbuild` = Petars-MacBook-Air-2.local; app 26.44.0, logged in): the scanner is complete.
  - The newest timestamp in any `~/.claude/projects` log is 2026-10-29 06:23:22 UTC, the same call already in the local DB. 54 files changed since then, but only with lines that have no timestamp or usage (new `cost-state` record).
  - The newest real Codex usage is Oct 14. Two threads resumed Oct 28 only repeated their totals.
  - No other Claude or Codex logs were written on the Mac since Oct 29.
  - The app has not *attempted* a sync since Oct 29 11:31 UTC, and 0 calls are waiting.
  - => no new calls were made on this Mac. *Guess, not verified:* recent work ran on the20th, in claude.ai, or on another machine.
- **NX64** (not reachable from the20th; server data only): it registered at 07:05 UTC today on 26.44.0 with 0 calls waiting, so no batch was sent. Calls from a Full Rescan after that would wait locally for a Sync click.
- **Real defect** (all desktop versions): the app uploads only on a Sync click; Rescan and Full Rescan never upload, and "Imported 0" can't be told apart from a broken scanner.

**Fix:** desktop **26.44.1** (`8f8ac64`, merged to main).
- Auto-sync after the 5-minute and manual scans, and an hourly heartbeat.
- The scan result names the newest call per provider and what was uploaded.
- 56 Rust tests pass and `tsc` is clean. A subagent reviewed it: no blocking findings; A1–A4 fixed, A5 noted.
- **Not tagged.** Tag `v26.44.1` to release (Guardian/Petar).

**Petar:**
- **Mac:** nothing is broken. Optionally test with one Claude Code prompt, then Rescan, then Sync. Full Resync once for the 1-hour pricing.
- **NX64:** press Sync and read the result. If it shows 0 but Claude Code or Codex was used there after Oct 29 14:49 Dubai, tell me where it runs (WSL is not scanned).

## 2026-10-30 ~13:25 — PARKED (Petar 13:14): idle until Petar evaluates subscriptions
**Done (deployed, verified):** see the 10:45 entry. Pricing realism live (`7d32688`): no daily duplicate price rows, 30,915 duplicates pruned (backup kept), one shared price-job lock, 1-hour cache estimate (flagged, undoable) on the 3 devices that cannot resend. Outbox `20261030-0918-pricing-realism.md` says deployed; the full reprice is the Guardian's.

**Prod snapshot at park (13:20 Dubai):** total $52,531.83, 11,967 events without a cost, 5,584 price rows. Devices last seen: linux-the18th 26.41.0 (today 09:08 UTC), linux-the20th 26.44.0 (08:16), windows-NX64-05258 **26.44.0** (07:05, updated), Mac `macos-Petars-MacBook-Air-2.local` still 26.40.2 (Oct 29 11:31).

**Still wrong / open questions (meter updates + pricing):**
1. **Unexplained drop since 10:45:** total went $53,084.72 → $52,531.83 (−$553) and unpriced events 11,829 → 11,967 (+138). Likely the Guardian's full reprice and/or NX64's first 26.44.0 sync. Not yet analysed; check per device × model before trusting the totals.
2. **Mac + NX64 1-hour cache writes** still unreported until each presses **Full Resync** (both are on 26.44.0; ~195k events, ~$29.8k Claude). Estimate (not measured): +$2.5–3k.
3. **Estimated 1-hour share** (90%, from the20th's logs) is applied to other machines' old events; their real share may differ (depends on subagent use).
4. **Unpriced:** codex-auto-review (~9k events, DESKTOP-PG7TRK4, no public price — Petar to pick an alias model or leave unpriced); ~2.5k gpt-5.x/gpt-6 total-only events (old Codex format, cannot be split); gpt-reserve (no LiteLLM price); 31 anthropic events with no model; Cursor 'auto' (out of scope).
5. **Not modeled:** Haiku >100k-prompt tier (3 events), Claude fast mode (none seen on the20th; check the Mac).
6. **9 seeded price rows** (cursor/ollama/lmstudio/cloudflare) still have several open rows each; harmless, not cleaned.
7. **Known low race (E5):** an ingest during a reprice can leave one event on an older price until the next reprice.
8. **Price source = LiteLLM API list prices.** METR shows what the usage *would* cost at API rates, not what the subscriptions actually cost; that comparison is Petar's subscription evaluation.
9. 9 pre-existing SQLite-only backend test failures (BUGS.md).

**Next (only after Petar is back):**
- Release 26.44.1 (tag), then NX64 + Mac verify uploads arrive without a Sync click.
- Confirm the Guardian's reprice is finished, then merge `fix/prune-message` (`d475c3e`, cosmetic; auto-deploys) and verify site/sync/logs.
- Analyse item 1; Mac update to 26.44.0 + Full Rescan/Resync on Mac and NX64.
- M3.5 per-machine × provider reconciliation report ("son's MacBook Air" separate, totals with and without it).
- M4: quarantine bad events, Claude desktop agent sessions, fast-mode support if seen.
- Still waiting on Guardian: Grok Bot research, local-agent-mode-sessions sample, Mac `.claude-accounts` cleanup, Windows sweep.

## 2026-11-05 11:15–15:00 — green light (Petar via Guardian): missing features
**Shipped to production (backend, auto-deployed, verified: login 200, the20th sync, dashboard 200, Mac/NX64 unaffected):**
- `fix/reconcile-mysql` (`62f2f5d`): `GET /api/v1/sync/reconcile` returned 500 on MySQL since it shipped (alias `lines` is reserved). `metr reconcile` works again. New `scripts/test-backend-mysql.sh` runs the backend suite on a throwaway MySQL (3 known test-side failures there, see BUGS).
- `fix/codex-rewrite-dupes` (`87472d2`): server ingest skips a Codex call already stored for the device (same second + every token column) and `metr:events:dedupe-codex` (report by default).
  - **Prod report:** 80,795 extra Codex rows, **$6,580.05** of API value. Mac 32,178 rows ($3,080.50), NX64 20,500 ($1,618.71), DESKTOP-PG7TRK4 26,864 ($1,835.78), m1.local 1,169 ($44.32), MacBook-Air.local 84 ($0.74).
  - Codex goes from $17,128.66 to **$10,548.61** once they are removed.
  - **`--apply` NOT run; waits for Petar's OK.** It backs up to `storage/app/backups/codex-rewrite-dupes-*.jsonl` first; `--restore=<file>` undoes it.
- Cause (verified on the Mac, read-only): Codex rewrites rollout files after METR read them. The same token_count line comes back at a new offset with a different line hash.

**Released 26.45.0** (tag `v26.45.0` on `c71c283`, pushed 12:45 Dubai, published to the update channel 12:52; desktop + CLI). The20th runs the 26.45.0 CLI (local = server exactly: 18,056 Claude / 48,336 Codex). Contents:
- Set aside events the server rejects (named in a 422, or isolated by splitting), so one bad event no longer blocks later uploads. Retried daily and on Full Resync; shown in Settings and `metr status`. Three review rounds.
- Codex rewrite copies: import looks up the same call (timestamp + token columns); a one-time startup job removes local copies.
- "Check against server" in Settings (PLAN M3.3, desktop view of `metr reconcile`).
- Background tracking: scan + upload every 5 min in a Rust thread, also while the window is hidden or minimized (the UI loop stopped then). "Start METR at login (minimized)", on by default once (tauri-plugin-autostart 2.5.1, pinned; Tauri stays 2.11.1).

**Released 26.45.1** (tag `v26.45.1`, published 13:11 Dubai): Claude 1-hour cache writes never reached the server from the Mac. Server rows with the split: Mac 162, versus 57,915 in its local DB; NX64 5,699. A re-parse updated the local row but did not mark it for upload. Now it does, and a one-time background job re-uploads every call with the split, at most 5,000 per 5-minute pass.
- Measured on the Mac (local prices): **+$827** once uploaded. This corrects my earlier, unmeasured "+$2.5–3k for Mac + NX64". NX64's share is unknown.
- Checked on real logs (the20th + Mac): no fast mode, no billable web search/fetch, `iterations` = top-level usage. Nothing to price.

**CLI on the20th (`c656db2`, not a release):** the scheduled `metr run` now takes the DB lock after waiting for a quiet machine. Before, a manual `metr sync` hung behind a run that was only waiting (seen 13:07–13:20, load ~23–35 from other agents' builds). Installed on the20th; the web UI was restarted and is up on 127.0.0.1 and 100.115.64.43 only.

**Closed with evidence (Mac, read-only):** Claude desktop local-agent-mode sessions (43 calls, $1.54, Apr–May; not scanned); Codex app threads in state_5.sqlite (all 263 have rollouts, so no sqlite fallback is needed); no Claude fast mode, no billable web search, `iterations` = top-level usage.

**Next (needs Petar):**
1. OK to run `metr:events:dedupe-codex --apply` on the18th (removes 80,795 Codex copies, $6,580.05, backup + `--restore`).
2. Open METR on the Mac (then 26.45.x keeps it running from login; the 1-hour re-upload adds ~$827 there).
3. Decide: codex-auto-review pricing alias (9,784 unpriced on DESKTOP-PG7TRK4); dashboards Claude + Codex only by default (Kimi/Cursor/Cline/Google rows from old versions).
4. NX64: unknown whether Claude Code runs in WSL (not scanned).
- Guardian: confirm the full reprice is done, then I merge `fix/prune-message`.

**Found, not code:**
- Codex `exec --json` handoffs (Mac, 23 threads) all have rollout files, so they are already counted. Closed.
- **The Mac is not running METR** (no process). Claude Code logs were written up to today 09:47; the server last saw the Mac on Nov 1 11:42 (26.44.1). Petar: open METR on the Mac.
- the18th: 203 newer Codex session files contain no token_count. My guess, not verified: a daily 03:00 job that gets no model reply. the18th local = server (589).
- No cross-device duplicates (exact timestamp + tokens across all devices).
- **My mistake:** a cross-device self-join I ran on prod MySQL at ~11:45 kept running after its tinker process was stopped. It loaded the DB until ~12:15, when I found and cancelled it (`KILL QUERY` on that one query; the DB was not restarted). Uploads were slow in that window (the20th: 45 s/batch). Lesson: read-only analysis now runs on an export on the20th, not as heavy joins on prod.

**Report for Petar:** https://claude.ai/artifact/CpikA53pqm5NDRE6C3bTrP (source `docs/reconciliation-2026-11-05.html`).

## 2026-12-13 evening: health check after the reboot, one server fix in progress
- **Health:** production containers up, site 200. NX64 synced today (26.45.1), the18th today (26.41.0), the20th today (26.45.1). The Mac last synced Nov 1 (26.44.1).
- **the20th could not connect to the server** from 12:04 to 21:02 (hourly runs failed at connect, between the 11:25 and 21:36 boots). Works since the 21:36 boot; cause unknown.
- **`fix/ingest-device-lock` (merged 13 Dec ~23:18; the push auto-deploys):** production logged two 500s on Dec 8: overlapping NX64 uploads both inserted the same conversation. The ingest transaction now locks the device row first, so one device uploads one batch at a time.
  - Race on throwaway MySQL 8.0 (3 uploaders, 90 batches): 60 failed before, 0 after, 900 events and 30 conversations both times.
  - SQLite suite: the same 9 old failures as main. New test fails without the lock.
  - MySQL 8.0 suite: only the 3 known test-side failures. Review: no blockers, follow-ups in REVIEW-FINDINGS.md.
  - Verified 23:45 (deployed 23:17): new code on the server, `metr sync` from the20th uploaded 9 calls, `metr reconcile` difference 0 for both providers, no errors logged on 13 Dec, update channel 200 for Mac and Windows. NX64 checked in at 23:21. Login page 200 and login API answers; /dashboard redirects to login. A signed-in login and dashboard were not tested (no password here). the18th's next hourly run and the Mac not seen yet since the deploy.
- **PO sessions on the20th are killed ~90 s after start** by systemd (KillMode of the *-po.service units): diagnosis and proposed fix in outbox `20261213-2300-po-sessions-killed.md`. Needs Guardian/Petar. Until then, run long tests in detached containers.
- The "needs Petar" list of Nov 5 is still open.

## Mac cleanup: retire ~/.claude-accounts (for Guardian to run on the Mac, Petar approving)
Petar decision 18:26: one Claude account now; METR scans only the real `~/.claude`. Do not run step 4 until steps 1–3 are clean.
1. **Read-only checks**
   - `ls -la ~/.claude-accounts/ ~/.claude-accounts/*/`
   - `for d in ~/.claude-accounts/account-*; do echo "$d -> $(readlink "$d/projects")"; done` (expect each → `~/.claude/projects`)
   - `find ~/.claude-accounts -type f -name '*.jsonl' | wc -l` (expect 0; if >0, list paths only and stop, PO decides whether to move them into `~/.claude/projects` first)
   - What still points at them: `env | grep -i claude_config`; `launchctl getenv CLAUDE_CONFIG_DIR`; `grep -n 'claude-accounts\|CLAUDE_CONFIG_DIR' ~/.zshrc ~/.zprofile ~/.bash_profile ~/.bashrc 2>/dev/null`; `grep -rln 'claude-accounts' ~/bin ~/.local/bin ~/Library/LaunchAgents 2>/dev/null`
   - METR sources pointing there (read-only): `sqlite3 -readonly ~/Library/Application\ Support/com.petarpetkov.metr/metr.db "SELECT path, enabled FROM log_sources WHERE path LIKE '%claude-accounts%'"` (adjust the app-data folder name if different)
2. Report the results to the PO (paths and counts only).
3. If anything sets `CLAUDE_CONFIG_DIR` to an account dir: remove that line (Petar approves the exact edit) and open a new shell.
4. **Remove (reversible):** `mv ~/.claude-accounts ~/.Trash/claude-accounts-$(date +%Y%m%d)`. In METR → Sources, remove any source under `.claude-accounts`. Do not touch `~/.claude`.
5. Optional, by Petar by hand: delete the old per-account "Claude Code-credentials…" items in Keychain Access (no scripting).
6. Verify: METR → Rescan; Claude totals for the last 30 days unchanged (the account folders only held symlinks to `~/.claude/projects`).

## needs-petar
- **After the next backend deploy:** run once `docker exec metr-sync-php php artisan migrate --force` (additive: `usage_events.cache_write_1h_tokens`), then full resync on each device to reprice 1-hour cache writes.
- **Server devices (Petar 20:20: NO deletions):**
  1. "Petar's MacBook Air" = **Petar's son's MacBook Air** (real, keep forever, never delete). Reported as its own line "son's MacBook Air"; reports give totals with and without it. "Windows Desktop" is treated as real too. (My earlier "seed device" proposal is withdrawn.)
  2. Petar's own Macs: "MacBook Air 3" / "MacBook Air 5" (macos-…). Stale macos-m1.local / macos-Petars-MacBook-Air.local (May 13): kept; `metr reconcile --all` (once deployed) only reports whether their rows duplicate another device.
  3. Cursor/Kimi rows on the current Mac (tracking is Claude/Codex only): proposal: keep the data, default the dashboards to Anthropic + OpenAI, and stop scanning non-Claude/Codex sources in the next desktop release. Alternative: delete those rows.
- **CI cannot reach the deploy host** (blocks releases since 26.40.2 and backend deploys): fix the runner→the18th Tailscale route/secret, then re-run runs 40899903389 and 40893433131.
- **Device alias leak:** server device `windows-DESKTOP-PG7TRK4` (last seen Oct 9) has an API-key-like string as its alias. Proposal: clear that alias (single-row UPDATE, non-destructive). Please rotate that Kimi key. Not printed anywhere.
- **Linux device login (ready now):** type `! metr login --user <your METR username>` in the PO session (password prompt; device `linux-the20th`). Until then the20th scans hourly but does not upload.
