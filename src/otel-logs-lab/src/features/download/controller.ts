// The one download of the page, outside React: it keeps running when its dialog closes, and the bar's
// button shows its progress. Created on first use, so that importing this module does nothing.

import { useSyncExternalStore } from 'react';
import type { Transport } from '../../api/client';
import { emptyProgress, runDownload, type DownloadSpec, type End, type Progress } from './run';
import { CEILINGS, type Sink } from './sinks';

export type DownloadState =
  | { kind: 'idle' }
  | { kind: 'running'; spec: DownloadSpec; sink: Pick<Sink, 'kind' | 'name'>; progress: Progress }
  | { kind: 'ended'; spec: DownloadSpec; sink: Pick<Sink, 'kind' | 'name'>; progress: Progress; end: End };

const IDLE: DownloadState = { kind: 'idle' };

export class DownloadController {
  private state: DownloadState = IDLE;
  private listeners = new Set<() => void>();
  private ctrl: AbortController | null = null;

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  get = (): DownloadState => this.state;

  /** Starts a download into `sink`; one at a time. Resolves when it ends. */
  async start(spec: DownloadSpec, sink: Sink, transport: Transport): Promise<void> {
    if (this.state.kind === 'running') throw new Error('a download is already running');
    const ctrl = new AbortController();
    this.ctrl = ctrl;
    const info = { kind: sink.kind, name: sink.name };
    this.set({ kind: 'running', spec, sink: info, progress: emptyProgress() });
    const { end, progress } = await runDownload(spec, {
      transport,
      sink,
      ceiling: CEILINGS[sink.kind],
      signal: ctrl.signal,
      onProgress: (progress) => {
        if (this.ctrl === ctrl) this.set({ kind: 'running', spec, sink: info, progress });
      },
    });
    if (this.ctrl === ctrl) this.ctrl = null;
    this.set({ kind: 'ended', spec, sink: info, progress, end });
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
