// The one menu of every value shown anywhere (design 3.2): include, exclude, only this, copy; and for a
// field: pin, show as column, open its values. "No value" (`null`) is a value like the others.
// It edits conditions through the query model, and writes `pin`/`open` and `cols` on behalf of the
// fields panel and the list, which own them.

import type { ReactNode } from 'react';
import { shortName } from '../lib/fieldpath';
import { useQueryModel } from '../state/query';
import { useOwnParams } from '../state/store';
import { Menu, MenuContent, MenuItem, MenuLabel, MenuSeparator, MenuTrigger } from './ui/Menu';

export function ValueMenu({
  fieldKey,
  value,
  children,
  fieldActions = true,
}: {
  fieldKey: string;
  /** `undefined` when the menu is about the field alone (a field name in the panel). */
  value?: string | null;
  children: ReactNode;
  fieldActions?: boolean;
}) {
  const model = useQueryModel();
  const [fields, setFields] = useOwnParams('fields');
  const [list, setList] = useOwnParams('list');
  const hasValue = value !== undefined;
  const shown = value === null ? 'no value' : value;
  const toggle = (xs: string[], x: string) => (xs.includes(x) ? xs.filter((y) => y !== x) : [...xs, x]);
  return (
    <Menu>
      <MenuTrigger asChild>{children}</MenuTrigger>
      <MenuContent label={`Actions for ${shortName(fieldKey)}`}>
        <MenuLabel>
          {shortName(fieldKey)}
          {hasValue ? ` = ${shown}` : ''}
        </MenuLabel>
        {hasValue ? (
          <>
            <MenuItem onSelect={() => model.include(fieldKey, value)}>Include</MenuItem>
            <MenuItem onSelect={() => model.exclude(fieldKey, value)}>Exclude</MenuItem>
            <MenuItem onSelect={() => model.onlyThis(fieldKey, value)}>Only this</MenuItem>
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
            <MenuItem onSelect={() => setFields({ pin: toggle(fields.pin, fieldKey) })}>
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
