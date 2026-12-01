// The React face of `parts.ts`: one runner per component, re-asked when the question's key changes.

import { createContext, createElement, useContext, useEffect, useEffectEvent, useMemo, useState, useSyncExternalStore, type ReactNode } from 'react';
import { httpTransport, type Transport } from './client';
import { PartsRunner, SettledCache, questionKey, type Clock, type PartOp, type PartSpec, type PartsSnapshot } from './parts';
import type { Requests } from './wire';

export interface PartsEnv {
  transport: Transport;
  cache: SettledCache;
  clock?: Clock;
}

const defaultEnv: PartsEnv = { transport: httpTransport, cache: new SettledCache() };

const PartsEnvContext = createContext<PartsEnv>(defaultEnv);

/** Overrides the transport or cache below it (tests, or a page that wants its own cache). */
export function PartsEnvProvider({ env, children }: { env: Partial<PartsEnv>; children: ReactNode }) {
  const parent = useContext(PartsEnvContext);
  const value = useMemo(() => ({ ...parent, ...env }), [parent, env]);
  return createElement(PartsEnvContext.Provider, { value }, children);
}

/** The page's transport, cache and clock (the stats coordinator builds its runners with them). */
export function usePartsEnv(): PartsEnv {
  return useContext(PartsEnvContext);
}

/** The transport of the page, for single calls (`record`) that do not go through a runner. */
export function useTransport(): Transport {
  return useContext(PartsEnvContext).transport;
}

function pendingSnapshot<Acc>(raw: PartsSnapshot<Acc>, key: string | null): PartsSnapshot<Acc> {
  return {
    ...raw,
    key,
    state: key === null ? { kind: 'idle' } : { kind: 'loading' },
    data: null,
    window: null,
    covered: null,
    coveredFraction: 0,
    remaining: null,
    estimateMs: null,
    usedMs: 0,
    parts: 0,
    cachedParts: 0,
    issues: [],
    searched: [],
    settledBefore: null,
    hasMore: false,
  };
}

export interface PartsView<Acc> extends PartsSnapshot<Acc> {
  stop(): void;
  continue(): void;
  retry(): void;
  /** Rows: load `n` more (a page by default). */
  more(n?: number): void;
}

/**
 * Asks `request` and returns what has arrived so far. `null` asks nothing. A request with the same key
 * as the current one keeps the current answer; any other aborts it.
 */
export function useParts<O extends PartOp, Acc>(
  spec: PartSpec<O, Acc>,
  request: Requests[O] | null,
  options: { target?: number } = {},
): PartsView<Acc> {
  const env = useContext(PartsEnvContext);
  const [runner] = useState(
    () => new PartsRunner(spec, { transport: env.transport, cache: env.cache, ...(env.clock ? { clock: env.clock } : {}) }),
  );
  const key = request ? questionKey(spec.op, request) : null;
  const target = options.target;
  // Runs with the latest request, but only when the question's key changes.
  const askCurrent = useEffectEvent(() => {
    if (request) runner.ask(request, target === undefined ? {} : { target });
    else runner.clear();
  });

  useEffect(() => {
    askCurrent();
  }, [runner, key]);

  // Clears rather than ends the runner, so that a remount (React's strict mode) can ask again.
  useEffect(() => () => runner.dispose(), [runner]);

  const raw = useSyncExternalStore(runner.subscribe, runner.getSnapshot, runner.getSnapshot);
  // Between a change of question and the effect that asks it, the runner still holds the old one.
  const snap = raw.key === key ? raw : pendingSnapshot(raw, key);
  return useMemo(
    () => ({
      ...snap,
      stop: () => runner.stop(),
      continue: () => runner.continue(),
      retry: () => runner.retry(),
      more: (n?: number) => runner.more(n),
    }),
    [snap, runner],
  );
}
