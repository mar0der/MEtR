<?php

namespace App\Console\Commands;

use App\Services\Sync\IngestUsageEvents;
use Illuminate\Console\Command;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Storage;

/**
 * Codex sometimes rewrites a rollout file after METR read it, so older clients
 * imported the same call twice (same device, timestamp and token counts, but a
 * different line hash). Reports those copies per device; with --apply, writes
 * every removed row to a backup file first and deletes it. --restore=<file>
 * puts the rows back. The earliest-uploaded row of each call is kept.
 */
class DedupeCodexRewrites extends Command
{
    protected $signature = 'metr:events:dedupe-codex
        {--apply : Back up and delete the extra copies (default: report only)}
        {--restore= : Re-insert the rows from a backup file written by --apply}';

    protected $description = 'Report (or remove, with backup) Codex calls stored twice after a rollout rewrite';

    public function handle(): int
    {
        if ($file = $this->option('restore')) {
            return $this->restore($file);
        }

        // One ordered pass: rows of the same call are adjacent, earliest upload first.
        $fields = IngestUsageEvents::CODEX_CALL_FIELDS;
        $query = DB::table('usage_events')
            ->where('provider_id', 'openai')
            ->select('id', 'device_id', 'timestamp', 'created_at', 'official_api_cost_usd', ...$fields)
            ->orderBy('device_id')->orderBy('timestamp');
        foreach ($fields as $field) {
            $query->orderBy($field);
        }
        $query->orderBy('created_at')->orderBy('id');

        $extraIds = [];
        $perDevice = [];
        $calls = 0;
        $previousKey = null;
        $previousWasExtra = false;
        foreach ($query->lazy(5000) as $row) {
            $key = $row->device_id."\0".$row->timestamp;
            foreach ($fields as $field) {
                $key .= "\0".$row->$field;
            }
            if ($key === $previousKey) {
                if (! $previousWasExtra) {
                    $calls++;
                }
                $previousWasExtra = true;
                $extraIds[] = $row->id;
                $stats = &$perDevice[$row->device_id];
                $stats['rows'] = ($stats['rows'] ?? 0) + 1;
                $stats['input'] = ($stats['input'] ?? 0) + (int) $row->input_tokens;
                $stats['cost'] = ($stats['cost'] ?? 0) + (float) $row->official_api_cost_usd;
                unset($stats);
            } else {
                $previousWasExtra = false;
            }
            $previousKey = $key;
        }

        $names = DB::table('devices')->whereIn('id', array_keys($perDevice))->pluck('display_name', 'id');
        $this->table(['Device', 'Extra rows', 'Extra input tokens', 'Extra API value USD'], collect($perDevice)
            ->map(fn ($s, $id) => [$names[$id] ?? $id, $s['rows'], number_format($s['input']), number_format($s['cost'], 2)])
            ->values()->all());
        $this->info(sprintf('%d extra Codex rows in %d calls, $%s.', count($extraIds), $calls,
            number_format(array_sum(array_column($perDevice, 'cost')), 2)));

        if (! $this->option('apply')) {
            $this->line('Report only. Run with --apply to back up and delete the extra rows.');

            return self::SUCCESS;
        }
        if ($extraIds === []) {
            return self::SUCCESS;
        }

        $file = 'backups/codex-rewrite-dupes-'.now()->format('Ymd\THis\Z').'.jsonl';
        $lines = '';
        foreach (array_chunk($extraIds, 1000) as $chunk) {
            foreach (DB::table('usage_events')->whereIn('id', $chunk)->get() as $row) {
                $lines .= json_encode($row)."\n";
            }
        }
        Storage::disk('local')->put($file, $lines);
        $written = substr_count(Storage::disk('local')->get($file), "\n");
        if ($written !== count($extraIds)) {
            $this->error("Backup has $written rows, expected ".count($extraIds).'; nothing deleted.');

            return self::FAILURE;
        }

        DB::transaction(function () use ($extraIds) {
            foreach (array_chunk($extraIds, 1000) as $chunk) {
                DB::table('usage_events')->whereIn('id', $chunk)->delete();
            }
        });
        $this->info('Deleted '.count($extraIds).' rows. Backup: '.Storage::disk('local')->path($file));
        $this->line("Undo: php artisan metr:events:dedupe-codex --restore=$file");

        return self::SUCCESS;
    }

    private function restore(string $file): int
    {
        if (! Storage::disk('local')->exists($file)) {
            $this->error("No such backup: $file");

            return self::FAILURE;
        }
        $restored = 0;
        DB::transaction(function () use ($file, &$restored) {
            foreach (explode("\n", trim(Storage::disk('local')->get($file))) as $line) {
                $row = json_decode($line, true);
                if (is_array($row) && ! DB::table('usage_events')->where('id', $row['id'])->exists()) {
                    DB::table('usage_events')->insert($row);
                    $restored++;
                }
            }
        });
        $this->info("Restored $restored rows from $file.");

        return self::SUCCESS;
    }
}
