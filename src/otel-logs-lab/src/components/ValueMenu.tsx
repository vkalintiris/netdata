// The one menu of every value shown anywhere (design 3.2): include, exclude, only this, copy; and for a
// field: pin, show as column, open its values. "No value" (`null`) is a value like the others.
// It edits conditions through the query model, and writes `pin`/`open` and `cols` on behalf of the
// fields panel and the list, which own them.

import { useRef, type ReactNode, type RefObject } from 'react';
import { LEVELS } from '../api/wire';
import { shortName } from '../lib/fieldpath';
import { useQueryModel } from '../state/query';
import { useOwnParams } from '../state/store';
import { usePinToggle } from '../state/pins';
import { Menu, MenuContent, MenuItem, MenuLabel, MenuSeparator, MenuTrigger } from './ui/Menu';

/** About this many characters of a value show in the menu's label; the actions use the value whole. */
export const LABEL_MAX = 200;

/** The value as the label shows it: its first `LABEL_MAX` characters and "…" when longer (a pair of UTF-16 halves kept whole). */
export function labelOf(value: string): string {
  if (value.length <= LABEL_MAX) return value;
  const code = value.charCodeAt(LABEL_MAX - 1);
  const end = code >= 0xd800 && code <= 0xdbff ? LABEL_MAX - 1 : LABEL_MAX;
  return `${value.slice(0, end)}…`;
}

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
  /**
   * Where the focus goes the moment Escape closes the menu, so that a key pressed right after Escape reaches
   * it; by default the trigger. A menu opened at a point has no trigger to return to: give the element that
   * keeps the keyboard (the list).
   */
  returnFocusTo?: () => HTMLElement | null;
}

/**
 * The menu is not modal, so that the focus can leave it at once on Escape: a modal menu holds the focus
 * until it unmounts, and Radix gives it back only a task later, after which a key pressed right after Escape
 * would have reached nothing.
 */
function useEscapeFocus(returnFocusTo: (() => HTMLElement | null) | undefined) {
  // Radix types the trigger as a button; any element the caller gives takes the ref.
  const trigger = useRef<HTMLButtonElement>(null);
  const onEscapeKeyDown = () => (returnFocusTo ? returnFocusTo() : trigger.current)?.focus({ preventScroll: true });
  return { trigger, onEscapeKeyDown };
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
    /**
     * The value is only the first 256 bytes of longer values (a `stats` or `suggest` entry marked cut): no
     * record has it as its value, so the menu offers no exact condition, only lines containing the text.
     */
    cut?: boolean;
  } & MenuOpening,
) {
  if (props.actions === 'copy') return <CopyMenu {...props} label={props.fieldKey} value={props.value ?? null} />;
  return <FullMenu {...props} />;
}

/** The trigger: the caller's element, or an invisible point at `at`. */
function Trigger({ children, at, triggerRef }: { children?: ReactNode; at?: { x: number; y: number }; triggerRef: RefObject<HTMLButtonElement | null> }) {
  if (at)
    return (
      <MenuTrigger asChild ref={triggerRef}>
        <span aria-hidden style={{ position: 'fixed', left: at.x, top: at.y, width: 1, height: 1, pointerEvents: 'none' }} />
      </MenuTrigger>
    );
  return (
    <MenuTrigger asChild ref={triggerRef}>
      {children}
    </MenuTrigger>
  );
}

/** The copy-only form: no query model, no address. */
function CopyMenu({
  label,
  value,
  children,
  open,
  onOpenChange,
  at,
  onCloseAutoFocus,
  returnFocusTo,
}: { label: string; value: string | null; children?: ReactNode } & MenuOpening) {
  const { trigger, onEscapeKeyDown } = useEscapeFocus(returnFocusTo);
  return (
    <Menu open={open} onOpenChange={onOpenChange} modal={false}>
      <Trigger at={at} triggerRef={trigger}>
        {children}
      </Trigger>
      <MenuContent label={`Actions for ${label}`} onCloseAutoFocus={onCloseAutoFocus} onEscapeKeyDown={onEscapeKeyDown}>
        <MenuLabel>
          {label}
          {value !== null ? ` = ${labelOf(value)}` : ''}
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
  cut = false,
  open,
  onOpenChange,
  at,
  onCloseAutoFocus,
  returnFocusTo,
}: {
  fieldKey: string;
  value?: string | null;
  children?: ReactNode;
  fieldActions?: boolean;
  cut?: boolean;
} & MenuOpening) {
  const { trigger, onEscapeKeyDown } = useEscapeFocus(returnFocusTo);
  const model = useQueryModel();
  const [fields, setFields] = useOwnParams('fields');
  const [list, setList] = useOwnParams('list');
  // The panel's rule: pinning while the defaults stand keeps only the defaults the range has.
  const togglePin = usePinToggle();
  const hasValue = value !== undefined;
  const shown = value === null ? 'no value' : value === undefined ? '' : labelOf(value);
  const toggle = (xs: string[], x: string) => (xs.includes(x) ? xs.filter((y) => y !== x) : [...xs, x]);
  return (
    <Menu open={open} onOpenChange={onOpenChange} modal={false}>
      <Trigger at={at} triggerRef={trigger}>
        {children}
      </Trigger>
      <MenuContent label={`Actions for ${shortName(fieldKey)}`} onCloseAutoFocus={onCloseAutoFocus} onEscapeKeyDown={onEscapeKeyDown}>
        <MenuLabel>
          {shortName(fieldKey)}
          {hasValue ? ` = ${shown}` : ''}
          {cut ? '…' : ''}
        </MenuLabel>
        {cut && typeof value === 'string' ? (
          <>
            <MenuItem onSelect={() => model.replaceCondition({ key: fieldKey, op: 'contains', value })}>Lines containing this text</MenuItem>
            <MenuItem disabled onSelect={() => {}}>
              Cut at 256 bytes: no exact condition
            </MenuItem>
            <MenuItem onSelect={() => void navigator.clipboard?.writeText(value)}>Copy the shown text</MenuItem>
          </>
        ) : hasValue ? (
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
