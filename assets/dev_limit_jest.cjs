'use strict';

// A project can spawn node .../jest/bin/jest.js without going through a CLI
// shim. Only change the argv of that CLI, never a test child or other Node tool.
const { realpathSync } = require('node:fs');
const { availableParallelism } = require('node:os');

function boundJest(argv, limit) {
  if (!argv[1] || !Number.isSafeInteger(limit) || limit < 1) return;
  let entry;
  try { entry = realpathSync(argv[1]); } catch { return; }
  if (!/\/node_modules\/(?:jest|jest-cli)\/bin\/jest(?:\.js)?$/.test(entry)) return;
  const divider = argv.indexOf('--', 2);
  const end = divider < 0 ? argv.length : divider;
  const flags = argv.slice(2, end);
  if (flags.some(s => /^(?:-i|--runInBand|--run-in-band)(?:=true)?$/.test(s))) return;
  let found = false;
  for (let i = 2; i < end; i++) {
    const match = /^(--maxWorkers|--max-workers|-w)(?:=(.*))?$/.exec(argv[i]);
    if (!match) continue;
    found = true;
    const joined = match[2] !== undefined;
    if (!joined && ++i >= end) return;
    const value = joined ? match[2] : argv[i];
    if (!/^\d+%?$/.test(value)) continue; // Keep validation in Jest.
    const n = value.endsWith('%')
      ? Math.max(1, Math.floor(availableParallelism() * parseInt(value, 10) / 100))
      : Number(value);
    if (n > limit) argv[i] = joined ? match[1] + '=' + limit : String(limit);
  }
  if (!found) argv.splice(end, 0, '--maxWorkers=' + limit);
}

if (process.env.DEV_LIMIT_ACTIVE === '1') {
  boundJest(process.argv, Number(process.env.JEST_MAX_WORKERS));
}
