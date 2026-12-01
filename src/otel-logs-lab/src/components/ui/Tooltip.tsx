// A tooltip on Radix's; the page wraps everything in one `TooltipProvider`.

import * as T from '@radix-ui/react-tooltip';
import type { ReactNode } from 'react';

export const TooltipProvider = T.Provider;

export function Tooltip({ content, children }: { content: ReactNode; children: ReactNode }) {
  return (
    <T.Root>
      <T.Trigger asChild>{children}</T.Trigger>
      <T.Portal>
        <T.Content
          sideOffset={4}
          className="z-50 max-w-sm break-all rounded bg-fg px-2 py-1 text-xs text-bg shadow"
        >
          {content}
        </T.Content>
      </T.Portal>
    </T.Root>
  );
}
