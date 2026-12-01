// @vitest-environment jsdom
// Every hook of the shared pieces that feeds `useSyncExternalStore` must return the same snapshot until its
// data changes: otherwise React warns "the result of getSnapshot should be cached" and may loop until the
// page goes blank (a new total object on each read did, when switching to the services view).
import { act, StrictMode, useEffect, useSyncExternalStore, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { useThemeChoice } from '../app/theme';
import type { Transport } from '../api/client';
import { SettledCache } from '../api/parts';
import { PartsEnvProvider } from '../api/useParts';
import type { StatsRequest } from '../api/wire';
import { useAnnouncement, useToasts } from './announce';
import { useConnection } from './connection';
import { FieldNamesProvider, useFieldNames } from './fieldnames';
import { useFieldsDrawer, usePanelWidth } from './frame';
import { useRegisteredShortcuts } from './keys';
import { useFrozenAt } from './live';
import { useFailures, useMarks } from './outcome';
import { useCurrentRow, useHovered, useHoveredRow, useLoadedCount, useLoadedRows } from './rows';
import { StatsProvider, useCountedValues, useQuestionTotal, useReadQuestionTotal, useStatsCoordinator, useStatsTimeline, useStatsValues, type StatsCoordinator } from './stats';
import { useSuggest } from '../api/suggest';
import { useRecord } from '../api/record';
import { addressStore, useAddress, useAddressParams, useAddressState, useOwnParams } from './store';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
vi.hoisted(() => {
  const g = globalThis as { matchMedia?: unknown };
  g.matchMedia ??= () => ({ matches: false, addEventListener() {}, removeEventListener() {} });
});

const BAD = /getSnapshot should be cached|Maximum update depth|infinite loop/i;

/** Renders under strict mode, runs `steps`, and returns the console errors React printed. */
async function errorsOf(node: ReactNode, steps: () => Promise<void> = async () => {}): Promise<string[]> {
  const seen: string[] = [];
  const spy = vi.spyOn(console, 'error').mockImplementation((...a: unknown[]) => void seen.push(a.map(String).join(' ')));
  const el = document.createElement('div');
  const root = createRoot(el);
  try {
    await act(async () => root.render(<StrictMode>{node}</StrictMode>));
    await act(async () => new Promise((r) => setTimeout(r, 20)));
    await steps();
    await act(async () => root.unmount());
  } catch (e) {
    // An update loop throws out of the render.
    seen.push(String(e));
  } finally {
    spy.mockRestore();
  }
  return seen.filter((m) => BAD.test(m));
}

const status = { complete: true, covered: { after: 0, before: 1 }, settled_before: 0 };
const transport = (async (op: string, req: StatsRequest) => {
  if (op === 'fields') return { fields: [], services: 0, matched: 0, truncated: false, status };
  if (op === 'suggest') return { values: ['a'], truncated: false, status };
  if (op === 'record') return { gone: true };
  return {
    status,
    ...(req.timeline ? { timeline: { ...req.timeline, buckets: [{ start: req.query.after, end: req.query.after + 60, count: 3 }] } } : {}),
    ...(req.values ? { values: req.values.map(({ key }) => ({ key, countable: true, matches: 3, null: 0, values: [['x', 3]], truncated: false })) } : {}),
  };
}) as unknown as Transport;

function Env({ children }: { children: ReactNode }) {
  return (
    <PartsEnvProvider env={{ transport, cache: new SettledCache() }}>
      <StatsProvider>
        <FieldNamesProvider>{children}</FieldNamesProvider>
      </StatsProvider>
    </PartsEnvProvider>
  );
}

function EveryHook() {
  useAddressState();
  useAddress();
  useAddressParams('rec', 'anchor');
  useOwnParams('frame');
  useAnnouncement();
  useToasts();
  useConnection();
  useFieldNames(true);
  useFieldsDrawer();
  usePanelWidth('fields');
  useRegisteredShortcuts();
  useFrozenAt();
  useFailures();
  useMarks([], undefined);
  useLoadedRows();
  useLoadedCount();
  useCurrentRow();
  useHovered();
  useHoveredRow();
  useThemeChoice();
  useQuestionTotal();
  useReadQuestionTotal();
  useCountedValues('level');
  useSuggest(SUGGEST);
  useRecord('1.0.0');
  return null;
}

const SUGGEST = { op: 'suggest' as const, after: 0, before: 1, key: 'attributes.a', term: '', limit: 5 };

/** As the fields panel and the services view use them: a total in each opened field, and the main view switched. */
function Page() {
  const [frame] = useOwnParams('frame');
  return frame.main === 'services' ? <Services /> : <Logs />;
}
function Logs() {
  useStatsTimeline({ step: 60, origin: 0, by: 'level' });
  return (
    <>
      <OpenedField k="level" />
      <OpenedField k="attributes.a" />
    </>
  );
}
function OpenedField({ k }: { k: string }) {
  useStatsValues(k);
  useQuestionTotal();
  return null;
}
function Services() {
  useStatsTimeline({ step: 3600, origin: 0, by: 'resource.attributes.service.name' });
  useQuestionTotal();
  return null;
}

afterEach(() => {
  window.history.replaceState(null, '', '/');
  window.dispatchEvent(new PopStateEvent('popstate'));
});

let coordinator: StatsCoordinator | null = null;
function Refreshed() {
  const c = useStatsCoordinator();
  useEffect(() => {
    coordinator = c;
  }, [c]);
  useStatsTimeline({ step: 60, origin: 0 });
  useStatsValues('attributes.a');
  useStatsValues('level');
  return null;
}

describe('snapshots of the shared hooks', () => {
  it('the detector sees an uncached snapshot', async () => {
    function Bad() {
      useSyncExternalStore(
        () => () => {},
        () => ({}),
      );
      return null;
    }
    expect((await errorsOf(<Bad />)).length).toBeGreaterThan(0);
  });

  it('every hook returns a cached snapshot', async () => {
    window.history.replaceState(null, '', '/?v=1&range=1795761296-1796020497');
    window.dispatchEvent(new PopStateEvent('popstate'));
    expect(
      await errorsOf(
        <Env>
          <EveryHook />
        </Env>,
      ),
    ).toEqual([]);
  });

  it('switching logs and services, with opened fields and without, neither warns nor loops', async () => {
    for (const open of ['&open=level', '']) {
      window.history.replaceState(null, '', `/?v=1&range=1795761296-1796020497${open}`);
      window.dispatchEvent(new PopStateEvent('popstate'));
      const errors = await errorsOf(
        <Env>
          <Page />
        </Env>,
        async () => {
          for (const main of ['services', 'logs', 'services', 'logs'] as const) {
            await act(async () => addressStore().set('frame', { main }));
            await act(async () => new Promise((r) => setTimeout(r, 10)));
          }
        },
      );
      expect(errors).toEqual([]);
    }
  });

  it('a values section counted again over the slid window neither warns nor loops', async () => {
    window.history.replaceState(null, '', '/?v=1&range=1795761296-1796020497');
    window.dispatchEvent(new PopStateEvent('popstate'));
    const errors = await errorsOf(
      <Env>
        <Refreshed />
      </Env>,
      async () => {
        for (let i = 0; i < 3; i++) {
          await act(async () => coordinator!.refreshHead(1796020000 + i * 60, 1796020500 + i * 60, 259201));
          await act(async () => coordinator!.refreshValues('attributes.a'));
          await act(async () => new Promise((r) => setTimeout(r, 10)));
        }
      },
    );
    expect(errors).toEqual([]);
  });
});
