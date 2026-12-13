<?php

namespace Tests\Feature;

use App\Models\Device;
use App\Models\Provider;
use App\Models\UsageEvent;
use App\Models\User;
use App\Services\Sync\IngestUsageEvents;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Storage;
use Tests\TestCase;

class CodexRewriteDupesTest extends TestCase
{
    use RefreshDatabase;

    private function event(string $id, string $hash, array $tokens, string $timestamp = '2026-08-01T20:07:27.963Z', string $provider = 'openai'): array
    {
        return [
            'source_event_id' => $id,
            'source_event_hash' => $hash,
            'provider_id' => $provider,
            'timestamp' => $timestamp,
            'model' => 'gpt-5.5',
            'tokens' => $tokens + ['input' => 0, 'output' => 0, 'cached_input' => 0, 'cache_write' => 0,
                'cache_read' => 0, 'reasoning' => 0, 'tool' => 0, 'unknown' => 0],
            'warnings' => [],
        ];
    }

    public function test_upload_locks_the_device_before_reading_stored_calls(): void
    {
        Provider::factory()->create(['id' => 'openai', 'display_name' => 'OpenAI']);
        $user = User::factory()->create();
        $device = Device::factory()->create(['user_id' => $user->id, 'device_uuid' => 'mac']);
        $queries = [];
        DB::listen(function ($query) use (&$queries) {
            $queries[] = $query->sql;
        });

        app(IngestUsageEvents::class)->handle($device, 'b1', [$this->event('e-1', 'hash-1', ['input' => 5])]);

        // The batch record is written before the transaction; the next query is
        // the transaction's first and fixes its snapshot on MySQL.
        $afterBatch = array_values(array_filter($queries, fn ($sql) => ! str_contains($sql, 'sync_batches')));
        $this->assertMatchesRegularExpression('/^select .id. from .devices. where/', $afterBatch[0]);
        $this->assertSame(1, UsageEvent::count());
    }

    public function test_upload_skips_a_codex_call_already_stored_under_another_hash(): void
    {
        Provider::factory()->create(['id' => 'openai', 'display_name' => 'OpenAI']);
        Provider::factory()->create(['id' => 'anthropic', 'display_name' => 'Anthropic']);
        $user = User::factory()->create();
        Device::factory()->create(['user_id' => $user->id, 'device_uuid' => 'mac']);
        $tokens = ['input' => 188008, 'cached_input' => 187136, 'output' => 148, 'reasoning' => 6];
        $post = fn (string $batch, array $events) => $this->actingAs($user)->postJson('/api/v1/sync/events', [
            'device_uuid' => 'mac', 'client_batch_id' => $batch, 'events' => $events,
        ])->assertOk();

        $post('b1', [$this->event('e-aug', 'hash-aug', $tokens)]);
        // Same call after Codex rewrote the file: new id and hash, same timestamp and tokens.
        $post('b2', [$this->event('e-sep', 'hash-sep', $tokens)])
            ->assertJsonPath('inserted', 0)->assertJsonPath('duplicates', 1);
        // A real other call: a different token count, or another second.
        $post('b3', [
            $this->event('e-2', 'hash-2', ['output' => 149] + $tokens),
            $this->event('e-3', 'hash-3', $tokens, '2026-08-01T20:07:28.100Z'),
        ])->assertJsonPath('inserted', 2);
        // Claude calls are never matched this way.
        $post('b4', [
            $this->event('c-1', 'hash-c1', $tokens, '2026-08-01T20:07:27.963Z', 'anthropic'),
            $this->event('c-2', 'hash-c2', $tokens, '2026-08-01T20:07:27.963Z', 'anthropic'),
        ])->assertJsonPath('inserted', 2);
        // Re-sending the stored row itself still updates it.
        $post('b5', [$this->event('e-aug', 'hash-aug', $tokens)])->assertJsonPath('updated', 1);

        $this->assertSame(3, UsageEvent::where('provider_id', 'openai')->count());
    }

    public function test_dedupe_command_reports_applies_with_backup_and_restores(): void
    {
        Storage::fake('local');
        Provider::factory()->create(['id' => 'openai', 'display_name' => 'OpenAI']);
        $user = User::factory()->create();
        $mac = Device::factory()->create(['user_id' => $user->id, 'device_uuid' => 'mac', 'display_name' => 'macos-mac']);
        $nx = Device::factory()->create(['user_id' => $user->id, 'device_uuid' => 'nx', 'display_name' => 'windows-nx']);
        $row = fn (Device $d, string $hash, string $created, int $output = 148) => UsageEvent::factory()->create([
            'user_id' => $user->id, 'device_id' => $d->id, 'provider_id' => 'openai', 'source_event_hash' => $hash,
            'timestamp' => '2026-08-01 20:07:27', 'input_tokens' => 188008, 'cached_input_tokens' => 187136,
            'output_tokens' => $output, 'reasoning_tokens' => 6, 'official_api_cost_usd' => 0.5,
            'created_at' => $created,
        ]);
        $keep = $row($mac, 'h-aug', '2026-08-04 22:31:52');
        $copy = $row($mac, 'h-sep', '2026-09-08 16:34:00');
        $copy2 = $row($mac, 'h-oct', '2026-10-01 10:00:00');
        $row($mac, 'h-other', '2026-08-04 22:31:53', 149);   // another call
        $row($nx, 'h-nx', '2026-08-04 22:31:52');             // same numbers on another device: not a copy

        $this->artisan('metr:events:dedupe-codex')
            ->expectsOutputToContain('2 extra Codex rows in 1 calls')
            ->assertSuccessful();
        $this->assertSame(5, UsageEvent::count());

        $this->artisan('metr:events:dedupe-codex --apply')->assertSuccessful();
        $this->assertSame(3, UsageEvent::count());
        $this->assertTrue(UsageEvent::whereKey($keep->id)->exists());
        $this->assertFalse(UsageEvent::whereKey($copy->id)->exists());
        $this->assertFalse(UsageEvent::whereKey($copy2->id)->exists());

        $backups = Storage::disk('local')->files('backups');
        $this->assertCount(1, $backups);
        $this->artisan('metr:events:dedupe-codex --restore='.$backups[0])
            ->expectsOutputToContain('Restored 2 rows')
            ->assertSuccessful();
        $this->assertSame(5, UsageEvent::count());
        $this->assertSame('h-sep', UsageEvent::find($copy->id)->source_event_hash);
    }
}
