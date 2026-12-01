// The page: the address is the state; the fake plugin's switches in the address become headers of
// every call, and changing them starts the page afresh.

import { useMemo } from 'react';
import { transportWith } from '../api/client';
import { PartsEnvProvider } from '../api/useParts';
import { SettledCache } from '../api/parts';
import { LiveRegion } from '../components/LiveRegion';
import { TooltipProvider } from '../components/ui/Tooltip';
import { FAKE_HEADERS } from '../fake/headers';
import { useOwnParams } from '../state/store';
import { Frame } from './Frame';
import { StatsProvider } from '../state/stats';
import { FieldNamesProvider } from '../state/fieldnames';

export function App() {
  const [lab] = useOwnParams('lab');
  const { fake, seed, fakenow, fail } = lab;
  const env = useMemo(() => {
    const headers: Record<string, string> = { [FAKE_HEADERS.scenario]: fake, [FAKE_HEADERS.seed]: seed };
    if (fakenow) headers[FAKE_HEADERS.now] = fakenow;
    if (fail) headers[FAKE_HEADERS.fail] = fail;
    return { transport: transportWith(headers), cache: new SettledCache() };
  }, [fake, seed, fakenow, fail]);
  return (
    <TooltipProvider delayDuration={300}>
      <PartsEnvProvider env={env} key={`${fake}/${seed}/${fakenow}/${fail}`}>
        <StatsProvider>
          <FieldNamesProvider>
            <Frame />
          </FieldNamesProvider>
        </StatsProvider>
      </PartsEnvProvider>
      <LiveRegion />
    </TooltipProvider>
  );
}
