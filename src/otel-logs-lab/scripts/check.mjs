// Runs every check of the lab and prints one line per check: PASS or FAIL.
// What needs a browser is not here: it is in `checks/`, walked through Claude in Chrome.
// Each check's output goes to test-results/check/<name>.log.

import { spawn } from 'node:child_process';
import { createWriteStream, mkdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const logs = join(root, 'test-results', 'check');
mkdirSync(logs, { recursive: true });
const bin = (name) => join(root, 'node_modules', '.bin', name);

const checks = [
  ['typecheck', bin('tsc'), ['--noEmit', '-p', 'tsconfig.json']],
  ['lint', bin('eslint'), ['--max-warnings', '0', '.']],
  ['test', bin('vitest'), ['run']],
  ['build', bin('vite'), ['build', '--logLevel', 'warn']],
];

function run(name, cmd, args) {
  const log = createWriteStream(join(logs, `${name}.log`));
  return new Promise((resolve) => {
    const env = { ...process.env, OTEL_LOGS_LAB_AGENT: '', FORCE_COLOR: '0' };
    const child = spawn(cmd, args, { cwd: root, env, stdio: ['ignore', 'pipe', 'pipe'] });
    child.stdout.pipe(log);
    child.stderr.pipe(log);
    child.on('close', (code) => resolve(code === 0));
    child.on('error', (e) => {
      log.write(String(e));
      resolve(false);
    });
  });
}

let failed = 0;
for (const [name, cmd, args] of checks) {
  const started = Date.now();
  const ok = await run(name, cmd, args);
  const secs = ((Date.now() - started) / 1000).toFixed(1);
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name} (${secs} s${ok ? '' : `, see test-results/check/${name}.log`})`);
  if (!ok) failed++;
}
process.exitCode = failed > 0 ? 1 : 0;
