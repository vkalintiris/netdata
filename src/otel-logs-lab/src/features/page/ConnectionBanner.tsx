// One line for the page when the agent cannot be reached or its answers are not understood (design 3.9).
// Each part still shows its own state; this says what concerns them all, once, with a retry of everything.
//
// What the shared store keeps (`useConnection`) is shown with two rules of the page, so that a line never
// outlives its cause (usability pass 1, finding 9):
// - an answer that was not JSON is shown only while some part of the page still fails: once the parts
//   answer, it was a passing fault, whatever operation it hit;
// - "Retry everything" hides every trouble seen before it; a retry that fails again shows it again.

import { useState } from 'react';
import { isTransient, statusOf, type ApiFailure } from '../../api/client';
import { Info } from '../../components/Info';
import { formatSeconds, zoneLabel } from '../../lib/time';
import { retryAll, useConnection, type ConnectionState, type Trouble } from '../../state/connection';
import { useFailures } from '../../state/outcome';
import { useAddress } from '../../state/store';

const btn = 'rounded border border-current px-1.5 py-0.5';

/** One sentence per trouble, written for the person reading the page. */
export function troubleWords(f: ApiFailure): { title: string; hint: string } {
  switch (f.kind) {
    case 'unreachable':
      return { title: 'The agent cannot be reached.', hint: 'Check that the Netdata Agent is running and that this page can reach it.' };
    case 'unauthorized':
      // The agent answers 412 alike without a token and with one it does not accept: the dev server says which.
      if (f.token === 'missing') return { title: 'The agent asks for a token, and this page has none.', hint: 'Give the page a token for this agent.' };
      if (f.token === 'sent')
        return { title: 'The agent did not accept the token of this page.', hint: 'A token lasts a few hours: it may have expired, or it may be for another agent. Give the page a new token.' };
      return { title: 'The agent asks you to sign in.', hint: 'Sign in to Netdata Cloud, or open the page through an agent that lets you in.' };
    case 'timeout':
      return { title: 'The agent timed out waiting for the plugin.', hint: 'The plugin may be overloaded or stopped.' };
    case 'http':
      return { title: 'The agent answered with an error.', hint: 'The agent may be restarting.' };
    case 'not_json':
      return { title: 'The agent answered with something that is not JSON.', hint: 'Something between the page and the agent may be answering instead of it.' };
    case 'drift':
      return { title: 'Some answers are not in the form this page expects.', hint: 'The plugin and the page may be of different versions; the page uses what it can read.' };
    case 'rejected':
    case 'aborted':
      return { title: 'The request failed.', hint: '' };
  }
}

/** The troubles to show now, by the rules above. */
export function shownTroubles(state: ConnectionState, partsFailing: boolean, retriedAt: number): (Trouble & { severe: boolean })[] {
  const out: (Trouble & { severe: boolean })[] = [];
  if (state.reach && state.reach.last > retriedAt) out.push({ ...state.reach, severe: true });
  // A broken connection explains failed parts better than answers seen before it.
  if (out.length > 0) return out;
  for (const u of state.understanding) {
    if (u.last <= retriedAt) continue;
    if (u.failure.kind === 'not_json' && !partsFailing) continue;
    // One sentence per kind, whatever the number of operations it hit.
    const i = out.findIndex((o) => o.failure.kind === u.failure.kind);
    if (i < 0) {
      out.push({ failure: u.failure, since: u.since, last: u.last, calls: u.calls, severe: u.failure.kind === 'not_json' });
      continue;
    }
    const o = out[i]!;
    const failure =
      o.failure.kind === 'drift' && u.failure.kind === 'drift'
        ? { kind: 'drift' as const, problems: [...new Set([...o.failure.problems, ...u.failure.problems])] }
        : o.failure;
    out[i] = { ...o, failure, since: Math.min(o.since, u.since), last: Math.max(o.last, u.last), calls: o.calls + u.calls };
  }
  return out;
}

function since(t: Trouble, zone: 'local' | 'utc'): string {
  const calls = t.calls === 1 ? 'one request' : `${t.calls.toLocaleString('en-US')} requests`;
  return `Since ${formatSeconds(Math.floor(t.since / 1000), zone)} ${zoneLabel(zone, t.since)}, ${calls}.`;
}

export function ConnectionBanner() {
  const state = useConnection();
  const failing = useFailures().length > 0;
  const [retriedAt, setRetriedAt] = useState(0);
  const { zone } = useAddress();
  const troubles = shownTroubles(state, failing, retriedAt);
  if (troubles.length === 0) return null;
  const severe = troubles.some((t) => t.severe);
  return (
    <div
      role={severe ? 'alert' : 'status'}
      className={`flex flex-wrap items-center gap-x-3 gap-y-1 border-b px-3 py-1.5 text-xs ${
        severe
          ? 'border-red-600 bg-red-50 text-red-900 dark:bg-red-950 dark:text-red-100'
          : 'border-amber-400 bg-amber-50 text-amber-900 dark:bg-amber-950 dark:text-amber-100'
      }`}
      data-testid="connection"
      data-kind={troubles[0]!.failure.kind}
    >
      {troubles.map((t, i) => {
        const w = troubleWords(t.failure);
        return (
          <span key={i} className="inline-flex flex-wrap items-center gap-1">
            <strong>{w.title}</strong> {w.hint} {since(t, zone)}
            {statusOf(t.failure) !== null ? <Info label="The agent's answer">{`HTTP status ${statusOf(t.failure)}`}</Info> : null}
            {t.failure.kind === 'drift' ? (
              <Info label="What differs">
                <ul className="list-disc pl-4 font-mono" data-testid="drift-problems">
                  {t.failure.problems.slice(0, 8).map((p) => (
                    <li key={p}>{p}</li>
                  ))}
                </ul>
              </Info>
            ) : null}
          </span>
        );
      })}
      {/* A refused token or the plugin's own error is not asked again by itself (L3a). */}
      {severe && troubles.some((t) => isTransient(t.failure)) ? <span>Each part tries again by itself a few times.</span> : null}
      <button
        type="button"
        className={btn}
        onClick={() => {
          setRetriedAt(Date.now());
          retryAll();
        }}
        data-testid="connection-retry"
      >
        Retry everything
      </button>
    </div>
  );
}
