// Run only from main. No checkout, execution or imports from the PR.
import {appendFileSync, readFileSync} from 'node:fs';
import {batches, buildReview, findings, format, instructions, marker, model} from './findings.mjs';

const context = 'PR review / P0-P1';
const cleanupError = 'Thread cleanup failed. Choose Re-run failed jobs to retry cleanup only.';
const exempt = 'Outside automated review scope';
const threadQuery = `query($owner:String!, $name:String!, $number:Int!, $after:String) {
  repository(owner:$owner, name:$name) {
    pullRequest(number:$number) {
      reviewThreads(first:100, after:$after) {
        pageInfo {hasNextPage endCursor}
        nodes {id isResolved path line diffSide comments(first:1) {
          totalCount nodes {author {login} body}
        }}
      }
    }
  }
}`;
const discussion = `query($id:ID!) {
  node(id:$id) {... on PullRequestReviewThread {isResolved comments(first:1) {totalCount}}}
}`;
const resolve = `mutation($id:ID!) {
  resolveReviewThread(input:{threadId:$id}) {thread {isResolved}}
}`;

async function request(url, token, data, method = data ? 'POST' : 'GET') {
  if (!token) throw new Error('Missing credential');
  const response = await fetch(url, {
    method, headers: {Authorization: `Bearer ${token}`, 'Content-Type': 'application/json'},
    body: JSON.stringify(data), redirect: 'error', signal: AbortSignal.timeout(120_000),
  });
  // Never print API bodies, credentials, model text or PR content to the log.
  if (!response.ok) throw new Error(`${new URL(url).host} HTTP ${response.status}`);
  try { return await response.json(); } catch { throw new Error('Invalid API response'); }
}

async function pages(get, path) {
  const all = [];
  for (let page = 1; ; page++) {
    const rows = await get(`${path}?per_page=100&page=${page}`);
    all.push(...rows);
    if (rows.length < 100) return all;
  }
}

async function ownThreads(graph, variables) {
  const result = [];
  let after = null;
  do {
    const {repository} = await graph(threadQuery, {...variables, after});
    const {nodes, pageInfo} = repository.pullRequest.reviewThreads;
    for (const thread of nodes) {
      const first = thread.comments.nodes[0];
      if (!thread.isResolved && first?.author?.login === 'github-actions' &&
          first.body.startsWith(marker)) result.push(thread);
    }
    after = pageInfo.hasNextPage ? pageInfo.endCursor : null;
  } while (after);
  return result;
}

async function analyze(files, key, current) {
  const items = [];
  const rules = readFileSync('AGENTS.md', 'utf8');
  for (const {input, anchors} of batches(files)) {
    await current();
    const response = await request('https://api.openai.com/v1/responses', key, {
      model, input, instructions: instructions + rules, store: false,
      reasoning: {effort: 'medium'}, text: {format}, max_output_tokens: 4096,
    });
    items.push(...findings(response, anchors));
    console.log(`Tokens: ${response.usage.input_tokens} input, ${response.usage.output_tokens} output`);
  }
  return items;
}

function client(env) {
  const {GITHUB_REPOSITORY: repo, GH_TOKEN: token} = env;
  const root = `https://api.github.com/repos/${repo}/`;
  const gh = (path, data, method) => request(root + path, token, data, method);
  const graph = async (query, variables) => {
    const result = await request('https://api.github.com/graphql', token, {query, variables});
    if (result.errors?.length || !result.data) {
      const type = result.errors?.[0]?.type;
      throw new Error(type === 'FORBIDDEN' ? 'Review thread permission denied' : 'Review thread API failed');
    }
    return result.data;
  };
  const status = (sha, state, description) => gh(`statuses/${sha}`, {context, state, description,
    target_url: `https://github.com/${repo}/actions/runs/${env.GITHUB_RUN_ID}`});
  return {repo, gh, graph, status};
}

export async function main(env) {
  const {repo, gh, graph, status} = client(env);
  // GitHub omits workflow_run.pull_requests for forks. Resolve the PR using
  // GitHub metadata only. Never download or execute PR-produced artifacts.
  let number = env.PR_NUMBER;
  if (env.GITHUB_EVENT_NAME === 'workflow_run') {
    if (!/^[a-f0-9]{40,64}$/.test(env.EXPECTED_HEAD)) throw new Error('Missing head SHA');
    if (!number) {
      const {workflow_run: run} = JSON.parse(readFileSync(env.GITHUB_EVENT_PATH, 'utf8'));
      const matches = (await pages(gh, `commits/${env.EXPECTED_HEAD}/pulls`)).filter(p =>
        p.state === 'open' && p.base.ref === 'main' && p.head.sha === env.EXPECTED_HEAD &&
        p.head.repo?.id === run.head_repository.id && p.head.ref === run.head_branch);
      if (!matches.length) return;
      number = String(matches[0].number);
    }
  }
  if (!/^[1-9]\d*$/.test(number)) throw new Error('Invalid PR number');
  const path = `pulls/${number}`;
  const pr = await gh(path);
  const head = pr.head.sha;
  const eligible = p => p.state === 'open' && !p.draft && p.base.ref === 'main' && p.head.sha === head;
  if (!eligible(pr) || (env.EXPECTED_HEAD && head !== env.EXPECTED_HEAD)) return;
  const current = async () => {
    const latest = await gh(path);
    if (!eligible(latest) || latest.base.sha !== pr.base.sha) throw new Error('Stale PR. Retry on latest head.');
  };

  // workflow_run runs on the base ref. Bind the required result to the
  // exact PR head, never to GITHUB_SHA. Pending also covers cancellations.
  const trusted = pr.head.repo?.full_name === repo && pr.user.type === 'User' &&
    ['admin', 'maintain', 'write'].includes((await gh(`collaborators/${pr.user.login}/permission`)).permission);
  if (!trusted) {
    // The same head can also be proposed by a trusted branch. Report an
    // exemption only on this PR's synthetic merge, never on its shared head.
    if (!pr.merge_commit_sha || pr.merge_commit_sha === head || pr.mergeable !== true) {
      throw new Error('No test merge yet. Retry after resolving any conflicts.');
    }
    await status(pr.merge_commit_sha, 'success', exempt);
    return;
  }

  await status(head, 'pending', 'Reviewing the current PR diff');
  try {
    const files = await pages(gh, `${path}/files`);
    if (files.length !== pr.changed_files) throw new Error('Incomplete file list. Split this PR.');
    const items = await analyze(files, env.OPENAI_API_KEY, current);
    const [owner, name] = repo.split('/');
    const threads = await ownThreads(graph, {owner, name, number: Number(number)});
    const coverage = `${files.filter(f => f.patch).length}/${files.length} file patches`;
    const review = buildReview(head, items, threads, coverage);
    await current();
    const posted = await gh(`${path}/reviews`, review);
    if (review.event === 'REQUEST_CHANGES') {
      if (posted.state !== 'CHANGES_REQUESTED') throw new Error('GitHub did not record the change request');
      await status(head, 'failure', 'P0/P1 findings require changes. Push a fix for re-review.');
      return false;
    }

    if (posted.state !== 'COMMENTED') throw new Error('GitHub did not publish the review');
    // A clean re-review may retire only our own marked requests and threads.
    // Discussions with replies stay open for the participants.
    const reviews = await pages(gh, `${path}/reviews`);
    for (const old of reviews) {
      if (old.user.login !== 'github-actions[bot]' || old.state !== 'CHANGES_REQUESTED' ||
          !old.body?.startsWith(marker)) continue;
      await current();
      await gh(`${path}/reviews/${old.id}/dismissals`,
        {message: `No P0/P1 findings on ${head.slice(0, 12)}.`}, 'PUT');
    }
    if (threads.some(thread => thread.comments.totalCount === 1)) {
      // Pass only trusted GitHub identifiers. No patch, model text or thread
      // identifiers cross the permission boundary.
      await current();
      return {number, head, base: pr.base.sha};
    }
    await current();
    await status(head, 'success', 'Review completed without P0/P1 findings');
  } catch (error) {
    await status(head, 'error', 'Review incomplete. Re-run PR review from main.');
    throw error;
  }
}

// Separate job. GitHub requires repository write access to resolve threads.
// Re-fetch ownership and replies with this job's own token before acting.
export async function cleanup(env, {number, head, base}) {
  if (!/^[1-9]\d*$/.test(number) || ![head, base].every(sha => /^[a-f0-9]{40,64}$/.test(sha))) {
    throw new Error('Invalid cleanup identifiers');
  }
  const {repo, gh, graph, status} = client(env);
  const [owner, name] = repo.split('/');
  const current = async (retry = false) => {
    const pr = await gh(`pulls/${number}`);
    if (pr.state !== 'open' || pr.draft || pr.base.ref !== 'main' || pr.base.sha !== base ||
        pr.head.sha !== head || pr.head.repo?.full_name !== repo || pr.user.type !== 'User') {
      throw new Error('Stale cleanup');
    }
    const latest = (await gh(`commits/${head}/status`)).statuses.find(s => s.context === context);
    if (latest?.target_url !== `https://github.com/${repo}/actions/runs/${env.GITHUB_RUN_ID}`) {
      throw new Error('Review superseded');
    }
    if (latest.state === 'pending') return;
    // Only at job entry can a rerun resume this run's own cleanup error.
    // All subsequent writes still require our pending status.
    if (!retry || latest.state !== 'error' || latest.description !== cleanupError) {
      throw new Error('Review superseded');
    }
    await status(head, 'pending', 'Retrying review thread cleanup');
  };
  await current(Number(env.GITHUB_RUN_ATTEMPT) > 1);
  try {
    const threads = await ownThreads(graph, {owner, name, number: Number(number)});
    for (const thread of threads) {
      if (thread.comments.totalCount !== 1) continue;
      await current();
      const {node} = await graph(discussion, {id: thread.id});
      if (node && !node.isResolved && node.comments.totalCount === 1) {
        const result = await graph(resolve, {id: thread.id});
        if (!result.resolveReviewThread.thread.isResolved) throw new Error('Thread still open');
      }
    }
    await current();
    await status(head, 'success', 'Review completed without P0/P1 findings');
  } catch (error) {
    // Never replace another run's status. A failed ownership check itself
    // leaves the existing status in place.
    await current();
    await status(head, 'error', cleanupError);
    throw error;
  }
}

if (import.meta.main) {
  if (process.argv[2] === '--cleanup') {
    await cleanup(process.env, JSON.parse(process.env.REVIEW_TARGET));
  } else {
    const result = await main(process.env);
    if (result === false) process.exitCode = 1;
    else if (result) appendFileSync(process.env.GITHUB_OUTPUT, `target=${JSON.stringify(result)}\n`);
  }
}
