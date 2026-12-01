import { describe, expect, it, vi } from 'vitest';

vi.setConfig({ testTimeout: 60_000 });
import { handle, type FakeContext } from '../fake/plugin';
import { ApiError, type Transport } from './client';
import { estimate, PartsRunner, statsSpec, type Clock } from './parts';

const NOW = Date.UTC(2026, 10, 30, 12, 34, 56, 789);
const NOW_S = Math.floor(NOW / 1000);
const clock: Clock = { now: () => 0, setTimeout: () => 0, clearTimeout: () => {} };

function fakeTransport(ctx: FakeContext): Transport {
  return async (_op, request) => {
    const r = handle(request, ctx);
    if (r.status !== 200) throw new ApiError({ kind: 'http', status: r.status, message: r.body });
    return JSON.parse(r.body);
  };
}

describe('the estimate of the time left', () => {
  it('comes from the files left and the files read per second, not from the range covered', () => {
    // Later calls read more files: 40, 80, 160 files in 1, 2, 4 s. Covered time says nothing of that.
    const samples = [
      { usedMs: 1000, files: 1000, coveredSeconds: 100 },
      { usedMs: 3000, files: 920, coveredSeconds: 300 },
    ];
    expect(estimate(samples, 10_000)).toBe(23_000);
    expect(estimate(samples.slice(0, 1), 10_000)).toBeNull();
    expect(estimate([{ usedMs: 1000, files: null, coveredSeconds: 100 }], 1000)).toBe(9000);
    expect(estimate([{ usedMs: 1000, files: 0, coveredSeconds: 100 }], 1000)).toBe(0);
  });

  it('is close to the time a 90-day count of the fake actually takes, as files per call double', async () => {
    const ctx: FakeContext = { scenario: 'long', seed: 1, nowMs: NOW };
    const runner = new PartsRunner(statsSpec, { transport: fakeTransport(ctx), clock, budgetMs: Number.POSITIVE_INFINITY });
    const seen: { usedMs: number; estimateMs: number | null }[] = [];
    const done = new Promise<void>((resolve) =>
      runner.subscribe(() => {
        const s = runner.getSnapshot();
        if (s.parts > seen.length) seen.push({ usedMs: s.usedMs, estimateMs: s.estimateMs });
        if (s.state.kind === 'complete' || s.state.kind === 'incomplete') resolve();
      }),
    );
    runner.ask({ op: 'stats', query: { after: NOW_S - 90 * 86_400, before: NOW_S + 1, where: [] }, timeline: { step: 86_400, origin: 0 } });
    await done;
    const total = runner.getSnapshot().usedMs;
    // The 20-second rule would pause this count: it takes more than 20 s of server time.
    expect(total).toBeGreaterThan(20_000);
    expect(seen[0]!.estimateMs).toBeNull();
    // From the second answer on, the estimate is within a quarter of the time actually left.
    for (const s of seen.slice(1, -1)) {
      const left = total - s.usedMs;
      expect(Math.abs(s.estimateMs! - left)).toBeLessThan(left * 0.25);
    }
    runner.dispose();
  });
});
