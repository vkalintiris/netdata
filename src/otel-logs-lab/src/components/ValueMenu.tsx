// The one menu of every value shown anywhere (design 3.2): include, exclude, only this, copy; and for a
// field: pin, show as column, open its values. "No value" (`null`) is a value like the others.
// It edits conditions through the query model, and writes `pin`/`open` and `cols` on behalf of the
// fields panel and the list, which own them.

import type { ReactNode } from 'react';
import { LEVELS } from '../api/wire';
import { shortName } from '../lib/fieldpath';
import { useQueryModel } from '../state/query';
import { useOwnParams } from '../state/store';
import { usePinToggle } from '../state/pins';
import { Menu, MenuContent, MenuItem, MenuLabel, MenuSeparator, MenuTrigger } from './ui/Menu';

/** Opening the menu from outside: controlled, and at a point instead of at a trigger. */
export interface MenuOpening {
  /** Controlled opening; leave both out for a menu that opens from its trigger. */
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  /**
   * Opens at a point of the viewport (a right-click, a keyboard command on a row): the menu is placed at an
   * invisible trigger there, and `children` are not needed.
   */
  at?: { x: number; y: number };
  /**
   * Called when the menu closes, before the focus returns to its trigger; `event.preventDefault()` keeps the
   * focus where the caller puts it (a menu opened at a point has no trigger to return to).
   */
  onCloseAutoFocus?: (event: Event) => void;
}

export function ValueMenu(
  props: {
    fieldKey: string;
    /** `undefined` when the menu is about the field alone (a field name in the panel). */
    value?: string | null;
    children?: ReactNode;
    fieldActions?: boolean;
    /**
     * `copy`: only "Copy", for values that are not query keys (times, flags). `fieldKey` is then only the
     * menu's label.
     */
    actions?: 'all' | 'copy';
  } & MenuOpening,
) {
  if (props.actions === 'copy') return <CopyMenu {...props} label={props.fieldKey} value={props.value ?? null} />;
  return <FullMenu {...props} />;
}

/** The trigger: the caller's element, or an invisible point at `at`. */
function Trigger({ children, at }: { children?: ReactNode; at?: { x: number; y: number } }) {
  if (at)
    return (
      <MenuTrigger asChild>
        <span aria-hidden style={{ position: 'fixed', left: at.x, top: at.y, width: 1, height: 1, pointerEvents: 'none' }} />
      </MenuTrigger>
    );
  return <MenuTrigger asChild>{children}</MenuTrigger>;
}

/** The copy-only form: no query model, no address. */
function CopyMenu({ label, value, children, open, onOpenChange, at, onCloseAutoFocus }: { label: string; value: string | null; children?: ReactNode } & MenuOpening) {
  return (
    <Menu open={open} onOpenChange={onOpenChange}>
      <Trigger at={at}>{children}</Trigger>
      <MenuContent label={`Actions for ${label}`} onCloseAutoFocus={onCloseAutoFocus}>
        <MenuLabel>
          {label}
          {value !== null ? ` = ${value}` : ''}
        </MenuLabel>
        <MenuItem disabled={value === null} onSelect={() => void navigator.clipboard?.writeText(value ?? '')}>
          Copy
        </MenuItem>
      </MenuContent>
    </Menu>
  );
}

function FullMenu({
  fieldKey,
  value,
  children,
  fieldActions = true,
  open,
  onOpenChange,
  at,
  onCloseAutoFocus,
}: {
  fieldKey: string;
  value?: string | null;
  children?: ReactNode;
  fieldActions?: boolean;
} & MenuOpening) {
  const model = useQueryModel();
  const [fields, setFields] = useOwnParams('fields');
  const [list, setList] = useOwnParams('list');
  // The panel's rule: pinning while the defaults stand keeps only the defaults the range has.
  const togglePin = usePinToggle();
  const hasValue = value !== undefined;
  const shown = value === null ? 'no value' : value;
  const toggle = (xs: string[], x: string) => (xs.includes(x) ? xs.filter((y) => y !== x) : [...xs, x]);
  return (
    <Menu open={open} onOpenChange={onOpenChange}>
      <Trigger at={at}>{children}</Trigger>
      <MenuContent label={`Actions for ${shortName(fieldKey)}`} onCloseAutoFocus={onCloseAutoFocus}>
        <MenuLabel>
          {shortName(fieldKey)}
          {hasValue ? ` = ${shown}` : ''}
        </MenuLabel>
        {hasValue ? (
          <>
            <MenuItem onSelect={() => model.include(fieldKey, value)}>Include</MenuItem>
            <MenuItem onSelect={() => model.exclude(fieldKey, value)}>Exclude</MenuItem>
            <MenuItem onSelect={() => model.onlyThis(fieldKey, value)}>Only this</MenuItem>
            {fieldKey === 'level' && value !== null && value !== undefined && (LEVELS as readonly string[]).includes(value) && value !== 'fatal' ? (
              <MenuItem onSelect={() => model.atLeastLevel(value)}>This level and above</MenuItem>
            ) : null}
            <MenuItem disabled={value === null} onSelect={() => void navigator.clipboard?.writeText(value ?? '')}>
              Copy value
            </MenuItem>
          </>
        ) : (
          <MenuItem onSelect={() => void navigator.clipboard?.writeText(fieldKey)}>Copy name</MenuItem>
        )}
        {fieldActions ? (
          <>
            <MenuSeparator />
            <MenuItem onSelect={() => togglePin(fieldKey)}>
              {fields.pin.includes(fieldKey) ? 'Unpin' : 'Pin'}
            </MenuItem>
            <MenuItem onSelect={() => setList({ cols: toggle(list.cols, fieldKey) })}>
              {list.cols.includes(fieldKey) ? 'Remove column' : 'Show as column'}
            </MenuItem>
            <MenuItem onSelect={() => setFields({ open: toggle(fields.open, fieldKey) })}>
              {fields.open.includes(fieldKey) ? 'Close its values' : 'Open its values'}
            </MenuItem>
          </>
        ) : null}
      </MenuContent>
    </Menu>
  );
}
