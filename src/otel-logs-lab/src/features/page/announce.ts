// A polite live region for the whole page (design 3.10): any feature may announce through it, and it never
// moves the focus. The page's region renders it; a message sent before it is mounted waits for it. The same
// text twice is announced twice: the region is emptied first.

type Listener = (text: string, seq: number) => void;

let listener: Listener | null = null;
let pending: string | null = null;
let seq = 0;

export function announce(text: string): void {
  seq += 1;
  if (listener) listener(text, seq);
  else pending = text;
}

/** The live region subscribes; only one is active. */
export function onAnnounce(l: Listener): () => void {
  listener = l;
  if (pending !== null) {
    const t = pending;
    pending = null;
    l(t, seq);
  }
  return () => {
    if (listener === l) listener = null;
  };
}
