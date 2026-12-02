// The one download of the page, outside React: it keeps running when its dialog closes, and the bar's
// button shows its progress. It can be paused between pages and resumed; the end is said in a toast, since
// the dialog may be closed. Created on first use, so that importing this module does nothing.

import { useSyncExternalStore } from 'react';
import type { Transport } from '../../api/client';
import { notify } from '../../state/announce';
import { emptyProgress, runDownload, type DownloadSpec, type End, type Progress } from './run';
import { CEILINGS, type Sink } from './sinks';
import { endNotice } from './words';

export type DownloadState =
  | { kind: 'idle' }
  | { kind: 'running'; spec: DownloadSpec; sink: Pick<Sink, 'kind' | 'name'>; progress: Progress; paused: boolean }
  | { kind: 'ended'; spec: DownloadSpec; sink: Pick<Sink, 'kind' | 'name'>; progress: Progress; end: End };

const IDLE: DownloadState = { kind: 'idle' };

export class DownloadController {
  private state: DownloadState = IDLE;
  private listeners = new Set<() => void>();
  private ctrl: AbortController | null = null;
  private held: { promise: Promise<void>; release: () => void } | null = null;
  private last: DownloadSpec['format'] | null = null;

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  get = (): DownloadState => this.state;

  /** The format of the last download started, for the next setup; `null` before the first. */
  lastFormat(): DownloadSpec['format'] | null {
    return this.last;
  }

  /** Starts a download into `sink`; one at a time. Resolves when it ends. */
  async start(spec: DownloadSpec, sink: Sink, transport: Transport): Promise<void> {
    if (this.state.kind === 'running') throw new Error('a download is already running');
    const ctrl = new AbortController();
    this.ctrl = ctrl;
    this.last = spec.format;
    const info = { kind: sink.kind, name: sink.name };
    this.set({ kind: 'running', spec, sink: info, progress: emptyProgress(), paused: false });
    let seen = emptyProgress();
    let end: End;
    let progress: Progress;
    try {
      ({ end, progress } = await runDownload(spec, {
        transport,
        sink,
        ceiling: CEILINGS[sink.kind],
        signal: ctrl.signal,
        gate: () => this.held?.promise ?? Promise.resolve(),
        onProgress: (p) => {
          seen = p;
          if (this.ctrl === ctrl) this.set({ kind: 'running', spec, sink: info, progress: p, paused: this.held !== null });
        },
      }));
    } catch (e) {
      // The run ends every expected case itself; a throw is a defect, and must not leave a download that
      // runs for ever with its file open.
      await sink.close().catch(() => {});
      end = { kind: 'failed', message: e instanceof Error ? e.message : String(e) };
      progress = { ...seen, waiting: null };
    }
    if (this.ctrl === ctrl) this.ctrl = null;
    this.held = null;
    this.set({ kind: 'ended', spec, sink: info, progress, end });
    notify(endNotice(end, progress));
  }

  /** Holds the walk before its next page; the page being fetched is still written. */
  pause(): void {
    if (this.state.kind !== 'running' || this.held) return;
    let release = () => {};
    const promise = new Promise<void>((r) => (release = r));
    this.held = { promise, release };
    this.set({ ...this.state, paused: true });
  }

  resume(): void {
    if (!this.held) return;
    this.held.release();
    this.held = null;
    if (this.state.kind === 'running') this.set({ ...this.state, paused: false });
  }

  /** Stops the walk; what was written stays, and the end says the file is partial. */
  stop(): void {
    this.ctrl?.abort();
  }

  /** Forgets an ended download, for a new one. */
  reset(): void {
    if (this.state.kind === 'ended') this.set(IDLE);
  }

  private set(s: DownloadState): void {
    this.state = s;
    for (const l of [...this.listeners]) l();
  }
}

let controller: DownloadController | null = null;

export function downloadController(): DownloadController {
  controller ??= new DownloadController();
  return controller;
}

export function useDownload(c: DownloadController = downloadController()): DownloadState {
  return useSyncExternalStore(c.subscribe, c.get, c.get);
}

// Which dialog is open. The button lives in the `tools` area, which on narrow windows is a menu that unmounts
// when it closes; the dialog lives in the `notice` slot, which is always there.
let dialogOpen = false;
const dialogListeners = new Set<() => void>();

export function openDownloadDialog(open: boolean): void {
  if (open === dialogOpen) return;
  dialogOpen = open;
  for (const l of [...dialogListeners]) l();
}

const subscribeDialog = (l: () => void) => {
  dialogListeners.add(l);
  return () => {
    dialogListeners.delete(l);
  };
};
const getDialog = () => dialogOpen;

export function useDownloadDialog(): boolean {
  return useSyncExternalStore(subscribeDialog, getDialog, getDialog);
}
