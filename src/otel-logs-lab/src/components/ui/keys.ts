// The keys the shared dialogs and popovers handle, one entry for both: the registry lists a shortcut once
// however many pieces register it.

import type { Shortcut } from '../../state/keys';

export const CLOSE_KEYS: readonly Shortcut[] = [{ keys: ['Escape'], label: 'Close the panel or dialog', scope: 'dialog' }];
