// Where the download's bytes go. Where the browser has the File System Access API, to a file the user picks,
// page by page as they arrive; elsewhere, into memory, saved as one file when the download ends. The two
// ways have different ceilings, and the dialog says which one it uses.

export interface Sink {
  kind: 'disk' | 'memory';
  name: string;
  write(bytes: Uint8Array): Promise<void>;
  /** Ends the file: on disk it keeps what was written; in memory it saves what was collected. */
  close(): Promise<void>;
}

export interface Ceiling {
  rows: number;
  bytes: number;
}

export const CEILINGS: Record<Sink['kind'], Ceiling> = {
  disk: { rows: 1_000_000, bytes: 1_000_000_000 },
  memory: { rows: 100_000, bytes: 100_000_000 },
};

// The File System Access API is not in TypeScript's DOM types: the part used here.
interface WritableFile {
  write(data: Uint8Array): Promise<void>;
  close(): Promise<void>;
}
interface FileHandle {
  name: string;
  createWritable(): Promise<WritableFile>;
}
type SaveFilePicker = (options: { suggestedName: string; types: { description: string; accept: Record<string, string[]> }[] }) => Promise<FileHandle>;

function picker(): SaveFilePicker | null {
  const p = (globalThis as { showSaveFilePicker?: unknown }).showSaveFilePicker;
  return typeof p === 'function' ? (p as SaveFilePicker) : null;
}

export function canWriteToDisk(): boolean {
  return picker() !== null;
}

/**
 * Asks the user for a file, from a click (the browser requires one); `null` when the user cancels.
 * `pick` is for tests.
 */
export async function pickDiskSink(name: string, mime: string, extension: string, pick: SaveFilePicker | null = picker()): Promise<Sink | null> {
  if (!pick) throw new Error('This browser cannot write a file as rows arrive.');
  let handle: FileHandle;
  try {
    handle = await pick({ suggestedName: name, types: [{ description: extension.toUpperCase(), accept: { [mime]: [`.${extension}`] } }] });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') return null;
    throw e;
  }
  const file = await handle.createWritable();
  return { kind: 'disk', name: handle.name, write: (b) => file.write(b), close: () => file.close() };
}

/** Saves a finished file through a temporary link; tests pass their own. */
export type Saver = (name: string, blob: Blob) => void;

export const saveBlob: Saver = (name, blob) => {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  a.click();
  // The browser has started reading the blob by the next task; the URL is not needed after.
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
};

export function memorySink(name: string, mime: string, save: Saver = saveBlob): Sink {
  const chunks: Uint8Array[] = [];
  return {
    kind: 'memory',
    name,
    write: async (b) => {
      chunks.push(b);
    },
    close: async () => {
      // Nothing collected (a failure before the first page): no empty file.
      if (chunks.length === 0) return;
      save(name, new Blob(chunks as BlobPart[], { type: mime }));
      chunks.length = 0;
    },
  };
}
