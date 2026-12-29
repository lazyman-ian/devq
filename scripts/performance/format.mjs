import assert from 'node:assert/strict';
import {anchor, compare, gate, metrics, rules, scenarios} from './compare.mjs';

const labels = {
  severe: 'Severe regression',
  worse: 'Regression',
  better: 'Improvement',
  repeat: 'Retest',
};

function table(columns, rows) {
  const line = cells => `| ${cells.join(' | ')} |`;
  return [line(columns), line(columns.map(() => '---')), ...rows.map(line)].join('\n');
}

// A checkpoint may be an untagged commit. Omit branch names and local paths.
function label({ref, sha}) {
  assert.match(sha, /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/);
  return /^v\d+\.\d+\.\d+$/.test(ref) ? ref : sha.slice(0, 12);
}

const signed = (x, digits) => (x > 0 ? '+' : '') + x.toFixed(digits);
const percent = x => x == null ? 'n/a' : signed(x, 1) + '%';

function trend(model) {
  const columns = Object.keys(scenarios).filter(s => s !== 'pool').map(s => [s, 'wall', scenarios[s]]);
  columns.push(['pool', 'batch', 'Batch'], ['pool', 'wait', 'Wait P95']);
  return table(['Version', ...columns.map(c => c[2])], model.rows.map((row, i) => [
    label(row),
    ...columns.map(([name, key]) => {
      const item = row.data[name]?.[key];
      if (!item) return '—';
      const value = item.value.toFixed(2);
      const d = compare(model, i, i - 1, name, key);
      if (!d) return value;
      if (d.level === 'changed') return value + ' (changed)';
      if (d.level === 'noise') return value + ' (noisy)';
      return `${value} (${percent(d.pct)})`;
    }),
  ]));
}

function details(model, targets, diffs) {
  const candidate = model.rows.at(-1);
  const rows = [];
  for (const i of targets) {
    const base = model.rows[i];
    for (const d of diffs.filter(x => x.base === base.ref)) {
      const {name, key, level} = d;
      const [, , metric, unit] = rules[key];
      const a = base.data[name][key], b = candidate.data[name][key];
      const rounds = b.passes.map((x, j) => signed(x - a.passes[j], 3));
      const control = model.noise[name][key];
      rows.push([
        label(base), scenarios[name], `${metric} (${unit})`,
        `${a.value.toFixed(3)} → ${b.value.toFixed(3)}`,
        `${signed(d.delta, 3)} (${percent(d.pct)})`, ...rounds,
        level === 'noise' ? `Noisy control (A/A ${percent(control.pct)})` : labels[level],
      ]);
    }
  }
  return rows.length ? table(['Baseline', 'Scenario', 'Metric', 'Pooled', 'Change', 'Pass 1 Δ', 'Pass 2 Δ', 'Result'], rows)
    : 'All comparable metrics stayed below the warning thresholds in both passes and the pooled sample.';
}

export function formatReport(model, targets, verdict = gate(model, targets)) {
  const {rows, meta} = model;
  const {decision, diffs} = verdict;
  const candidate = label(rows.at(-1));
  const baselines = targets.map(i => {
    const roles = [];
    if (i === rows.length - 2) roles.push('previous release');
    if (rows[i].ref === anchor) roles.push('fixed anchor');
    return label(rows[i]) + (roles.length ? ` (${roles.join(' and ')})` : '');
  });
  const keys = new Set(Object.keys(scenarios).flatMap(metrics));
  const thresholds = Array.from(keys, key => {
    const [, , title, unit, pct, floor, severe, limit] = rules[key];
    return [title, `${pct}% and ${floor} ${unit}`, `${severe}% and ${limit} ${unit}`];
  });
  const rust = meta.rust.match(/^rustc ([\d.]+(?:-nightly|-beta)?)/)?.[1] ?? 'unknown';
  return [
    `## devq performance · ${candidate} · ${decision.toUpperCase()}`,
    `Compared with ${baselines.join(', ')}. Lower values are better. Only repeated severe regressions block release.`,
    details(model, targets, diffs),
    '### Versions measured together',
    'Times in ms, P50 unless marked. Percentages compare each row with the row above. Small differences can be noise. A dash means unavailable. Changed workloads and noisy metrics are excluded from scoring.',
    trend(model),
    '### Decision thresholds',
    'Both the percentage and the absolute change must reach the threshold in each pass and in the pooled sample. Mixed results call for a retest. A second copy of the candidate measures A/A noise. A threshold crossing in either pass or the pooled sample flags that metric as noisy.',
    table(['Metric', 'Warning or improvement', 'Severe regression'], thresholds),
    '### Measurement conditions',
    `${new Date(meta.start).toISOString()} · macOS ${meta.macOS} · ${meta.platform} · ${meta.cores} cores · ${meta.ramGiB} GiB · rustc ${rust} · Node ${meta.node}`,
    `Two passes with versions interleaved. Per pass and supported version, we measured ${meta.n} samples per CLI scenario after ${meta.warm} warmups and ${meta.batches} batches of four 75 ms sleep jobs sharing two slots. Wait and runtime percentiles use individual jobs.`,
    'Release builds with isolated test queues and simulated host readings. These measurements do not establish real build throughput or foreground responsiveness.',
    table(['Version', 'Git commit'], rows.map(r => [label(r), `\`${r.sha}\``])),
  ].join('\n\n') + '\n';
}
