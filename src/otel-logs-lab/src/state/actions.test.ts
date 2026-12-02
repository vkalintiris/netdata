// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { decodeAddress } from './address';
import {
  closeAroundView,
  closeListViewAddingCondition,
  goToTimeAsHistoryStep,
  onOpenConditionBuilder,
  openAroundView,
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
    // A record newer than the question's window (live slid past it): the link's range holds it.
    const late = decodeAddress(recordLink('r2', '1796020600000000000')).address;
    expect(late.range).toEqual({ kind: 'absolute', after: 1796020600 - 3600, before: 1796020600 + 3601 });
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
  it('logs of a service: a place kept from an earlier look at the logs is dropped', () => {
    at('?v=1&main=services&anchor=t:1700000000000000000');
    showServiceLogs('checkout');
    expect(address().main).toBe('logs');
    expect(address().anchor).toBeNull();
  });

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


describe('named actions, round 10', () => {
  it('goes to a time outside the range: the range and the place in one write, one history step', () => {
    at('?v=1&range=1000-2000');
    modes = [];
    goToTimeAsHistoryStep({ kind: 'absolute', after: 500, before: 2000 }, 't:600000000000');
    expect(modes).toEqual(['push']);
    expect(address()).toMatchObject({ range: { kind: 'absolute', after: 500, before: 2000 }, anchor: 't:600000000000' });
    expect(addressStore().get().window).toEqual({ after: 500, before: 2000 });
  });

  it('goes to a time under the same range: resolved again, the place replaces the step', () => {
    goToTimeAsHistoryStep({ kind: 'relative', seconds: 900 }, 't:1796020400000000000');
    expect(modes).toEqual(['replace']);
    expect(address().anchor).toBe('t:1796020400000000000');
  });

  it('opens the view around a record: lv and around in one step, opened by around', () => {
    at('?v=1&rec=r1');
    modes = [];
    openAroundView('k8s.pod.name', '17.0.1:x');
    expect(modes).toEqual(['push']);
    expect(address()).toMatchObject({ lv: 'around', around: 'k8s.pod.name:17.0.1:x', rec: 'r1' });
    expect(window.history.state).toEqual({ opener: 'around' });
  });

  it('opens the view around a record and closes the panel in the same step (narrow windows)', () => {
    at('?v=1&rec=r1');
    modes = [];
    openAroundView('service', 'r1', true);
    expect(modes).toEqual(['push']);
    expect(address()).toMatchObject({ lv: 'around', around: 'service:r1', rec: null });
  });

  it('closes the view around a record by going back when its step is on top, keeping what changed since', () => {
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    openAroundView('host.name', 'r2');
    closeAroundView();
    expect(back).toHaveBeenCalledTimes(1);
    expect(address()).toMatchObject({ lv: null, around: null });
  });

  it('closes a view over the list while adding a condition: one step', () => {
    at('?v=1&lv=similar&w=in,level,error');
    modes = [];
    const r = closeListViewAddingCondition({ key: 'body', op: 'contains', value: 'timeout' });
    expect(r).toEqual({ kind: 'where', where: [{ key: 'level', op: 'in', values: ['error'] }, { key: 'body', op: 'contains', value: 'timeout' }] });
    expect(modes).toEqual(['push']);
    expect(address()).toMatchObject({ lv: null, w: r.kind === 'where' ? r.where : [] });
  });

  it('combines with the page’s condition of the same slot, and writes nothing when it cannot', () => {
    at('?v=1&lv=similar&w=in,level,error,warn&w=contains,body,old');
    modes = [];
    expect(closeListViewAddingCondition({ key: 'level', op: 'in', values: ['warn', 'info'] })).toMatchObject({ kind: 'where' });
    expect(address().w[0]).toEqual({ key: 'level', op: 'in', values: ['warn'] });
    at('?v=1&lv=similar&w=contains,body,old');
    modes = [];
    expect(closeListViewAddingCondition({ key: 'body', op: 'contains', value: 'new' })).toMatchObject({ kind: 'clash', family: 'contains' });
    expect(closeListViewAddingCondition({ key: 'level', op: 'in', values: ['warn'] })).toMatchObject({ kind: 'where' });
    at('?v=1&lv=similar&w=in,level,error');
    modes = [];
    expect(closeListViewAddingCondition({ key: 'level', op: 'in', values: ['warn'] })).toEqual({ kind: 'nothing', key: 'level' });
    expect(modes).toEqual([]);
    expect(address().lv).toBe('similar');
  });

  it('replaces the page’s condition of the slot when asked to', () => {
    at('?v=1&lv=similar&w=contains,body,old');
    modes = [];
    closeListViewAddingCondition({ key: 'body', op: 'contains', value: 'new' }, 'replace');
    expect(modes).toEqual(['push']);
    expect(address()).toMatchObject({ lv: null, w: [{ key: 'body', op: 'contains', value: 'new' }] });
  });
});

describe('a change of the search ends the views over the list (Q-D36)', () => {
  const AROUND = '?v=1&range=15m&lv=around&around=service:r1&rec=r1&w=in,level,error&fakenow=1796020496789';
  const SIMILAR = '?v=1&range=15m&lv=similar&w=in,level,error&fakenow=1796020496789';
  const ended = { lv: null, around: null };
  const changes: Record<string, () => void> = {
    'a condition added': () => addressStore().set('query', { w: [...address().w, { key: 'body', op: 'contains', value: 'x' }] }),
    'a condition removed': () => addressStore().set('query', { w: [] }),
    'the free text': () => addressStore().set('query', { q: 'timeout' }),
    'where the free text looks': () => addressStore().set('query', { qs: 'all' }),
    'how the free text matches': () => addressStore().set('query', { qm: 'equals' }),
    'the range': () => setRangeAsHistoryStep({ kind: 'relative', seconds: 3600 }),
    'the order': () => addressStore().set('list', { order: 'oldest' }),
    'logs of a service': () => showServiceLogs('checkout'),
  };
  for (const [name, change] of Object.entries(changes)) {
    it(`around, then ${name}`, () => {
      at(AROUND);
      change();
      expect(address()).toMatchObject(ended);
    });
    it(`similar lines, then ${name}`, () => {
      at(SIMILAR);
      change();
      expect(address()).toMatchObject(ended);
    });
  }

  it('logs of a service that changes no condition still ends the view', () => {
    at('?v=1&range=15m&lv=around&around=service:r1&w=in,resource.attributes.service.name,checkout&fakenow=1796020496789');
    showServiceLogs('checkout');
    expect(address()).toMatchObject(ended);
  });

  it('opening or closing a record, the chart, the zone and live leave the view', () => {
    at(AROUND);
    addressStore().set('record', { rec: 'r2' });
    addressStore().set('record', { rec: null });
    addressStore().set('chart', { by: 'resource.attributes.service.name' });
    addressStore().set('time', { zone: 'utc' });
    addressStore().set('live', { paused: true });
    expect(address()).toMatchObject({ lv: 'around', around: 'service:r1' });
  });

  it('a relative range resolved again leaves the view', () => {
    at(SIMILAR);
    addressStore().refresh();
    expect(address().lv).toBe('similar');
  });

  it('a search that opens a view keeps it (a saved search with its view)', () => {
    at('?v=1&range=15m&fakenow=1796020496789');
    openAddressAsHistoryStep({ ...decodeAddress('?v=1&lv=similar&q=timeout').address, fakenow: '1796020496789' });
    expect(address()).toMatchObject({ lv: 'similar', q: 'timeout' });
  });
});
