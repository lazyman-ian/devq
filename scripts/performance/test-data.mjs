import {anchor, pinned} from './compare.mjs';

export function samples() {
  const meta = {
    schema: 1, n: 50, repeats: 2, batches: 12, warm: 5,
    start: '2026-01-01T00:00:00Z', macOS: '15.2', platform: 'arm64', cores: 8, ramGiB: 16,
    rust: 'rustc 1.90.0', node: 'v24.0.0',
  };
  function pass() {
    const cli = () => Array.from({length: meta.n}, () => ({wallMs: 8, cpuMs: 6, rssMiB: 12}));
    const pool = Array.from({length: meta.batches}, () => ({
      batchMs: 200, waitMs: [0, 1, 80, 80], runMs: [80, 80, 80, 80],
    }));
    return {hook: cli(), why: cli(), history: cli(), status: cli(), launch: cli(), version: cli(), pool};
  }
  function entry(ref, sha) {
    return {ref, sha, hash: 'binary-' + ref, legacy: false, hour: true, passes: [pass(), pass()]};
  }
  const results = [entry(anchor, pinned), entry('previous', 'b'.repeat(64)), entry('candidate', 'c'.repeat(64))];
  const control = {...structuredClone(results.at(-1)), ref: 'A/A'};
  return {meta, results, control};
}

export function setWall(entry, first, second = first) {
  for (const [i, ms] of [first, second].entries()) {
    for (const row of entry.passes[i].hook) row.wallMs = ms;
  }
}
