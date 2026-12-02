// @vitest-environment jsdom
// `suggest` as features read it: the parts added in order, values once with their cut flag, at most
// `limit`; the full list; the `budget` issue as progress; the id columns refused without a request.
import { act, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it } from 'vitest';
import type { Transport } from './client';
import { PartsRunner, SettledCache, suggestSpec, type PartsSnapshot, type SuggestAcc } from './parts';
import { suggestView, useSuggest, type SuggestView } from './suggest';
import { PartsEnvProvider } from './useParts';
import { validateAnswer } from './validate';
import type { Status, SuggestAnswer, SuggestRequest } from './wire';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const REQ: SuggestRequest = { op: 'suggest', after: 0, before: 100, key: 'attributes.route', term: '', limit: 4 };
const next = (before: number) => ({ v: 1, op: 'suggest', query: 'q', before });
const part = (values: string[], covered: [number, number], o: { cut?: number[]; truncated?: boolean; more?: boolean; issues?: Status['issues'] } = {}): SuggestAnswer => ({
  values,
  truncated: o.truncated ?? false,
  ...(o.cut ? { cut: o.cut } : {}),
  status: {
    complete: !o.more,
    covered: { after: covered[0], before: covered[1] },
    ...(o.more ? { next: next(covered[0]) } : {}),
    remaining: { files: o.more ? 1 : 0, bytes: 0 },
    took_ms: 0,
    settled_before: 0,
    searched: [],
    issues: o.issues ?? (o.more ? [{ kind: 'budget', detail: 'the walk stopped at its deadline; `next` continues it' }] : []),
  },
});

const add = (parts: SuggestAnswer[], req = REQ) => parts.reduce((acc, a) => suggestSpec.add(acc, a), suggestSpec.empty(req));

describe('adding the parts of a suggest question', () => {
  it('keeps each value once, in order, with its cut flag; the whole values alone in `values`', () => {
    const acc = add([part(['b', 'a'], [50, 100], { more: true, cut: [1] }), part(['a', 'c'], [0, 50])]);
    expect(acc.items).toEqual([
      { value: 'b', cut: false },
      { value: 'a', cut: true },
      { value: 'c', cut: false },
    ]);
    expect(acc.full).toBe(false);
  });

  it('an entry seen cut in a later part is marked cut', () => {
    expect(add([part(['a'], [50, 100], { more: true }), part(['a'], [0, 50], { cut: [0] })]).items).toEqual([{ value: 'a', cut: true }]);
  });

  it('holds at most `limit`; one more value makes the list full, as one call would say', () => {
    const acc = add([part(['a', 'b', 'c'], [50, 100], { more: true }), part(['c', 'd', 'e'], [0, 50])]);
    expect(acc.items.map((i) => i.value)).toEqual(['a', 'b', 'c', 'd']);
    expect(acc.full).toBe(true);
    const exact = add([part(['a', 'b'], [50, 100], { more: true }), part(['c', 'd'], [0, 50])]);
    expect(exact.full).toBe(false);
    expect(add([part(['a', 'b', 'c', 'd'], [0, 100], { truncated: true })]).full).toBe(true);
  });

  it('any split of one call’s list into parts gives that list', () => {
    // One call: newer files first; the parts split the files, each listing its own files' values once.
    const files = [['x', 'y'], ['y', 'z', 'éé'], ['a'], ['z', 'b'], ['c', 'd', 'e']];
    const limit = 6;
    const listOf = (fs: string[][]) => {
      const seen: string[] = [];
      for (const f of fs) for (const v of [...f].sort()) if (!seen.includes(v)) seen.push(v);
      return seen;
    };
    const all = listOf(files);
    const whole = { values: all.slice(0, limit), truncated: all.length > limit };
    for (let mask = 0; mask < 1 << (files.length - 1); mask++) {
      const groups: string[][][] = [[]];
      files.forEach((f, i) => {
        groups[groups.length - 1]!.push(f);
        if (i < files.length - 1 && mask & (1 << i)) groups.push([]);
      });
      const parts = groups.map((g, i) => {
        const vs = listOf(g);
        return part(vs.slice(0, limit), [0, 1], { truncated: vs.length > limit, more: i < groups.length - 1 });
      });
      const acc = add(parts, { ...REQ, limit });
      expect(acc.items.map((i) => i.value)).toEqual(whole.values);
      expect(acc.full).toBe(whole.truncated);
    }
  });
});

function scripted(answers: SuggestAnswer[]) {
  const calls: SuggestRequest[] = [];
  const transport = (async (_op: string, r: SuggestRequest) => {
    calls.push(r);
    const a = answers[calls.length - 1];
    if (!a) throw new Error('no more answers');
    expect(validateAnswer('suggest', a)).toEqual([]);
    return a;
  }) as unknown as Transport;
  return { transport, calls };
}

function until(runner: PartsRunner<'suggest', SuggestAcc>, ok: (s: PartsSnapshot<SuggestAcc>) => boolean) {
  return new Promise<PartsSnapshot<SuggestAcc>>((resolve) => {
    const check = () => ok(runner.getSnapshot()) && resolve(runner.getSnapshot());
    runner.subscribe(check);
    check();
  });
}

describe('the view of a suggest question', () => {
  it('continues with the same request plus `next`; `budget` is progress, not an issue', async () => {
    const { transport, calls } = scripted([part(['a'], [60, 100], { more: true }), part(['b'], [0, 60], { issues: [{ kind: 'remote_unavailable', files: 1, detail: 'files in remote storage are not fetched for this operation' }] })]);
    const runner = new PartsRunner(suggestSpec, { transport });
    runner.ask(REQ);
    const snap = await until(runner, (s) => s.state.kind === 'incomplete' || s.state.kind === 'complete');
    expect(calls[1]).toEqual({ ...REQ, next: next(60) });
    expect(snap.issues).toEqual([{ kind: 'remote_unavailable', files: 1, detail: 'files in remote storage are not fetched for this operation' }]);
    const v = suggestView(REQ, snap);
    expect(v).toMatchObject({ values: [{ value: 'a', cut: false }, { value: 'b', cut: false }], searching: false, hasMore: false, completeFrom: 0, full: false, refused: null });
  });

  it('while parts are coming: searching, and complete from the covered start', async () => {
    let release!: () => void;
    const transport = (async (_op: string, r: SuggestRequest) => {
      if (!r.next) return part(['a'], [60, 100], { more: true });
      await new Promise<void>((res) => (release = res));
      return part([], [0, 60]);
    }) as unknown as Transport;
    const runner = new PartsRunner(suggestSpec, { transport });
    runner.ask(REQ);
    const snap = await until(runner, (s) => s.parts === 1);
    expect(suggestView(REQ, snap)).toMatchObject({ searching: true, hasMore: true, completeFrom: 60, full: false });
    expect(snap.state.kind).toBe('counting');
    release();
    const done = await until(runner, (s) => s.state.kind === 'complete');
    expect(suggestView(REQ, done)).toMatchObject({ searching: false, hasMore: false, completeFrom: 0 });
  });

  it('a full list stops the walk and is complete for the whole window', async () => {
    const { transport, calls } = scripted([part(['a', 'b', 'c'], [60, 100], { more: true }), part(['d', 'e'], [30, 60], { more: true })]);
    const runner = new PartsRunner(suggestSpec, { transport });
    runner.ask(REQ);
    const snap = await until(runner, (s) => s.state.kind === 'complete');
    expect(calls).toHaveLength(2);
    expect(suggestView(REQ, snap)).toMatchObject({ full: true, hasMore: false, searching: false, completeFrom: 0 });
  });
});

describe('useSuggest', () => {
  async function mount(request: SuggestRequest, transport: Transport): Promise<{ view: () => SuggestView; unmount: () => Promise<void> }> {
    let view!: SuggestView;
    function Probe() {
      view = useSuggest(request);
      return null;
    }
    const el = document.createElement('div');
    const root = createRoot(el);
    const wrap = (n: ReactNode) => <PartsEnvProvider env={{ transport, cache: new SettledCache() }}>{n}</PartsEnvProvider>;
    await act(async () => root.render(wrap(<Probe />)));
    await act(async () => new Promise((r) => setTimeout(r, 10)));
    return { view: () => view, unmount: () => act(async () => root.unmount()) };
  }

  it('refuses the id columns locally, without a request, and says so', async () => {
    for (const key of ['trace_id', 'span_id']) {
      const { transport, calls } = scripted([]);
      const m = await mount({ ...REQ, key }, transport);
      expect(calls).toEqual([]);
      expect(m.view()).toMatchObject({ key, refused: 'no_completion', values: [], searching: false, state: { kind: 'idle' } });
      await m.unmount();
    }
  });

  it('asks other keys and gives the values', async () => {
    const { transport, calls } = scripted([part(['GET', 'POST'], [0, 100])]);
    const m = await mount(REQ, transport);
    expect(calls).toHaveLength(1);
    expect(m.view().values.map((v) => v.value)).toEqual(['GET', 'POST']);
    await m.unmount();
  });
});
