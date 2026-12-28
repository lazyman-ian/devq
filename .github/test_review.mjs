import assert from 'node:assert/strict';
import {test} from 'node:test';
import {mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {batches, buildReview, findings, marker} from './findings.mjs';
import {main, cleanup} from './review.mjs';

const head = '1'.repeat(40), base = '2'.repeat(40);
const env = {GITHUB_REPOSITORY: 'example/devq', PR_NUMBER: '42', EXPECTED_HEAD: head,
  OPENAI_API_KEY: 'fixture', GH_TOKEN: 'mock', GITHUB_RUN_ID: '123'};
const pr = {
  state: 'open', draft: false, mergeable: true, merge_commit_sha: 'synthetic', changed_files: 1, user: {type: 'User', login: 'author'},
  head: {sha: head, repo: {full_name: env.GITHUB_REPOSITORY}}, base: {sha: base, ref: 'main'},
};
const file = {filename: 'small', changes: 3,
  patch: '@@ -1,2 +1,2 @@\n context\n-a\n+b\n@@ -30,0 +31 @@\n+c'};
const finding = {anchor: 2, priority: 'P1', detail: 'Problem\n@mention'};
const response = items => ({
  status: 'completed', usage: {input_tokens: 3, output_tokens: 5},
  output: [{type: 'reasoning'}, {type: 'message', content: [
    {type: 'output_text', text: JSON.stringify({findings: items})},
  ]}],
});

function fixture(t, overrides = {}) {
  const config = {initial: pr, latest: pr, permission: 'write', previous: [], threads: [],
    ai: response([]), modelCalls: 0, files: [file], ...overrides};
  const states = [], posts = [], resolved = [], dismissed = [];
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    const body = options.body && JSON.parse(options.body);
    const ok = data => data instanceof Response ? data : Response.json(data);
    if (url === 'https://api.openai.com/v1/responses') {
      assert.equal(options.headers.Authorization, 'Bearer fixture');
      assert.equal(body.text.format.strict, true);
      assert.equal(body.store, false);
      assert.match(body.input, /2 \+b/);
      config.modelCalls++;
      return ok(config.ai);
    }
    assert.equal(options.headers.Authorization, 'Bearer mock');
    if (url === 'https://api.github.com/graphql') {
      if (body.query.startsWith('query($id')) {
        return ok({data: {node: {isResolved: false, comments: {
          totalCount: body.variables.id === 'new-reply' ? 2 : 1,
        }}}});
      }
      if (body.query.startsWith('mutation')) {
        if (config.denied) return ok({errors: [{type: 'FORBIDDEN'}]});
        resolved.push(body.variables.id);
        return ok({data: {resolveReviewThread: {thread: {isResolved: true}}}});
      }
      return ok({data: {repository: {pullRequest: {reviewThreads: {
        nodes: config.threads, pageInfo: {hasNextPage: false},
      }}}}});
    }
    const path = url.split('/repos/example/devq/')[1];
    switch (path) {
      case `commits/${'a'.repeat(40)}/pulls?per_page=100&page=1`: return ok(config.matches);
      case 'statuses/synthetic':
        assert.equal(body.description, 'Outside automated review scope');
        states.push('exempt');
        return ok({});
      case 'pulls/42': return ok(config.modelCalls ? config.latest : config.initial);
      case 'collaborators/author/permission': return ok({permission: config.permission});
      case `commits/${head}/status`: return ok({statuses: [config.status ?? {
        context: 'PR review / P0-P1', state: config.newer || 'pending',
        target_url: 'https://github.com/example/devq/actions/runs/123',
      }]});
      case `statuses/${head}`:
        assert.equal(body.context, 'PR review / P0-P1');
        config.status = body;
        states.push(body.state);
        return ok({});
      case 'pulls/42/files?per_page=100&page=1': return ok(config.files);
      case 'pulls/42/reviews?per_page=100&page=1': return ok(config.previous);
      case 'pulls/42/reviews':
        posts.push(body);
        return ok(config.post || {state: body.event === 'COMMENT' ? 'COMMENTED' : 'CHANGES_REQUESTED'});
      case 'pulls/42/reviews/5/dismissals':
        assert.equal(options.method, 'PUT');
        dismissed.push(5);
        return ok({state: 'DISMISSED'});
      default: assert.fail('Unexpected request: ' + path);
    }
  });
  return {states, posts, resolved, dismissed, config};
}

test('only changed lines have anchors, including removals and later hunks', () => {
  const [{anchors}] = batches([file]);
  assert.deepEqual(anchors.map(a => [a.line, a.side]), [[2, 'LEFT'], [2, 'RIGHT'], [31, 'RIGHT']]);
  const big = {filename: 'wide', changes: 2, patch: '@@ -0,0 +1,2 @@\n+' + '数'.repeat(21000) +
    '\n+' + 'z'.repeat(3000)};
  const parts = batches([big]);
  assert.equal(parts.length, 2);
  assert(parts.every(part => Buffer.byteLength(part.input) <= 64_000));
  assert.equal(parts[1].anchors[0].line, 2);
  assert.throws(() => batches([{...file, changes: 4}]), /Incomplete/);
  assert.throws(() => batches([{changes: 7}]), /omitted/);
  assert.throws(() => findings(response([{...finding, priority: 'unknown'}]), anchors));
  assert.throws(() => findings(response([{...finding, anchor: 0}]), anchors));
});

for (const priority of ['P0', 'P1']) test(priority + ' requests changes and fails the head', async t => {
  const {states, posts} = fixture(t, {ai: response([{...finding, priority}])});
  assert.equal(await main(env), false);
  assert.deepEqual(states, ['pending', 'failure']);
  const [{event, commit_id, comments}] = posts;
  assert.equal(event, 'REQUEST_CHANGES');
  assert.equal(commit_id, head);
  assert.deepEqual(comments, [{path: 'small', line: 2, side: 'RIGHT',
    body: marker + '\n\n    [' + priority + '] Problem\n    @mention'}]);
});

test('advisories stay in summary and matching open threads are not duplicated', async t => {
  const {states, posts} = fixture(t, {ai: response([{...finding, priority: 'P2'}])});
  await main(env);
  assert.deepEqual(states, ['pending', 'success']);
  assert.equal(posts[0].event, 'COMMENT');
  assert.equal(posts[0].comments, undefined);
  assert.match(posts[0].body, /P2/);
  const location = {path: 'small', line: 2, side: 'RIGHT'};
  const repeat = buildReview(head, [{...finding, ...location}], [{...location, diffSide: 'RIGHT'}], '');
  assert.equal(repeat.event, 'REQUEST_CHANGES');
  assert.equal(repeat.comments, undefined);
});

test('clean re-review retires only marked bot feedback without human discussion', async t => {
  const old = {user: {login: 'github-actions[bot]'}, state: 'CHANGES_REQUESTED', body: marker, id: 5};
  const thread = (id, login, totalCount) => ({id, comments: {
    totalCount, nodes: [{author: {login}, body: marker}],
  }});
  const {states, dismissed, resolved} = fixture(t, {
    previous: [old, {...old, id: 6, user: {login: 'person'}}, {...old, id: 7, body: 'other'}],
    threads: [thread('own', 'github-actions', 1), thread('discussion', 'github-actions', 2),
      thread('human', 'person', 1), thread('new-reply', 'github-actions', 1)],
  });
  const target = await main(env);
  assert.deepEqual(target, {number: '42', head, base});
  assert.deepEqual(states, ['pending']);
  assert.deepEqual(resolved, []);
  await cleanup({...env, OPENAI_API_KEY: undefined}, target);
  assert.deepEqual(dismissed, [5]);
  assert.deepEqual(resolved, ['own']);
  assert.equal(states.at(-1), 'success');
});

test('draft and superseded events never post a verdict', async t => {
  const {states, config} = fixture(t, {initial: {...pr, draft: true}});
  await main(env);
  config.initial = pr;
  await main({...env, EXPECTED_HEAD: 'old'});
  await assert.rejects(main({...env, PR_NUMBER: '1/files'}), /Invalid/);
  assert.deepEqual(states, []);
});

test('excluded PRs skip paid review and never replace an actual failure', async t => {
  const {states, config} = fixture(t, {initial: {...pr, user: {type: 'Bot'}}});
  await main(env);
  config.initial = {...pr, head: {sha: head, repo: null}};
  await main(env);
  config.initial = pr;
  config.permission = 'read';
  await main(env);
  assert.deepEqual(states, ['exempt', 'exempt', 'exempt']);
  config.initial = {...pr, merge_commit_sha: null};
  await assert.rejects(main(env), /No test merge/);
  assert(!config.modelCalls);
});

for (const [name, overrides] of Object.entries({
  quota: {ai: new Response('private', {status: 429})},
  refusal: {ai: {status: 'incomplete'}},
  stale: {latest: {...pr, head: {sha: 'new'}}},
  missing: {files: []},
  malformed: {ai: response([{...finding, anchor: 9}])},
  publication: {post: new Response('private', {status: 403})},
})) test(name + ' fails closed', async t => {
  const {states, posts} = fixture(t, overrides);
  await assert.rejects(main(env), error => !error.message.includes('private'));
  assert.deepEqual(states, ['pending', 'error']);
  if (name !== 'publication') assert.deepEqual(posts, []);
});

test('workflow_run validates its head and resolves a fork without artifacts or model access', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'devq-event-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  const event = join(dir, 'event.json');
  const sha = 'a'.repeat(40);
  writeFileSync(event, JSON.stringify({workflow_run: {head_repository: {id: 10}, head_branch: 'fix'}}));
  const fork = {...pr, number: 42, head: {sha, repo: {id: 10, full_name: 'fork/devq'}, ref: 'fix'}};
  const {states, config} = fixture(t, {initial: fork, matches: [{...pr, number: 7}, fork]});
  const run = {...env, PR_NUMBER: '', GITHUB_EVENT_NAME: 'workflow_run',
    EXPECTED_HEAD: sha, GITHUB_EVENT_PATH: event, OPENAI_API_KEY: ''};
  await assert.rejects(main({...run, EXPECTED_HEAD: ''}), /Missing head/);
  await main(run);
  assert.deepEqual(states, ['exempt']);
  assert(!config.modelCalls);
});

test('cleanup cannot pass a superseded, stale or forbidden review', async t => {
  const {config, resolved, states} = fixture(t, {newer: 'failure', threads: [{
    id: 'bot', comments: {totalCount: 1, nodes: [{author: {login: 'github-actions'}, body: marker}]},
  }]});
  const target = {head, base, number: '42'};
  await assert.rejects(cleanup(env, target), /superseded/);
  config.newer = null;
  await assert.rejects(cleanup(env, {...target, head: base}), /Stale/);
  assert.deepEqual(states, []);
  config.denied = true;
  await assert.rejects(cleanup(env, target), /permission denied/);
  assert.deepEqual(states, ['error']);
  assert.deepEqual(resolved, []);
});

test('failed cleanup can retry repeatedly without another review or model call', async t => {
  const {config, states, posts, resolved} = fixture(t, {denied: true, threads: [{
    id: 'bot', comments: {totalCount: 1, nodes: [{author: {login: 'github-actions'}, body: marker}]},
  }]});
  const target = await main(env);
  const run = {...env, OPENAI_API_KEY: undefined, GITHUB_RUN_ATTEMPT: '1'};
  await assert.rejects(cleanup(run, target), /permission denied/);
  const failed = config.status;
  await assert.rejects(cleanup(run, target), /superseded/);

  run.GITHUB_RUN_ATTEMPT = '2';
  for (const change of [
    {target_url: 'https://github.com/example/devq/actions/runs/456'},
    {description: 'Review incomplete. Re-run PR review from main.'},
    {state: 'failure'}, {state: 'success'},
  ]) {
    config.status = {...failed, ...change};
    await assert.rejects(cleanup(run, target), /superseded/);
  }
  config.status = failed;
  config.latest = {...pr, base: {...pr.base, sha: 'new'}};
  await assert.rejects(cleanup(run, target), /Stale/);
  config.latest = {...pr, head: {...pr.head, sha: 'new'}};
  await assert.rejects(cleanup(run, target), /Stale/);
  assert.deepEqual(states, ['pending', 'error']);

  config.latest = pr;
  await assert.rejects(cleanup(run, target), /permission denied/);
  config.denied = false;
  await cleanup({...run, GITHUB_RUN_ATTEMPT: '3'}, target);
  assert.deepEqual(states, ['pending', 'error', 'pending', 'error', 'pending', 'success']);
  assert.deepEqual(resolved, ['bot']);
  assert.equal(posts.length, 1);
  assert.equal(config.modelCalls, 1);
});
