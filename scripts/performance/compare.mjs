import assert from 'node:assert/strict';

// Re-measure this commit alongside each candidate to detect cumulative drift.
export const anchor = 'v2.6.0';
// This repository uses Git's SHA-256 object format. The full 64 digits below
// are the commit from git rev-parse 'refs/tags/v2.6.0^{commit}'.
export const pinned = 'a4e18b70936b69a9e6a3b3aad622fc7d17f59c60e41868cbcec2fc57a31f6b61';

export const scenarios = {
  hook: 'Hook',
  why: 'Command preview',
  history: 'Preview with history',
  status: 'Queue status',
  launch: 'No-op command',
  pool: 'Four competing jobs',
  version: 'Version query',
};

// Field, percentile, label, unit, warning % and floor, severe % and floor.
export const rules = {
  wall: ['wallMs', 50, 'Wall P50', 'ms', 10, 0.3, 25, 1],
  tail: ['wallMs', 95, 'Wall P95', 'ms', 20, 1, 40, 2],
  cpu: ['cpuMs', 50, 'CPU P50', 'ms', 10, 0.2, 25, 0.5],
  rss: ['rssMiB', 50, 'Peak RSS P50', 'MiB', 10, 0.5, 25, 1],
  batch: ['batchMs', 50, 'Batch P50', 'ms', 8, 10, 15, 25],
  wait: ['waitMs', 95, 'Queue wait P95', 'ms', 15, 10, 25, 20],
  run: ['runMs', 95, 'Runtime P95', 'ms', 15, 10, 25, 20],
};

export function metrics(name) {
  return name === 'pool' ? ['batch', 'wait', 'run'] : ['wall', 'tail', 'cpu', 'rss'];
}

export function rank(values, q) {
  assert.ok(values.length > 0 && q > 0 && q <= 100, 'invalid percentile or empty sample');
  for (const x of values) assert.ok(Number.isFinite(x) && x >= 0, 'invalid measurement');
  return values.toSorted((a, b) => a - b)[Math.ceil(values.length * q / 100) - 1];
}

function summarize(entry, meta) {
  const {ref, sha, version, hash, legacy, hour, passes} = entry;
  assert.ok(Array.isArray(passes) && passes.length === 2, 'expected two passes');
  const data = {};
  for (const name of Object.keys(scenarios)) {
    if (legacy && (name === 'history' || name === 'pool')) continue;
    data[name] = {};
    const count = name === 'pool' ? meta.batches : meta.n;
    for (const key of metrics(name)) {
      const [field, q] = rules[key];
      const series = passes.map(pass => {
        const rows = pass[name];
        assert.ok(Array.isArray(rows) && rows.length === count, `expected ${count} samples for ${name}`);
        if (key !== 'wait' && key !== 'run') return rows.map(row => row[field]);
        // Check each batch separately so a fifth job cannot hide a missing one.
        return rows.flatMap(row => {
          const jobs = row[field];
          assert.ok(Array.isArray(jobs) && jobs.length === 4, `expected four values for ${field}`);
          return Array.from(jobs);
        });
      });
      const all = series.flat();
      data[name][key] = {value: rank(all, q), passes: series.map(s => rank(s, q)), n: all.length};
    }
  }
  return {ref, sha, version, hash, legacy, hour, data};
}

export function change(before, after, key, noisy = false) {
  const [, , , , warnPct, warnAbs, severePct, severeAbs] = rules[key];
  function vote(a, b) {
    const diff = b - a;
    // Keep decimal cutoffs inclusive when subtraction rounds slightly down.
    const magnitude = Math.abs(diff) + Number.EPSILON * Math.max(a, b);
    const hit = (pct, floor) => magnitude >= Math.max(floor, a * (pct / 100));
    if (hit(severePct, severeAbs)) return 2 * Math.sign(diff);
    if (hit(warnPct, warnAbs)) return Math.sign(diff);
    return 0;
  }
  assert.equal(before.passes.length, 2);
  assert.equal(after.passes.length, 2);
  const votes = [
    vote(before.value, after.value),
    ...before.passes.map((x, i) => vote(x, after.passes[i])),
  ];
  let level = 'flat';
  if (noisy) level = 'noise';
  else if (votes.every(v => v === 2)) level = 'severe';
  else if (votes.every(v => v > 0)) level = 'worse';
  else if (votes.every(v => v < 0)) level = 'better';
  else if (votes.some(v => v !== 0)) level = 'repeat';
  const delta = after.value - before.value;
  const pct = before.value === 0 ? null : 100 * delta / before.value;
  return {delta, pct, level};
}

export function report({meta, results, control}) {
  assert.ok(meta.schema === 1 && meta.repeats === 2, 'expected two passes of schema 1');
  assert.ok(Number.isSafeInteger(meta.n) && meta.n >= 50, 'expected 50 or more CLI samples');
  assert.ok(Number.isSafeInteger(meta.batches) && meta.batches >= 12, 'expected 12 or more batches');
  const candidate = results.at(-1);
  assert.ok(candidate?.hash && candidate.sha, 'missing candidate identity');
  for (const field of ['hash', 'sha', 'legacy', 'hour']) {
    assert.equal(control[field], candidate[field], `A/A control has different ${field}`);
  }
  const rows = results.map(r => summarize(r, meta));
  const aa = summarize(control, meta);
  const noise = {};
  for (const [name, fields] of Object.entries(aa.data)) {
    noise[name] = {};
    for (const [key, measurement] of Object.entries(fields)) {
      const d = change(rows.at(-1).data[name][key], measurement, key);
      noise[name][key] = {...d, invalid: d.level !== 'flat'};
    }
  }
  return {meta, rows, noise};
}

// Compare row i against baseline j. Historical releases did different work
// across the lane migration and the addition of hourly status aggregation.
export function compare(model, i, j, name, key) {
  const a = model.rows[j], b = model.rows[i];
  if (!a?.data[name] || !b?.data[name]) return null;
  const d = change(a.data[name][key], b.data[name][key], key, model.noise[name][key].invalid);
  if ((a.legacy !== b.legacy && !['version', 'hook'].includes(name)) ||
      (name === 'status' && a.hour !== b.hour)) d.level = 'changed';
  return d;
}

export function findings(model, i, j) {
  const out = [];
  for (const name of Object.keys(scenarios)) {
    for (const key of metrics(name)) {
      const d = compare(model, i, j, name, key);
      if (d && !['changed', 'flat'].includes(d.level)) out.push({name, key, ...d});
    }
  }
  return out;
}

export function gate(model, targets) {
  const last = model.rows.length - 1;
  assert.ok(targets.length && targets.every(i => Number.isInteger(i) && i >= 0 && i < last),
    'no distinct baseline');
  const diffs = targets.flatMap(i => findings(model, last, i).map(d => ({base: model.rows[i].ref, ...d})));
  // Keep the noisy-control exit code for callers that require a clean rerun.
  // A repeatable severe regression on any other metric still blocks release.
  const severe = diffs.some(d => d.level === 'severe');
  const noisy = diffs.some(d => d.level === 'noise');
  const warning = noisy || diffs.some(d => d.level === 'worse' || d.level === 'repeat');
  return {
    code: severe ? 2 : noisy ? 3 : 0,
    decision: severe ? 'block' : warning ? 'warn' : 'pass',
    diffs,
  };
}

export function decision(model, targets) {
  return gate(model, targets).decision;
}
