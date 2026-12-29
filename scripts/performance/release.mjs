// Run from the repository root, with full Git history and one published stable tag per line.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { appendFileSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { anchor, gate, report } from './compare.mjs'
import { formatReport } from './format.mjs'
import { samplePrograms } from './sample.mjs'

const stable = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/
const git = (...args) => execFileSync('git', args, { encoding: 'utf8' }).trim()
const commit = ref => git('rev-parse', '--verify', '--end-of-options', ref + '^{commit}')
const tagCommit = tag => commit('refs/tags/' + tag)

// git rev-parse --short=32 'refs/tags/v2.6.0^{commit}'. Resolve the pin
// independently of the tag and let Git supply the repository's full object ID.
export function resolveAnchor(repo = '.') {
  const matches = git('-C', repo, 'rev-parse', '--disambiguate=a4e18b70936b69a9e6a3b3aad622fc7d')
  assert.match(matches, /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/, 'missing or ambiguous performance anchor')
  return matches
}

// Never let a failed publication move the baseline. Only use published ancestors,
// in version order, and resolve every tag to its commit before compiling anything.
export function plan(published, ancestors, head, pinned, tag = '') {
  assert.ok(!tag || stable.test(tag), 'invalid release tag')
  const releases = new Set(published.filter(ref => stable.test(ref)))
  const history = ancestors.filter(({ref, sha}) =>
    releases.has(ref) && sha !== head && (!tag || ref.localeCompare(tag, 'en', {numeric: true}) < 0))
  history.sort((a, b) => a.ref.localeCompare(b.ref, 'en', {numeric: true}))
  const fixed = history.findIndex(r => r.ref === anchor)
  assert.ok(pinned && history[fixed]?.sha === pinned, 'missing or changed performance anchor')
  const targets = [...new Set([history.length - 1, fixed])]
  return { revisions: [...history, {ref: tag || 'candidate', sha: head}], targets }
}

function build(root, {ref, sha}) {
  const src = join(root, sha)
  const target = join(root, 'target')
  const binary = join(src, 'devq')
  mkdirSync(src)
  const archive = join(root, 'source.tar')
  execFileSync('git', ['archive', '--output', archive, sha])
  execFileSync('tar', ['-xf', archive, '-C', src])
  const version = readFileSync(join(src, 'Cargo.toml'), 'utf8').match(/^version\s*=\s*"([^"]+)"/m)?.[1]
  assert.ok(stable.test('v' + version) && (ref === 'candidate' || ref === 'v' + version), 'wrong package version')
  console.log('Building', ref, sha)
  execFileSync('cargo', ['build', '--locked', '--release', '--features', 'fixtures', '--bin', 'devq',
    '--target-dir', target], {cwd: src, stdio: 'inherit'})
  copyFileSync(join(target, 'release/devq'), binary)
  copyFileSync(join(src, 'assets/dev_limit_jest.cjs'), join(src, 'dev_limit_jest.cjs'))
  const hash = createHash('sha256').update(readFileSync(binary)).digest('hex')
  return {ref, sha, version, hash, binary}
}

export function evaluate(raw, targets, omitted = []) {
  const model = report(raw)
  const verdict = gate(model, targets)
  const {ref, sha} = model.rows.at(-1)
  if (omitted.length && verdict.decision === 'pass') verdict.decision = 'warn'
  const markdown = formatReport(model, targets, verdict) + (omitted.length
    ? '\nHistory incomplete. Retried with just the required baselines after the full run failed. Omitted ' +
      omitted.join(', ') + '. See the job log.\n' : '')
  const result = {ref, sha, targets, omitted, ...verdict, ...model, samples: raw}
  return {markdown, result, exitCode: verdict.decision === 'block' ? 2 : 0}
}

export function writeReport(directory, evaluation, summary) {
  const {markdown, result, exitCode} = evaluation
  const name = 'performance-' + result.meta.platform
  mkdirSync(directory, {recursive: true})
  writeFileSync(join(directory, name + '.md'), markdown)
  writeFileSync(join(directory, name + '.json'), JSON.stringify(result) + '\n')
  if (summary) appendFileSync(summary, markdown + '\n')
  const message = name + ' ' + result.ref + ' — ' + result.decision + '. See the performance report.'
  if (exitCode) console.error('::error::' + message)
  else if (result.decision === 'warn') console.warn('::warning::' + message)
  else console.log(message)
  return exitCode
}

async function measure(revisions) {
  const root = mkdtempSync(join(tmpdir(), 'devq-build-'))
  try {
    return await samplePrograms(revisions.map(revision => build(root, revision)))
  } finally {
    rmSync(root, {recursive: true, force: true})
  }
}

// Older releases are useful context, but only the two baselines are mandatory.
// Never retry a completed verdict or pool data from separate attempts.
export async function benchmark({revisions, targets}, run = measure) {
  let raw
  try {
    raw = await run(revisions)
  } catch (error) {
    const required = new Set([...targets, revisions.length - 1])
    const omitted = revisions.filter((_, i) => !required.has(i)).map(r => r.ref)
    if (!omitted.length) throw error
    console.error(error)
    const subset = revisions.filter((_, i) => required.has(i))
    return evaluate(await run(subset), targets.map(i => subset.indexOf(revisions[i])), omitted)
  }
  return evaluate(raw, targets)
}

async function main([file, output, tag = '']) {
  const head = commit('HEAD')
  if (tag) {
    assert.match(tag, stable)
    assert.equal(tagCommit(tag), head, 'release tag differs from checkout')
  }
  const published = readFileSync(file, 'utf8').trim().split(/\r?\n/)
  const ancestors = git('tag', '--merged', 'HEAD').split('\n').filter(ref => stable.test(ref))
    .map(ref => ({ref, sha: tagCommit(ref)}))
  const pinned = resolveAnchor()
  const selection = plan(published, ancestors, head, pinned, tag)
  console.log('Verified', anchor, 'Git', git('rev-parse', '--show-object-format'), pinned)
  const evaluation = await benchmark(selection)
  return writeReport(output, evaluation, process.env.GITHUB_STEP_SUMMARY)
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2))
