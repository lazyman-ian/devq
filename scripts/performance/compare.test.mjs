import assert from 'node:assert/strict';
import test from 'node:test';
import {anchor, change, compare, decision, gate, rank, report} from './compare.mjs';
import {samples, setWall} from './test-data.mjs';

const value = (pooled, first = pooled, second = pooled) => ({value: pooled, passes: [first, second]});

test('nearest rank uses individual observations across passes and jobs', () => {
  assert.equal(rank([9, 3, 1, 5], 50), 3);
  assert.equal(rank(Array.from({length: 100}, (_, i) => i + 1), 95), 95);
  const raw = samples();
  setWall(raw.results[0], 4, 8);
  const data = report(raw).rows[0].data;
  assert.deepEqual(data.hook.wall, {value: 4, passes: [4, 8], n: 100});
  assert.deepEqual(data.hook.tail, {value: 8, passes: [4, 8], n: 100});
  assert.equal(data.pool.batch.n, 24);
  assert.deepEqual(data.pool.wait, {value: 80, passes: [80, 80], n: 96});
});

test('missing, invalid or imbalanced measurements cannot produce a verdict', () => {
  for (const values of [[], [NaN], [-1], [null], [Infinity]]) assert.throws(() => rank(values, 50));
  for (const corrupt of [
    raw => raw.meta.n = 49,
    raw => raw.meta.batches = 11,
    raw => raw.results[0].passes.pop(),
    raw => raw.control.passes[1].status.pop(),
    raw => raw.results[2].passes[1].pool.pop(),
    raw => delete raw.results[1].passes[0].launch[0].cpuMs,
    raw => raw.control.passes[0].pool[1].runMs[0] = NaN,
    raw => {
      const pool = raw.results[0].passes[0].pool;
      pool[0].waitMs.push(pool[1].waitMs.pop());
    },
    raw => raw.control.hash = 'other-binary',
    raw => raw.control.sha = 'other-commit',
    raw => raw.control.legacy = true,
  ]) {
    const raw = samples();
    corrupt(raw);
    assert.throws(() => report(raw));
  }
  const model = report(samples());
  for (const targets of [[], [-1], [0.5], [2]]) assert.throws(() => gate(model, targets));
});

test('both the absolute and percentage cutoffs apply, including decimal boundaries', () => {
  const checks = [
    ['wall', 0.1, 0.2, 'flat'], ['wall', 10, 10.8, 'flat'],
    ['wall', 2, 2.3, 'worse'], ['wall', 4, 5, 'severe'],
    ['tail', 5, 6, 'worse'], ['tail', 5, 7, 'severe'],
    ['cpu', 2, 2.2, 'worse'], ['cpu', 2, 2.5, 'severe'],
    ['rss', 5, 5.5, 'worse'], ['rss', 4, 5, 'severe'],
    ['batch', 125, 135, 'worse'], ['batch', 200, 230, 'severe'],
    ['wait', 60, 69, 'flat'], ['wait', 80, 92, 'worse'], ['run', 80, 100, 'severe'],
  ];
  for (const [key, a, b, expected] of checks) {
    assert.equal(change(value(a), value(b), key).level, expected, `${key} from ${a} to ${b}`);
  }
  assert.deepEqual(change(value(0), value(30), 'wait'), {delta: 30, pct: null, level: 'severe'});
});

test('both passes and the pooled percentile must agree on severity and direction', () => {
  assert.equal(change(value(10), value(12.5, 11, 14), 'wall').level, 'worse');
  assert.equal(change(value(10), value(10.5, 13, 14), 'wall').level, 'repeat');
  assert.equal(change(value(10), value(12, 9, 14), 'wall').level, 'repeat');
  for (const [first, second, level, expected] of [
    [8, 8, undefined, 'pass'], [7, 7, 'better', 'pass'],
    [9, 9, 'worse', 'warn'], [11, 8, 'repeat', 'warn'],
  ]) {
    const raw = samples();
    setWall(raw.results[2], first, second);
    setWall(raw.control, first, second);
    const verdict = gate(report(raw), [1]);
    assert.equal(verdict.diffs[0]?.level, level);
    assert.equal(verdict.decision, expected);
    assert.equal(verdict.code, 0);
  }
});

test('the fixed anchor catches cumulative drift even when the latest step passes', () => {
  const raw = samples();
  setWall(raw.results[1], 9.5);
  setWall(raw.results[2], 10);
  setWall(raw.control, 10);
  const model = report(raw);
  assert.equal(decision(model, [1]), 'pass');
  const verdict = gate(model, [1, 0]);
  assert.equal(verdict.decision, 'block');
  assert.equal(verdict.code, 2);
  assert.ok(verdict.diffs.some(d => d.base === anchor && d.key === 'wall' && d.level === 'severe'));
});

test('A/A noise warns for that metric and cannot hide an independent severe loss', () => {
  const raw = samples();
  setWall(raw.results[2], 10);
  setWall(raw.control, 10, 11);
  const model = report(raw);
  assert.equal(model.noise.hook.wall.invalid, true);
  assert.equal(model.noise.hook.tail.invalid, false);
  assert.equal(compare(model, 2, 1, 'hook', 'wall').level, 'noise');
  assert.equal(gate(model, [1]).code, 3);
  assert.equal(decision(model, [1]), 'warn');
  for (const entry of [raw.results[2], raw.control]) {
    for (const pass of entry.passes) for (const batch of pass.pool) batch.batchMs = 230;
  }
  const verdict = gate(report(raw), [1]);
  assert.equal(verdict.code, 2);
  assert.equal(verdict.decision, 'block');
  assert.ok(verdict.diffs.some(d => d.level === 'noise'));
  assert.ok(verdict.diffs.some(d => d.name === 'pool' && d.level === 'severe'));
});

test('historical workload changes stay visible without triggering a regression', () => {
  const raw = samples();
  raw.results[0].legacy = true;
  raw.results[1].hour = false;
  for (const pass of raw.results[0].passes) {
    delete pass.history;
    delete pass.pool;
    for (const row of pass.launch) row.wallMs = 1;
  }
  for (const pass of raw.results[1].passes) for (const row of pass.status) row.wallMs = 1;
  const model = report(raw);
  assert.equal(compare(model, 2, 0, 'launch', 'wall').level, 'changed');
  assert.equal(compare(model, 2, 0, 'pool', 'wait'), null);
  assert.equal(compare(model, 2, 1, 'status', 'wall').level, 'changed');
  assert.equal(decision(model, [1, 0]), 'pass');
});
