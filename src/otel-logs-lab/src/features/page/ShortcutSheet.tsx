// The shortcut sheet under `?` (design 3.10): every key of the page, grouped by where it acts.

import { useSyncExternalStore } from 'react';
import { Dialog, DialogContent } from '../../components/ui/Dialog';
import { clashes, FEATURE_SHORTCUTS, PAGE_SHORTCUTS, registered, SCOPE_WORDS, subscribeShortcuts, type Scope, type Shortcut } from './shortcuts';

const SCOPES: Scope[] = ['page', 'list', 'record', 'fields', 'query', 'text', 'chart', 'saved', 'menu', 'dialog'];

export function useAllShortcuts(): Shortcut[] {
  const extra = useSyncExternalStore(subscribeShortcuts, registered, registered);
  return [...PAGE_SHORTCUTS, ...FEATURE_SHORTCUTS, ...extra];
}

function Keys({ keys }: { keys: readonly string[] }) {
  return (
    <span className="flex flex-wrap gap-1">
      {keys.map((k) => (
        <kbd key={k} className="rounded border border-line bg-bg px-1 font-mono text-xs">
          {k}
        </kbd>
      ))}
    </span>
  );
}

export function ShortcutSheet({ open, onOpenChange }: { open: boolean; onOpenChange: (o: boolean) => void }) {
  const all = useAllShortcuts();
  const found = clashes(all);
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent title="Keyboard shortcuts">
        <div className="flex flex-col gap-3 text-sm" data-testid="shortcut-sheet">
          <p className="text-xs text-muted">Single keys act anywhere except while you type in a box. Tab and Shift+Tab move through every control.</p>
          {SCOPES.map((scope) => {
            const rows = all.filter((s) => s.scope === scope);
            if (rows.length === 0) return null;
            return (
              <section key={scope} aria-label={SCOPE_WORDS[scope]}>
                <h3 className="mb-1 text-xs font-semibold text-muted">{SCOPE_WORDS[scope]}</h3>
                <table className="w-full">
                  <tbody>
                    {rows.map((s, i) => (
                      <tr key={i} className="align-top">
                        <td className="w-40 py-0.5 pr-2">
                          <Keys keys={s.keys} />
                        </td>
                        <td className="py-0.5">{s.label}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </section>
            );
          })}
          {found.length > 0 ? (
            <p role="note" className="text-xs text-amber-800 dark:text-amber-300" data-testid="shortcut-clashes">
              Keys used twice: {found.map((c) => `${c.key} (${c.a.label}; ${c.b.label})`).join(', ')}.
            </p>
          ) : null}
        </div>
      </DialogContent>
    </Dialog>
  );
}
