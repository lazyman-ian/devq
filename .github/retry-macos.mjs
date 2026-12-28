import {execFileSync} from 'node:child_process';

const unassigned = 'The job was not acquired by Runner of type hosted even after multiple attempts';

// GitHub reports a failed run with a cancelled job and a synthetic start time.
// Require the platform annotation before asking to rerun any unsuccessful job.
export function retryMacOS(id, repo, api) {
  const path = `actions/runs/${id}`;
  const {jobs, total_count} = api(`${path}/attempts/1/jobs`);
  const find = name => jobs.find(job => job.name === name);
  const primary = find('Apple Silicon (primary)');
  const fallback = find('Apple Silicon (fallback)');
  const apple = find('macOS / aarch64-apple-darwin');
  const intel = find('macOS / x86_64-apple-darwin');
  if (total_count !== 4 || !primary || !fallback || !apple || !intel) return false;

  // Never repeat a successful architecture. Restart the Apple chain at 27
  // only if neither native job acquired a runner and the evidence gate failed.
  const missed = [];
  if (apple.conclusion === 'failure') missed.push(primary, fallback);
  else if (apple.conclusion !== 'success') return false;
  if (intel.conclusion !== 'success') missed.push(intel);
  if (!missed.length) return false;
  for (const job of missed) {
    if (job.conclusion !== 'cancelled' || job.runner_id || job.runner_name || job.steps?.length) return false;
    const annotations = api(`check-runs/${job.id}/annotations`);
    if (!annotations.some(a => a.annotation_level === 'failure' && a.message === unassigned)) return false;
  }

  // A manual retry or a new push may have overtaken the completion notification.
  const run = api(path);
  if (run.run_attempt !== 1 || run.status !== 'completed' || run.conclusion !== 'failure' ||
      run.path !== '.github/workflows/ci.yml' || run.head_repository?.full_name !== repo) return false;
  if (run.event === 'pull_request') {
    const number = run.pull_requests[0]?.number;
    if (!number) return false;
    const pr = api(`pulls/${number}`);
    if (pr.state !== 'open' || pr.base.ref !== 'main' || pr.head.sha !== run.head_sha) return false;
  } else if (run.event !== 'push' || run.head_branch !== 'main' ||
             api('git/ref/heads/main').object.sha !== run.head_sha) return false;

  api(missed.length === 3 ? `${path}/rerun` : `actions/jobs/${missed[0].id}/rerun`, 'POST');
  return true;
}

if (import.meta.main) {
  const {RUN_ID, GITHUB_REPOSITORY} = process.env;
  const retried = retryMacOS(RUN_ID, GITHUB_REPOSITORY, (path, method = 'GET') => {
    const response = execFileSync('gh', ['api', '--method', method, `repos/${GITHUB_REPOSITORY}/${path}`],
      {encoding: 'utf8'});
    if (method === 'GET') return JSON.parse(response);
  });
  console.log(retried ? 'Requested a retry for unassigned macOS jobs.' : 'No eligible macOS jobs to retry.');
}
