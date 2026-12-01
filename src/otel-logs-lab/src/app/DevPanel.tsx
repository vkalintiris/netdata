// The fake plugin's switches, in development builds only. With a real agent they change nothing.

import { FAIL_KINDS, SCENARIOS } from '../fake/headers';
import { useOwnParams } from '../state/store';

export function DevPanel() {
  const [lab, setLab] = useOwnParams('lab');
  return (
    <div className="flex flex-wrap items-center gap-2 border-t border-line px-3 py-1 text-xs text-muted" data-testid="dev-panel">
      <span>fake plugin</span>
      <label className="flex items-center gap-1">
        scenario
        <select className="rounded border border-line bg-panel px-1" value={lab.fake} onChange={(e) => setLab({ fake: e.target.value })}>
          {SCENARIOS.map((s) => (
            <option key={s}>{s}</option>
          ))}
        </select>
      </label>
      {lab.fake === 'failing' ? (
        <label className="flex items-center gap-1">
          every call
          <select className="rounded border border-line bg-panel px-1" value={lab.fail} onChange={(e) => setLab({ fail: e.target.value })}>
            <option value="">answers, continuations fail</option>
            {FAIL_KINDS.map((s) => (
              <option key={s}>{s}</option>
            ))}
          </select>
        </label>
      ) : null}
      <label className="flex items-center gap-1">
        seed
        <input className="w-14 rounded border border-line bg-panel px-1" defaultValue={lab.seed} onBlur={(e) => setLab({ seed: e.target.value || '1' })} />
      </label>
      {lab.fakenow ? <span>clock frozen at {new Date(Number(lab.fakenow)).toISOString()}</span> : null}
    </div>
  );
}
