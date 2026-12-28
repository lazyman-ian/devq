import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {test} from 'node:test';
import {main} from './review.mjs';

const env = {GITHUB_REPOSITORY: 'example/devq', PR_NUMBER: '42', EXPECTED_HEAD: 'abc',
  OPENAI_API_KEY: 'fixture', GH_TOKEN: 'mock'};
const pr = {
  state: 'open', draft: false, changed_files: 3, user: {type: 'User', login: 'author'},
  head: {sha: 'abc', repo: {full_name: env.GITHUB_REPOSITORY}}, base: {sha: 'def', ref: 'main'},
};
const files = [{filename: 'huge', patch: '数'.repeat(22000)}, {filename: 'image'},
  {filename: 'small', patch: '@@ -1 +1 @@\n-a\n+b'}];
const response = {
  status: 'completed', usage: {input_tokens: 3, output_tokens: 5},
  output: [{type: 'reasoning'}, {type: 'message', content: [
    {type: 'other'}, {type: 'output_text', text: 'Finding\r\n@mention'},
  ]}],
};
const authorized = [pr, {permission: 'write'}];
const ready = [...authorized, files, pr];

test('the workflow entry rejects invalid input before making requests', () => {
  const result = spawnSync(process.execPath, ['.github/review.mjs'], {
    env: {PR_NUMBER: 'invalid', NODE_V8_COVERAGE: process.env.NODE_V8_COVERAGE}, encoding: 'utf8',
  });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /Invalid PR number/);
});

function offline(t) {
  const replies = [];
  const mock = t.mock.method(globalThis, 'fetch', async () => {
    assert(replies.length, 'unexpected request');
    const data = replies.shift();
    return data instanceof Response ? data : Response.json(data);
  });
  return async (responses, config = env) => {
    mock.mock.resetCalls();
    replies.push(...responses);
    await main(config);
    assert.equal(replies.length, 0);
    return mock.mock.calls.map(call => call.arguments);
  };
}

test('only current, trusted pull requests qualify', async t => {
  const run = offline(t);
  for (const changes of [{draft: true}, {state: 'closed'}, {base: {ref: 'topic'}},
    {head: {sha: 'abc', repo: null}}, {head: {sha: 'abc', repo: {full_name: 'fork/devq'}}},
    {head: {sha: 'old'}}, {user: {type: 'Bot'}}]) await run([{...pr, ...changes}]);
  await run([pr, {permission: 'read'}]);
  await assert.rejects(run([], {...env, PR_NUMBER: '1/files'}), /Invalid PR/);
  await assert.rejects(run([], {...env, GH_TOKEN: ''}), /credential/);
  await assert.rejects(run([new Response('private', {status: 403})]), /^Error: api.github.com returned HTTP 403$/);
  await assert.rejects(run([new Response('private')]), /^Error: Invalid JSON from api.github.com$/);
});

test('bound patches by bytes and render only literal advisory output', async t => {
  const run = offline(t);
  const calls = await run([...ready, response, pr, {}]);
  const [url, api] = calls[4];
  assert.equal(url, 'https://api.openai.com/v1/responses');
  assert.equal(api.headers.Authorization, 'Bearer fixture');
  const payload = JSON.parse(api.body);
  assert.equal(payload.store, false);
  assert.deepEqual(JSON.parse(payload.input), ['small', files[2].patch]);
  const [endpoint, post] = calls.at(-1);
  assert(endpoint.endsWith('/pulls/42/reviews'));
  assert.equal(post.headers.Authorization, 'Bearer mock');
  assert.equal(post.method, 'POST');
  const {event, commit_id, body} = JSON.parse(post.body);
  assert.equal(event, 'COMMENT');
  assert.equal(commit_id, 'abc');
  assert.match(body, /1\/3 file patches \(partial coverage\)/);
  assert.match(body, /\n    Finding\n    @mention$/);
  const complete = await run([{...pr, changed_files: 1}, {permission: 'admin'}, files, pr, response, pr, {}],
    {...env, EXPECTED_HEAD: ''});
  assert.doesNotMatch(complete.at(-1)[1].body, /partial coverage/);
});

test('discard stale results before and after generating review', async t => {
  const run = offline(t);
  await run([...authorized, files, {head: {sha: 'new'}}]);
  for (const changes of [{head: {sha: 'new'}}, {base: {sha: 'other'}}, {draft: true},
    {state: 'closed'}, {base: {sha: 'def', ref: 'topic'}}]) {
    await run([...ready, response, {...pr, ...changes}]);
  }
});

test('no publication on missing patches or incomplete output', async t => {
  const run = offline(t);
  await assert.rejects(run([...authorized, []]), /No reviewable/);
  await assert.rejects(run([...ready, {status: 'incomplete'}]), /Incomplete/);
  for (const text of ['', 'x'.repeat(16001)]) {
    const output = [{type: 'message', content: [{type: 'output_text', text}]}];
    await assert.rejects(run([...ready, {...response, output}]), /Missing or oversized/);
  }
});
