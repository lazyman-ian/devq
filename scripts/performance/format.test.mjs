import assert from 'node:assert/strict';
import test from 'node:test';
import {anchor, metrics, scenarios} from './compare.mjs';
import {formatReport} from './format.mjs';

const value = (x, a = x, b = x) => ({value: x, passes: [a, b]});

function example(...refs) {
  const meta = {
    start: '2026-01-01T00:00:00Z', macOS: '15.2', platform: 'arm64', cores: 8, ramGiB: 16,
    rust: 'rustc 1.90.0 (build)\nprivate-build-details', node: 'v24.0.0', n: 50, batches: 12, warm: 5,
  };
  const noise = {};
  const rows = refs.map((ref, i) => {
    const legacy = ref.startsWith('v1.');
    const data = {};
    for (const name of Object.keys(scenarios)) {
      if (legacy && ['history', 'pool'].includes(name)) continue;
      data[name] = {};
      noise[name] = {};
      for (const key of metrics(name)) {
        data[name][key] = value(10);
        noise[name][key] = {invalid: false, pct: 0};
      }
    }
    return {ref, sha: String(i).repeat(i % 2 ? 64 : 40), legacy, hour: !legacy, data};
  });
  return {meta, rows, noise};
}

test('the candidate can block against the anchor while passing against the previous release', () => {
  const model = example(anchor, 'v2.7.0', 'v2.8.0');
  model.rows[1].data.hook.wall = value(12.6);
  model.rows[2].data.hook.wall = value(13, 12.5, 13.5);
  const text = formatReport(model, [1, 0]);
  assert.match(text, /v2.8.0 · BLOCK/);
  assert.ok(text.includes(`v2.7.0 (previous release), ${anchor} (fixed anchor)`));
  assert.ok(text.includes('10.000 → 13.000 | +3.000 (+30.0%) | +2.500 | +3.500 | Severe regression'));
  assert.ok(text.includes('13.00 (+3.2%)'));
  assert.match(text, /Wall P50 \| 10% and 0.3 ms \| 25% and 1 ms/);
});

test('the report distinguishes noisy controls, mixed results, regressions and improvements', () => {
  const model = example(anchor, 'v2.7.0');
  const candidate = model.rows[1].data;
  candidate.hook.wall = value(25);
  model.noise.hook.wall = {invalid: true, pct: 12};
  candidate.why.wall = value(11.5);
  candidate.why.cpu = value(11, 10, 12);
  candidate.pool.batch = value(120);
  model.rows[0].data.pool.batch = value(150);
  const text = formatReport(model, [0]);
  assert.match(text, /v2.7.0 · WARN/);
  assert.match(text, /Noisy control \(A\/A \+12.0%\)/);
  assert.match(text, /25.00 \(noisy\)/);
  assert.match(text, /\| Regression \|/);
  assert.match(text, /\| Improvement \|/);
  assert.match(text, /\| Retest \|/);
});

test('historical gaps, undefined percentages and untagged commits are explicit', () => {
  const model = example('v1.0.0', anchor, 'local/private-branch');
  model.rows[1].data.pool.wait = value(0);
  model.rows[2].data.pool.wait = value(0);
  const text = formatReport(model, [1]);
  assert.match(text, / · PASS/);
  assert.match(text, /previous release and fixed anchor/);
  assert.match(text, /\| v1.0.0 .* — /);
  assert.match(text, /10.00 \(changed\)/);
  assert.match(text, /0.00 \(n\/a\)/);
  assert.match(text, /macOS 15.2 · arm64 .* rustc 1.90.0 · Node v24.0.0/);
  for (const {sha} of model.rows) assert.ok(text.includes(sha));
  assert.doesNotMatch(text, /private|NaN|Infinity|undefined/);
});
