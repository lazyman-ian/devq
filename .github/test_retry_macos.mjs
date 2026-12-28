import assert from 'node:assert/strict';
import test from 'node:test';
import {retryMacOS} from './retry-macos.mjs';

function fixture() {
  const arm = {name: 'Apple Silicon (primary)', id: 10, conclusion: 'cancelled',
    runner_id: 0, runner_name: '', steps: []};
  const fallback = {...arm, name: 'Apple Silicon (fallback)', id: 12};
  const apple = {name: 'macOS / aarch64-apple-darwin', id: 13, conclusion: 'failure'};
  const intel = {name: 'macOS / x86_64-apple-darwin', id: 11, conclusion: 'success'};
  const notice = {annotation_level: 'failure',
    message: 'The job was not acquired by Runner of type hosted even after multiple attempts'};
  const run = {event: 'pull_request', path: '.github/workflows/ci.yml', run_attempt: 1,
    status: 'completed', conclusion: 'failure', head_repository: {full_name: 'owner/devq'},
    head_sha: 'abc', pull_requests: [{number: 2}]};
  const pr = {state: 'open', base: {ref: 'main'}, head: {sha: 'abc'}};
  const responses = {
    'actions/runs/1/attempts/1/jobs': {total_count: 4, jobs: [arm, fallback, apple, intel]},
    'check-runs/10/annotations': [notice],
    'check-runs/11/annotations': [notice],
    'check-runs/12/annotations': [notice],
    'actions/runs/1': run,
    'pulls/2': pr,
    'git/ref/heads/main': {object: {sha: 'abc'}},
  };
  const writes = [];
  const retry = () => retryMacOS(1, 'owner/devq', (path, method = 'GET') => {
    if (method === 'GET') return responses[path];
    writes.push([method, path]);
  });
  return {arm, fallback, apple, intel, notice, run, pr, retry, writes};
}

test('restart a missed Apple pair at 27, including when Intel also missed', () => {
  for (const event of ['pull_request', 'push']) {
    const {run, intel, retry, writes} = fixture();
    if (event === 'push') {
      Object.assign(run, {event, head_branch: 'main', pull_requests: []});
      intel.conclusion = 'cancelled';
    }
    assert.equal(retry(), true);
    const endpoint = event === 'push' ? 'actions/runs/1/rerun' : 'actions/jobs/10/rerun';
    assert.deepEqual(writes, [['POST', endpoint]]);
  }
});

test('a successful fallback leaves only Intel to retry', () => {
  const {intel, apple, fallback, retry, writes} = fixture();
  apple.conclusion = fallback.conclusion = 'success';
  intel.conclusion = 'cancelled';
  assert.equal(retry(), true);
  assert.deepEqual(writes, [['POST', 'actions/jobs/11/rerun']]);
});

test('never retry real failures, cancellations, stale results or unrelated runs', () => {
  for (const changes of [
    {apple: {conclusion: 'success'}}, {fallback: {conclusion: 'failure'}},
    {fallback: {runner_name: 'assigned'}}, {apple: {conclusion: 'cancelled'}},
    {arm: {conclusion: 'success'}}, {arm: {runner_id: 1}}, {arm: {steps: [{name: 'Set up job'}]}},
    {intel: {conclusion: 'failure'}}, {intel: {name: 'unrelated'}}, {notice: {message: 'Cancelled'}},
    {notice: {annotation_level: 'notice'}}, {run: {conclusion: 'cancelled'}}, {run: {run_attempt: 2}},
    {run: {status: 'queued'}}, {run: {path: '.github/workflows/release.yml'}},
    {run: {head_repository: {full_name: 'fork/devq'}}}, {run: {event: 'workflow_dispatch'}},
    {run: {pull_requests: []}}, {pr: {state: 'closed'}}, {pr: {head: {sha: 'new'}}},
    {run: {event: 'push', head_branch: 'main', head_sha: 'old'}},
  ]) {
    const data = fixture();
    for (const [key, fields] of Object.entries(changes)) Object.assign(data[key], fields);
    assert.equal(data.retry(), false, JSON.stringify(changes));
    assert.deepEqual(data.writes, []);
  }
});
