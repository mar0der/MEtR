# Review findings

Reviewers (Codex or Claude subagents) append findings here before each deploy.

## 2026-10-29 — branch fix/codex-zstd-homes (Claude subagent reviewer; Codex quota exhausted)
No new double-count path for Codex tokens. Findings and disposition:
- R1 (med-high) repeated-token_count rows already stored are never removed (no PARSER_VERSION bump, reparse never deletes) → FIX: bump parser version; on a complete Codex file reparse delete that file's rows whose raw hash is no longer produced. Server keeps already-synced repeats (~0.2%), noted.
- R2 (med) Windows `\\?\`/case and macOS symlink paths → duplicate Codex source → FIX: canonical, case-folded path keys.
- R3 (med) removed auto sources come back → FIX: dismissed_source_paths table.
- R4 (med-low) duplicate-update rewrites synced rows' source/conversation → FIX: Codex duplicates are left untouched.
- R5 (med-low) source inside a Codex home blocks the home → FIX: only an ancestor that actually walks the home blocks it (also fixes tester T2).
- R6 (low-med) drift false positives for non-Codex parsers and OS junk files → FIX.
- R7 (low) partial/truncated reads drop the file → FIX: lossy UTF-8 per line; keep events read so far, do not mark indexed.
- R8 (low) drift not computed for already-indexed files → covered by R1 bump.
- R9 (low) lookup can match generic rows → FIX: `AND parser_id = 'codex'`.
- R10 (low) Windows `~\` CODEX_HOME, `\\?\` compare → FIX; macOS GUI apps don't see CODEX_HOME (noted, default homes cover Petar's setup).
- Pre-existing: update_codex_context takes session_id from any payload.id → FIX: only from session_meta.
- Perf: startup cleanup scans table each start (ms) → acceptable.

## 2026-10-29 — re-review of d770938 (Claude subagent)
Confirmed fine: hash stability, byte line reader offsets (= BufRead::lines), incomplete-file handling, early return, path keys, dismissed sources, unchanged Claude standard paths.
- RR1 (med) path-based stale cleanup misses rollouts that moved since first scan → FIX: delete rows by the raw hash of skipped re-emits, any path.
- RR2 (med-low) path-based cleanup could delete newer rows of a plain twin → FIX: same (only re-emit hashes are ever deleted); regression test with twins.
- RR3 (low) session-id fix did not repair stored rows → FIX: re-parse updates conversation_id on existing Codex rows; orphan conversations are removed by the startup cleanup.
- RR4 (low) manual add of a ~/.claude symlink alias fell back to the generic parser → FIX: raw CLAUDE_CONFIG_DIR still counts in is_configured_claude_path.
- RR5 (low, accepted) a generic source over a Codex folder can now hold a second copy of a line the Codex source also stores; not a supported setup.

## 2026-10-29 — branch feat/linux-cli (Claude subagent reviewer)
Desktop move verified clean (35 commands identical, build/feature/workspace paths unchanged for CI).
- C1 (med) self-update compared against cli/Cargo.toml version → FIX: `metr_lib::VERSION` (core version, bumped by releases); release script bumps cli too.
- C2 (med) concurrent writers can hit "database is locked" → FIX: exclusive lock file for writing commands + IMMEDIATE scan transactions.
- C3 (med, root) predictable /tmp build dir in self-update → FIX: fresh 0700 dir under ~/.cache/metr (create, not create_all).
- C4 (med) slow client hangs web UI → FIX: own std HTTP/1.0 server, 10 s read/write timeouts, 32-connection cap, close after each response (tiny_http dropped).
- C5 (med) desktop app + CLI on one machine double count (two devices) → FIX: `login`/`install` refuse when the Linux desktop DB exists (`--allow-with-desktop` to override).
- C6 (low-med) `[Sync]` logs on stdout break `--json` → FIX: stderr.
- C7 (low-med) constantly busy server never syncs → FIX: run anyway (still niced) when the last ok run is older than `--force-after-hours` (24).
- C8 (low) root running a user-writable binary; no hardening → FIX: `--system` requires root-owned, non-writable binary path; system units sandboxed (NoNewPrivileges, ProtectSystem=strict, PrivateTmp, ReadWritePaths = METR dirs; web: ProtectHome=read-only).
- C9 (low) any 100.64/10 address accepted → FIX: must be one of `tailscale ip`.
- C10 (low) maintenance never called → FIX: after login and each run.
- C11 (low) the18th: `--system` scans root's home only → open question for Guardian (which users run Codex there).
- C12 (low) stale web unit on reinstall, `%` in path, non-atomic token write, CLI/desktop binary name collision → FIXED (`metr-cli` build name, installed as `metr`). `--locked` kept: release commits include Cargo.lock.

## 2026-10-29 — branch feat/reconcile-endpoint (incremental scan, sync retry, reconcile; Claude subagent)
Confirmed sound: Codex/Claude resume (state, re-emit hashes, CRLF offsets, zst never resumed), retry idempotency, reconcile endpoint (ONLY_FULL_GROUP_BY-safe, user-scoped, auth + throttle, no migrations).
- M1 (high) whole-JSON sources (Gemini, Cline, Continue) stopped importing after the first scan (resume point saved, fallback skipped) → FIX: resume only codex/claude `.jsonl`; fallback whenever parsing starts at byte 0; regression test.
- M2 (med) desktop sync held the DB lock through 429/backoff sleeps (minutes) → FIX: `SyncPatience::ReturnQuickly` for the desktop (stop at 429/5xx as before, short network retries); CLI timer keeps `WaitForServer`.
- M3 (low) `metr reconcile` counted zero-token events the server skips → FIX: same zero-token filter locally.
- Not new: one rejected event blocks later batches (now 250 per batch) → noted for M4.

## 2026-10-29 — branch fix/price-parity (Claude subagent)
Cost math matches the client in every case checked; nothing breaks before the migration; re-sent events update cost.
- P1 (med) before the migration, events priced with the 1-hour split but stored without it → a later repricing lowers them → FIX: until the column exists, price without the split (stored tokens and cost stay consistent). Auto-migrate on deploy NOT added (policy: migrations need Petar's OK).
- P2 (med) existing server rows only get the split after a full resync per device → in STATUS needs-petar / handover.
- P3 (low) client repriced twice per run → FIX: rely on the reprice inside the price pull.

## 2026-10-29 — branch feat/reprice-command (Claude subagent)
Fine: isDirty with decimal:10, chunkById + whereNull paging, price cache per run, UTC timestamps, web price edit path.
- R1 (med-low) case-insensitive MySQL DISTINCT could drop unpriced mixed-case models from the nightly run → FIX: lowercased keys.
- R2 (med) --dry-run wrote and rolled back, holding row locks that can stall syncs → FIX: dry run computes without writing.
- R3 (med, pre-existing) same effective_from on old/new price rows → resolver could pick the old price → FIX: tie-break newest created_at, id.
- R4 (low) alias-only changes missed → FIX: --changed-since uses updated_at.
- minor: --only-missing + --changed-since now rejected; dry-run report labels "before".

## 2026-10-30 — branch fix/pricing-realism (Claude subagent)
Fine: lock (in-process reprice allowed, release in finally, Redis owner check), prune never changes a price, pricesEqual with decimal strings/NULLs, closing stale rows keeps history.
- E1 (high) "estimated" kept only in pricing_match_confidence → lost after any missing/missing_price pass → FIX: flag in warnings_json (`cache_write_1h_unreported`), reprice reads the flag.
- E2 (med) upgraded client re-sends never-reparsed rows with 1h=0 → estimate silently dropped → FIX: 0 with unchanged cache_write keeps an existing flag.
- E3 (med) estimate --device matched display names across all users → FIX: ids only; only events stored before the split existed (config cutoff).
- E4 (med) MySQL case-insensitive model match could close another spelling's row daily → FIX: exact match in PHP.
- E5 (low) reprice vs ingest race → self-heals on the next reprice; not fixed.
- E6 (low) prune crashed on NULL created_at → FIX: skip.
- Extra: closing stale open rows no longer bumps updated_at (avoids one full reprice).
- Re-review: E7 (med) estimate could hit events re-sent with real 0s after the cutoff (created_at does not move) → FIX: refuse devices seen since the cutoff (they resend instead). E8 (low) JSON re-formatting counted unchanged rows → FIX: rewrite only when the flag changes. E9 (low) object warnings lost keys → FIX: keep keys.

## 2026-10-30 — branch fix/desktop-auto-sync (Claude subagent)
No blocking findings (no deadlock: sync_now drops its first lock before the blocking task; server dedupes re-sent calls).
- A1 (med) background sync's progress events left a stuck "Syncing…" status → FIX: background sync sets a final status line.
- A2 (med) background upload holds the DB lock with Sync buttons still enabled → FIX: one shared busy flag; Sync buttons disabled while any sync runs; auto-sync skips if a sync is running.
- A3 (low) a rejected batch (sync_error) would retry every 5 min → FIX: auto-sync counts only pending calls without sync_error; errored ones wait for the hourly attempt.
- A4 (low) newest-call sort by string → FIX: sort by Date.parse.
- A5 (low) records without timestamp show scan time as newest → noted in BUGS.md (display only).

## 2026-11-05 — branch fix/reconcile-mysql (Claude subagent)
- No blocking findings. Fix complete; no other reserved-word aliases in backend raw SQL; JSON shape unchanged (client reads only `duplicates.same_device[].device_id`).
- Minor, fixed: test script now exits with a clear message if MySQL is not ready.
- Minor, checked, no change: `orderByRaw(... .$direction)` in WebController is safe (`dashboardTableSort` limits it to asc/desc).

## 2026-11-05 — branch fix/codex-rewrite-dupes (Claude subagent)
Ingest check: no findings (index (user_id, provider_id, timestamp) used; seconds/timezone consistent; Full Resync with both copies in one batch keeps one).
Fixed:
- B1 (blocking) `--apply` used offset pagination; an upload mid-scan could make a unique row look like its own copy and delete it (reproduced by the reviewer). Now one `ROW_NUMBER()/FIRST_VALUE() OVER (PARTITION BY …)` statement picks the extras from one snapshot.
- S2 Backup used `json_encode` without a check; now `JSON_THROW_ON_ERROR`, written line by line, and the backup's ids must equal the rows to delete before anything is deleted.
- S3 Restore skips rows already present by id or (device_id, source_event_id), or whose device is gone, and reports them, instead of failing the whole restore.
- M4 The call key now includes cache_write, cache_read and unknown tokens (total-only Codex lines keep all four main counts at 0).
Noted: M8 after Full Resync, client changes to the kept call are skipped as duplicates (totals stay right). `--apply` best run at a quiet time.
## 2026-11-05 — branch feat/sync-quarantine (Claude subagent)
No blocking findings. Fixed:
- S1 A refusal unrelated to events (422 on device_uuid, proxy 400) could bisect and set good events aside, 50 per sync. Now: 422 with `errors` but no `events.<i>` key stops; a single unnamed refusal is set aside only if a smaller batch succeeded in the same sync. Test `refusal_unrelated_to_events_sets_nothing_aside`.
- S2 A 422 naming more than 50 events tripped the cap and left sync stuck as before. Now the cap applies only to events found by splitting; events the server names are always set aside. Test `events_named_by_the_server_are_all_set_aside` (80 named).
- M3 Status line said "Upload failed" after a sync that worked. The set-aside count is now `SyncResult.set_aside`, not an error; app and CLI show it separately.
- M6 Progress total no longer counts set-aside events that are not due.
- M7 A successful upload clears `sync_quarantined_at`.
Noted, not changed: M4 daily retries count toward the unnamed cap again (converges); M5 request volume with many unnamed refusals is bounded (desktop stops on 429); bad data causing a 500 is still a Stop (unchanged from before).
Re-review (Claude subagent): S1, S2, M3, M6, M7 confirmed fixed; no infinite loop. New and fixed:
- R1 An unnamed bad event that is the oldest pending one stayed stuck (every split contains it; no smaller batch can succeed first). Now it is set aside provisionally and kept aside only if a later batch succeeds; after 3 unnamed refusals in a row with nothing accepted, sync stops and puts them back (server problem). Test `oldest_bad_event_unnamed_is_set_aside_once_others_upload`.
- R4 A failed sync now also shows how many were set aside.

## 2026-11-05 — feat/sync-quarantine: Codex rewrite dedupe in the scanner (Claude subagent)
No blocking findings; no realistic false positives (missing timestamps get a unique now(); re-emits keep their own timestamp; zst twins and overlapping homes still go through the raw-hash path first).
- S1 fixed: the copy clean-up ran on every start (~0.4 s full-table sort while holding the DB lock). Now a one-time job recorded in `maintenance_done`; import prevents new copies.
- M3 fixed: test now also checks that a real new call is still imported by an incremental scan, and that the one-time job does not run again.
- Noted: key is per provider, not per session (as on the server); adding conversation_id would be stricter. Not done.

## 2026-11-05 — feat/sync-quarantine: background tracking + start at login (Claude subagent)
No blocking findings (no deadlock; blocking_lock in setup cannot panic; no capability entries needed). Fixed:
- S1 Setup waited for the DB lock held by start-up maintenance (window frozen for the cost recalculation). Autostart is now set up on the setup's own connection before it is shared.
- S3 The macOS LaunchAgent keeps the path it was created with; now re-registered on every start when enabled; no auto-enable from an AppTranslocation copy.
- S4 The "on by default" marker is recorded only when enabling worked (retried next start otherwise).
- Minor: no login item from debug builds; a panic in a background pass is caught and logged, tracking continues.
Noted, not changed: S2 a background sync holds the DB lock for its upload (same as Sync); UI waits silently if the server is slow. Linux builds also register autostart; Windows Run value unquoted (plugin behaviour); background pass does not pull server prices (manual Sync does).

## 2026-11-05 — branch feat/desktop-reconcile (Claude subagent)
No blocking findings; field names match headless::reconcile and the server endpoint.
- S1 fixed: the DB lock was held during the server request (up to 120 s). `headless::reconcile` is split into `reconcile_local` (under the lock) and `reconcile_with_server` (without it).
- M3/M4/M5 fixed: "Nothing to compare yet" when there are no calls; calls not uploaded yet are named; an old table is cleared on a new check.
- Noted: server errors (401, 404 from an old server) are shown raw.

## 2026-11-05 — branch fix/resend-1h-split (Claude subagent)
No blocking findings; re-sent Claude events match the existing server rows (source_event_id, then request_id/message_id) and are repriced with the real split.
- S1 fixed: the common Claude update path (request_id legacy UPDATE) did not reset synced_at; now it does when the 1-hour value changes (SET reads old values). Test checks both paths and that a repeat scan does not re-mark.
- S2 fixed: the one-time job no longer re-parses (parser 0.1.11 already did); the background pass uploads at most 20 batches (5,000 calls) per pass, so a backlog does not hold the DB lock for many minutes.
- M3 fixed: the job runs under catch_unwind.
- Noted: the CLI never runs the job (the20th is already exact).

## 2026-11-05 — branch fix/cli-lock-after-wait (Claude subagent)
No blocking findings: every write after the wait runs under the lock; `try_lock`/`lock` errors handled. Noted (low): the skipped_busy record is written without the lock, so a manual `metr run` overlapping the timer can lose a newer last_ok_at (cosmetic); `waited_seconds` now includes the lock wait.

## 2026-12-13: `fix/ingest-device-lock` (Claude subagent, code reading only): safe to deploy
Not blocking; all open unless noted:
- Low-medium, pre-existing: two devices uploading the same new project at once can create two `projects` rows (`ResolveProject.php`; no unique key on user + name).
- Low, pre-existing: an event matching row A by source_event_id but carrying a request_id already on row B fails with 1062 on every retry (`IngestUsageEvents.php`).
- Low, pre-existing: repricing can overwrite the cost of an event whose tokens changed in between (`RepriceModelUsage.php`); known as E5.
- Low, pre-existing: project merge and clear-data take no device lock and no transaction.
- Low: `metr:events:dedupe-codex --restore` can hit 1062 against a live upload; run it when nothing uploads.
- Low, new: registration or alias edits wait while an upload of that device runs, and fail with a 500 after 50 s.
- Low: the new test checks query order only; on MySQL it should also assert `for update`.
