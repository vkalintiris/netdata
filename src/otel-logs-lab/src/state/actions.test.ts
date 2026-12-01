// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { decodeAddress } from './address';
import {
  onOpenConditionBuilder,
  openAddressAsHistoryStep,
  openConditionBuilder,
  openListAt,
  openListView,
  recordLink,
  setRangeAsHistoryStep,
  showServiceLogs,
  showTraceLogs,
  showView,
  widenRangeAsHistoryStep,
  zoomAsHistoryStep,
} from './actions';
import { addressStore } from './store';

function at(search: string) {
  window.history.replaceState(null, '', `/${search}`);
  window.dispatchEvent(new PopStateEvent('popstate'));
}

let modes: string[] = [];
beforeEach(() => {
  at('?v=1&q=old&range=15m&fakenow=1796020496789');
  modes = [];
  vi.spyOn(window.history, 'pushState').mockImplementation(function (this: History, ...a: Parameters<History['pushState']>) {
    modes.push('push');
    History.prototype.replaceState.apply(this, a);
  });
  vi.spyOn(window.history, 'replaceState').mockImplementation(function (this: History, ...a: Parameters<History['replaceState']>) {
    modes.push('replace');
    History.prototype.replaceState.apply(this, a);
  });
});
afterEach(() => vi.restoreAllMocks());

const address = () => addressStore().get().address;

describe('named actions', () => {
  it('logs of a trace: conditions, text and range in one history step', () => {
    showTraceLogs('abc123', '1796020000500000000');
    expect(modes).toEqual(['push']);
    expect(address()).toMatchObject({
      w: [{ key: 'trace_id', op: 'in', values: ['abc123'] }],
      q: '',
      range: { kind: 'absolute', after: 1796020000 - 3600, before: 1796020000 + 3601 },
    });
  });

  it('opens the list at an anchor, replacing the step', () => {
    openListAt('t:1796020000500000000');
    expect(modes).toEqual(['replace']);
    expect(address().anchor).toBe('t:1796020000500000000');
  });

  it("zooms to a range as a history step", () => {
    zoomAsHistoryStep(100, 200);
    expect(modes).toEqual(['push']);
    expect(addressStore().get().window).toEqual({ after: 100, before: 200 });
  });

  it('links to a record with its time as the list anchor and an absolute range', () => {
    const link = decodeAddress(recordLink('r1', '1796020000500000000')).address;
    expect(link).toMatchObject({ rec: 'r1', anchor: 't:1796020000500000000', q: 'old' });
    expect(link.range.kind).toBe('absolute');
    expect(modes).toEqual([]);
  });

  it('the page clock follows fakenow', () => {
    expect(addressStore().now()).toBe(1796020496789);
  });

  it('asks the query bar to open its builder, keeping a request made before it listens', () => {
    openConditionBuilder('attributes.a');
    const seen: string[] = [];
    const off = onOpenConditionBuilder((k) => seen.push(k));
    openConditionBuilder('attributes.b');
    off();
    expect(seen).toEqual(['attributes.a', 'attributes.b']);
  });
});

describe('named actions, round 4', () => {
  it('logs of a service: the logs view and the service condition in one history step', () => {
    at('?v=1&main=services&w=in,level,error');
    modes = [];
    showServiceLogs(null);
    expect(modes).toEqual(['push']);
    expect(address().main).toBe('logs');
    expect(address().w).toEqual([
      { key: 'level', op: 'in', values: ['error'] },
      { key: 'resource.attributes.service.name', op: 'in', values: [null] },
    ]);
  });

  it('opens a saved address as one step and leaves the lab switches alone', () => {
    const saved = { ...decodeAddress('?v=1&q=saved&range=2h&by=service&fake=small').address };
    openAddressAsHistoryStep(saved);
    expect(modes).toEqual(['push']);
    expect(address()).toMatchObject({ q: 'saved', range: { kind: 'relative', seconds: 7200 }, by: 'service', fake: 'default' });
  });

  it('sets and widens the range as history steps', () => {
    setRangeAsHistoryStep({ kind: 'absolute', after: 100, before: 200 });
    widenRangeAsHistoryStep(1000);
    expect(modes).toEqual(['push', 'push']);
    expect(address().range).toEqual({ kind: 'absolute', after: -800, before: 200 });
    setRangeAsHistoryStep({ kind: 'relative', seconds: 60 });
    widenRangeAsHistoryStep(3600);
    expect(address().range).toEqual({ kind: 'relative', seconds: 3600 });
  });

  it('switches the view (replacing the step) and opens a view over the list (a step of its own)', () => {
    showView('services');
    openListView('similar');
    expect(modes).toEqual(['replace', 'push']);
    expect(address()).toMatchObject({ main: 'services', lv: 'similar' });
    openListView(null);
    expect(address().lv).toBeNull();
  });

  it('keeps the notice about an unreadable address until it is dismissed', () => {
    at('?v=1&range=nonsense');
    expect(addressStore().get().problems.length).toBe(1);
    openListAt('t:1');
    expect(addressStore().get().problems.length).toBe(1);
    addressStore().dismissProblems();
    expect(addressStore().get().problems).toEqual([]);
  });
});

