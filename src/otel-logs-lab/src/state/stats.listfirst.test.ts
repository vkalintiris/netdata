// "With free text in the question, the list goes first": the counts wait until the list's search rests.

import { describe, expect, it } from 'vitest';
import type { Transport } from '../api/client';
import { PartsRunner, rowsSpec, SettledCache, type Clock } from '../api/parts';
import type { Query, RowsAnswer, StatsAnswer } from '../api/wire';
import { questionKeyOf, searchRests, StatsCoordinator } from './stats';

class ManualClock implements Clock {
  t = 1000;
  now = () => this.t;
  setTimeout = () => 0;
  clearTimeout = () => {};
}

interface Call {
  op: string;
  signal: AbortSignal;
  answer(a: unknown, tookMs?: number): Promise<void>;
}

const settle = () => new Promise<void>((r) => setTimeout(r, 0));

function setup() {
  const clock = new ManualClock();
  const calls: Call[] = [];
  const transport = ((op: string, _request: unknown, signal: AbortSignal) =>
    new Promise((resolve) => {
      calls.push({
        op,
        signal,
        answer: async (a, tookMs = 0) => {
          clock.t += tookMs;
          resolve(a);
          await settle();
        },
      });
    })) as unknown as Transport;
  const c = new StatsCoordinator({ transport, clock, cache: new SettledCache(), publishOutcome: false, pageNow: () => 0 });
  const list = new PartsRunner(rowsSpec, { transport, clock });
  const ops = () => calls.filter((x) => !x.signal.aborted).map((x) => x.op);
  return { c, calls, clock, list, ops };
}

const TEXT: Query = { after: 1000, before: 2000, where: [], text: { value: 'needle', match: 'contains', scope: 'body' } };
const PLAIN: Query = { after: 1000, before: 2000, where: [] };
const TL = { timeline: { step: 100, origin: 0 } };

/** A part of a rare search: nothing found in 100 s of the window, 7 s of server time. */
function rowsPart(i: number): RowsAnswer {
  return {
    rows: [],
    resources: [],
    scopes: [],
    status: { complete: false, covered: { after: 1900 - i * 100, before: 2000 }, next: { v: 1, i }, settled_before: 0, took_ms: 7000, issues: [] },
  };
}

const statsAnswer: StatsAnswer = {
  status: { complete: true, covered: { after: 1000, before: 2000 }, settled_before: 0, issues: [] },
  timeline: { step: 100, origin: 0, buckets: [] },
};

describe('the list goes first', () => {
  it('sends no stats request of a question with free text until the list search rests, then starts by itself', async () => {
    const { c, list, ops, calls } = setup();
    c.listMounted();
    c.register(TL);
    c.setQuery(TEXT);
    list.ask({ op: 'rows', query: TEXT, limit: 200, direction: 'backward' });
    await settle();
    expect(ops()).toEqual(['rows']);
    expect(c.view(TL).afterList).toBe(true);
    expect(c.view(TL).state).toEqual({ kind: 'loading' });
    expect(c.total().afterList).toBe(false);

    // Three parts of 7 s: the list's 20-second rule pauses it; the chart starts at that moment.
    for (let i = 0; i < 2; i++) {
      await calls[calls.length - 1]!.answer(rowsPart(i), 7000);
      expect(searchRests(list.getSnapshot().state)).toBe(false);
      if (searchRests(list.getSnapshot().state)) c.listRested(questionKeyOf(TEXT));
      await settle();
      expect(ops().filter((o) => o === 'stats')).toEqual([]);
    }
    await calls[calls.length - 1]!.answer(rowsPart(2), 7000);
    expect(list.getSnapshot().state).toEqual({ kind: 'counting', waiting: 'budget' });
    expect(searchRests(list.getSnapshot().state)).toBe(true);
    c.listRested(questionKeyOf(TEXT));
    await settle();
    expect(ops()).toEqual(['rows', 'rows', 'rows', 'stats']);
    expect(c.view(TL).afterList).toBe(false);
    await calls[3]!.answer(statsAnswer);
    expect(c.view(TL).state).toEqual({ kind: 'complete' });
  });

  it('says so also to a view first read before its section registered (as a component renders before its effect)', async () => {
    const { c } = setup();
    c.listMounted();
    c.setQuery(TEXT);
    expect(c.view(TL).question).toBeNull();
    c.register(TL);
    await settle();
    expect(c.view(TL)).toMatchObject({ question: questionKeyOf(TEXT), afterList: true });
  });

  it('starts again from waiting when the question changes', async () => {
    const { c, ops } = setup();
    c.listMounted();
    c.register(TL);
    c.setQuery(TEXT);
    c.listRested(questionKeyOf(TEXT));
    await settle();
    expect(ops()).toEqual(['stats']);
    const other = { ...TEXT, text: { ...TEXT.text!, value: 'other' } };
    c.setQuery(other);
    await settle();
    // The old question's request is dropped and the new one waits for its own list search.
    expect(ops()).toEqual([]);
    expect(c.view(TL).afterList).toBe(true);
    c.listRested(questionKeyOf(TEXT));
    await settle();
    expect(ops()).toEqual([]);
    c.listRested(questionKeyOf(other));
    await settle();
    expect(ops()).toEqual(['stats']);
  });

  it('does not wait without free text, or without a list on the page', async () => {
    const plain = setup();
    plain.c.listMounted();
    plain.c.register(TL);
    plain.c.setQuery(PLAIN);
    await settle();
    expect(plain.ops()).toEqual(['stats']);
    expect(plain.c.view(TL).afterList).toBe(false);

    const noList = setup();
    noList.c.register(TL);
    noList.c.setQuery(TEXT);
    await settle();
    expect(noList.ops()).toEqual(['stats']);

    // The list goes away (the services view) while its search runs: the counts start.
    const gone = setup();
    const unmount = gone.c.listMounted();
    gone.c.register(TL);
    gone.c.setQuery(TEXT);
    await settle();
    expect(gone.ops()).toEqual([]);
    unmount();
    await settle();
    expect(gone.ops()).toEqual(['stats']);
  });

  it('holds the hidden total and opened fields too, and refreshes nothing while waiting', async () => {
    const { c, ops } = setup();
    c.listMounted();
    c.register({ values: 'attributes.a' });
    c.registerKey(JSON.stringify(['T']));
    c.setQuery(TEXT);
    await settle();
    expect(ops()).toEqual([]);
    expect(c.view({ values: 'attributes.a' }).afterList).toBe(true);
    expect(c.total().afterList).toBe(true);
    expect(c.refreshHead(1500, 2000, 1000).skipped).toBe(false);
    c.refreshValues('attributes.a');
    await settle();
    expect(ops()).toEqual([]);
  });

  it('counts a failure and the end as rest, and not loading, busy or counting on', () => {
    expect(searchRests({ kind: 'complete' })).toBe(true);
    expect(searchRests({ kind: 'incomplete', issues: [] })).toBe(true);
    expect(searchRests({ kind: 'failed', failure: { kind: 'unreachable', message: 'x' }, message: 'x', retryAt: null })).toBe(true);
    expect(searchRests({ kind: 'counting', waiting: 'stopped' })).toBe(true);
    expect(searchRests({ kind: 'counting', waiting: null })).toBe(false);
    expect(searchRests({ kind: 'loading' })).toBe(false);
    expect(searchRests({ kind: 'busy', attempt: 1, retryAt: 0 })).toBe(false);
  });
});
