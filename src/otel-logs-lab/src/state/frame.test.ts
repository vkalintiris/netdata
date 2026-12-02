// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { setThemeChoice } from '../app/theme';
import { focusRegion, openFieldsDrawer, toggleFieldsDrawer } from './frame';

describe('the frame, operated from outside', () => {
  it('moves the focus to a region that is on the page', () => {
    document.body.innerHTML = '<div data-region="list" tabindex="-1"></div>';
    expect(focusRegion('list')).toBe(true);
    expect(document.activeElement?.getAttribute('data-region')).toBe('list');
    expect(focusRegion('record')).toBe(false);
  });

  it('toggles the drawer and forgets a theme choice', () => {
    openFieldsDrawer(false);
    toggleFieldsDrawer();
    toggleFieldsDrawer();
    setThemeChoice('dark');
    expect(localStorage.getItem('otel-logs-lab.theme')).toBe('dark');
    setThemeChoice('system');
    expect(localStorage.getItem('otel-logs-lab.theme')).toBeNull();
  });
});

describe('panel widths', () => {
  it('keeps a width within bounds and in this browser', async () => {
    const { PANEL_BOUNDS, panelWidth, setPanelWidth } = await import('./frame');
    // The fields panel opens 280 px wide: real field names do not fit its 200 px minimum.
    expect(panelWidth('fields')).toBe(280);
    setPanelWidth('fields', 10_000);
    expect(panelWidth('fields')).toBe(PANEL_BOUNDS.fields.max);
    setPanelWidth('record', 1);
    expect(panelWidth('record')).toBe(PANEL_BOUNDS.record.min);
    expect(localStorage.getItem('otel-logs-lab.width.fields')).toBe(String(PANEL_BOUNDS.fields.max));
  });
});
