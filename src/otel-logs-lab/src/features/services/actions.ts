// A local adapter until `state/actions.ts` has a named action for it (see the report): from a service's
// row into the logs view with that service filtered, as one history step. It writes the frame's `main`
// and the query's `w`, so it belongs with the named actions that cross owners.

import type { Condition } from '../../api/wire';
import { onlyThis } from '../../state/query';
import { addressStore } from '../../state/store';
import { SERVICE_KEY } from './model';

/** The conditions of the service's logs: the set condition on the service name becomes `in [service]`. */
export function serviceWhere(where: Condition[], service: string | null): Condition[] {
  return onlyThis(where, SERVICE_KEY, service);
}

export function showServiceLogs(service: string | null): void {
  const s = addressStore();
  s.setMany({ frame: { main: 'logs' }, query: { w: serviceWhere(s.get().address.w, service) } });
}
