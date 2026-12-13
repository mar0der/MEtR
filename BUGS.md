# METR bugs

## Fixed on `fix/codex-zstd-homes` (not yet released)
- **Codex `.jsonl.zst` rollouts never scanned** → Mac Codex events dropped 31k (Aug) → 639 (Oct). Fixed: zstd decoding.
- **Extra Codex homes not scanned** (`~/.codex-acct2`, `~/.codex-accounts/*`, `$CODEX_HOME`). Fixed: discovery + auto-registration.
- **Local double count when Codex archives/compresses a rollout** (event id hashed the file path). Fixed: raw-line reconciliation + one-time local cleanup. Server was already safe.
- **Codex repeated token_count counted twice** (~0.2% overcount). Fixed forward; already-imported repeats stay in history (not worth a full reparse).

## Fixed on `fix/pricing-realism` (2026-10-30)
- **Daily duplicate price rows** (36.5k rows, ~440/day; float noise 3e-06*1e6 != 3.0 and "current" picked by effective_from only) → every nightly run repriced ~all 564k events (~2 h). Fixed: rounding + tolerant compare, newest open row is current, other open rows closed; `metr:prices:prune-duplicates` removes unused copies.
- **Overlapping price jobs** (manual + scheduled run at once) → shared lock for update/reprice; `onOneServer()`.
- **Claude 1-hour cache writes uploaded before 2026-10-30 03:00 priced at the 5-minute rate** (server column is new) → devices with logs: Full Rescan + Full Resync; devices without: `metr:prices:estimate-1h-cache` (90% 1-hour, flagged, undoable).

## Fixed on `fix/desktop-auto-sync` (26.44.1, 2026-10-30)
- **Desktop app never uploaded on its own** (all versions so far): the 5-minute rescan and Rescan/Full Rescan only import into the local DB; upload happened only on a Sync click. Seen on the Mac: app running on 26.44.0, last sync attempt Oct 29 11:31 UTC. Fixed: auto-sync after scans (pending calls, or hourly heartbeat).
- **"Imported 0" was ambiguous** (nothing new vs broken scanner). Fixed: scan result shows the newest call per provider and what was uploaded.

## Fixed 2026-11-05: Claude 1-hour cache writes never reached the server from the Mac (26.45.1)
- Server rows with a 1-hour split: Mac 162 of 111,389 with cache writes (local DB: 57,915), NX64 5,699 of 90,171; the20th 17,410 of 18,050 (exact). The server priced the rest as 5-minute writes.
- Cause: a re-parse that brought the split updated the local row but did not mark it for upload; only a manual Full Resync sent it.
- Fixed: such an update now marks the row for upload; a one-time background job re-parses Claude logs and re-uploads every call with a 1-hour split (server updates the existing rows in place and reprices them).

## Added 2026-11-05: "Check against server" in the desktop app (26.45.0)
- PLAN M3.3: Settings → Sync Account shows per provider the calls on this machine, uploaded, waiting, on the server and the difference, plus duplicate lines for this machine (same data as `metr reconcile`).

## Fixed 2026-11-05: desktop tracked nothing unless its window was open and visible (26.45.0)
- Seen on the Mac (2026-11-05): METR was not running (no process), Claude Code logs were written up to 09:47 today, last server check-in Nov 1 11:42. All scanning and uploading lived in the UI loop, which skips while the window is hidden or minimized (`document.hidden`), and there was no start-at-login.
- Fixed: a background thread in the app scans every 5 minutes and uploads new calls (or checks in hourly), whatever the window state; "Start METR at login (minimized)" in Settings, on by default once (tauri-plugin-autostart 2.5.1, pinned so Tauri stays 2.11.1). The UI's 5-minute loop is removed.

## Fixed 2026-11-05: Codex calls counted twice after a rollout rewrite (server 87472d2, desktop/CLI 26.45.0)
- **Codex rewrites some rollout files after METR read them** (seen on the Mac: a call imported 2026-08-04 at byte 2,253,522 came back on 2026-09-08 at byte 2,511,080, same ms timestamp and tokens, slightly different line). Dedupe was by raw-line hash, so the call was stored and uploaded twice.
  - Server (prod, 2026-11-05): **80,795 extra Codex rows, $6,580.05 of API value** (Mac 32,178 / $3,080.50; NX64 20,500 / $1,618.71; DESKTOP-PG7TRK4 26,864 / $1,835.78; macos-m1.local 1,169 / $44.32; macos-Petars-MacBook-Air.local 84 / $0.74). the20th and the18th: none.
  - Fixed: server ingest skips a Codex call already stored for the device (same second + token counts); `metr:events:dedupe-codex` reports the copies and with `--apply` backs them up and deletes them (**not run, waits for Petar**). Client: same-call lookup on import + startup clean-up of local copies (26.45.0).

## Fixed on `feat/sync-quarantine` (26.45.0, 2026-11-05)
- **One event the server rejects blocked every later upload** (the batch failed, sync stopped, and the next sync sent the same batch first). Now: a 422 naming events sets exactly those aside; a 400/413/422 without an index halves the batch until the bad event is found. Set-aside events (`usage_events.sync_quarantined_at`, additive local column) are skipped, retried daily and on Full Resync, and shown in the app ("Set aside: N") and in `metr status`. More than 50 in one sync stops instead (likely a server problem). Auth, rate-limit and 5xx errors still stop and retry next sync as before.

## Fixed on `fix/reconcile-mysql` (2026-11-05)
- **`GET /api/v1/sync/reconcile` returned 500 on production since it was deployed**: the SQL alias `lines` is a reserved word in MySQL (tests ran on SQLite, which accepts it). `metr reconcile` always failed. Fixed: alias `line_count` (JSON key unchanged). Proven with `scripts/test-backend-mysql.sh` (old code fails there with the same 1064 error as production).

## Checked 2026-11-05: Codex `exec --json` handoff outputs are not a gap
- Mac `~/.codex/handoffs/**/*.jsonl`: 27 files, 23 `turn.completed` usage records in 23 threads; every one of those threads also has its own rollout file in `sessions`/`archived_sessions`, which METR counts. Counting handoffs as well would double count. No change.

## Checked 2026-11-05: Claude fast mode, server tools, iterations — nothing missing
- the20th + Mac, ~237k Claude usage records: `speed` is always "standard" (no fast mode), `service_tier` "standard"; `server_tool_use` web_search/web_fetch requests all 0 (no per-request search fees); `usage.iterations` sums equal the top-level counts (6 Mac requests with 2 iterations differ by 0.008%). No pricing change needed.

## Checked 2026-11-05: Claude desktop `local-agent-mode-sessions` (Mac) — not worth a scanner
- 1,975 files, but only 3 session logs (2026-04-16 ×2, 2026-05-10) with 43 model calls (Sonnet 4.6, one Opus 4.7); their own `result` records total $1.54. The rest are skill/tool files. Not scanned; PLAN M4 item B closed.

## Fixed 2026-11-05: manual `metr sync` stuck behind a scheduled run that only waited (CLI, branch fix/cli-lock-after-wait)
- Seen on the20th at 13:07–13:20 (load ~23 on 8 cores from other builds): `metr run` took the database lock, then waited for the load to drop, so a manual `metr sync` hung silently. Now the scheduled run takes the lock after its wait, and a command that has to wait says so.

## Checked 2026-11-05: Codex app threads (Mac `~/.codex/state_5.sqlite`) — no gap
- 263 threads (tokens_used 6.85B in total); every one has its rollout file on disk, which METR scans. METR's Mac Codex input without rewrite copies is ~7.6B, the same order. No sqlite fallback needed (gap item 2 / PLAN M4 closed).

## Open
- **Server keeps rows a device no longer has** (found 2026-11-05): the Mac's local DB has 86,434 Codex calls, the server 87,588 for that device. The 1,154 server-only rows (Apr–Oct, 99.2M input tokens ≈ 0.8%, mostly uploaded 2026-09-13 by old versions) match no local raw-line hash; 913 have a twin on the server with the same timestamp and tokens, so most look like Codex repeated totals that old clients counted and later local clean-ups removed. The server has no way to exclude such rows from totals. Proposal for Petar: an additive `superseded_at` flag set by `metr reconcile` from the device's own id list (undoable), excluded from dashboards. Not done (touches ~35 dashboard queries).
- **Server-side same-device duplicates:** macos-m1.local (stale, May) has 12 Codex raw lines stored twice (12 extra rows). Reported only.
- **Desktop: newest-call line can show the scan time** for records without a timestamp (they fall back to now()). Display only.
- **Claude Code inside WSL is not scanned** by the Windows app (only `%USERPROFILE%` and `%LOCALAPPDATA%\ClaudeCode`). Unknown whether NX64 uses WSL.
- **On MySQL (`scripts/test-backend-mysql.sh`) 3 tests fail, all test-side:** PricingRealismTest spelled-differently (MySQL collation is case-insensitive, so the count query matches both spellings; the code under test behaves), ReportsTest favorites (MySQL JSON reorders keys, so the redirect URL has a different query order), SyncTest subscription idempotent (also fails on SQLite).
- **Backend test suite has 9 pre-existing failures on SQLite** (found 2026-10-29 while adding the reconcile endpoint; not caused by it): DashboardTest ×3 (`GREATEST()` is MySQL-only, tests run on in-memory SQLite), RenewSubscriptionsTest ×3, SubscriptionsPageTest ×2, SyncTest::test_subscription_sync_is_idempotent (likely date-dependent). Production runs MySQL. Run with: `docker run --rm -v $PWD:/app -w /app -e CACHE_STORE=array php:8.4-cli php vendor/bin/phpunit` in sync-server/backend after `composer install`.

## Fixed 2026-12-13: overlapping uploads from one device failed with a 500
- Two uploads of the same device both inserted the same conversation (1062 on its unique key; production, 8 Dec, twice, NX64). The ingest transaction now locks the device row first. Race on MySQL 8.0: 60 of 90 batches failed before, 0 after.
