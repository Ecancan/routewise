import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { mergeDecision } from './merge-policy.mjs';

const result = () => ({
  policy: { admitted: 'after_tests', current: 'after_tests', requiredChecks: ['unit', 'integration'] },
  tested: { repository: 'example/project', base: 'main', baseSha: 'a'.repeat(40), head: 'factory/job-1', headSha: 'b'.repeat(40), number: 14, passed: true },
  pull: { repository: 'example/project', base: 'main', baseSha: 'a'.repeat(40), head: 'factory/job-1', headSha: 'b'.repeat(40), number: 14, state: 'open', draft: false, mergeable: true },
  checks: ['unit', 'integration'].map(name => ({ name, sha: 'b'.repeat(40), state: 'success' })),
});

const cases = [
  ['requires explicit opt-in when admitted', v => { delete v.policy.admitted; }, 'manual'],
  ['disabling revokes pending work', v => { v.policy.current = 'manual'; }, 'manual'],
  ['cannot opt older work in retroactively', v => { v.policy.admitted = 'manual'; }, 'manual'],
  ['fails closed on invalid settings', v => { v.policy.current = 'always'; }, 'manual'],
  ['requires observed test success', v => { v.tested.passed = 'true'; }, 'tests_not_passed'],
  ['rejects the wrong repository', v => { v.pull.repository = 'example/other'; }, 'target_mismatch'],
  ['rejects the wrong base branch', v => { v.pull.base = 'dev'; }, 'target_mismatch'],
  ['rejects the wrong PR', v => { v.pull.number = 15; }, 'target_mismatch'],
  ['rejects the wrong head branch', v => { v.pull.head = 'factory/job-2'; }, 'target_mismatch'],
  ['requires valid pinned commit IDs', v => { v.tested.headSha = v.pull.headSha = 'b'; }, 'invalid_revision'],
  ['rejects a changed tested head', v => { v.pull.headSha = 'c'.repeat(40); }, 'head_changed'],
  ['rejects a moving base', v => { v.pull.baseSha = 'c'.repeat(40); }, 'base_changed'],
  ['does not allow a draft PR', v => { v.pull.draft = true; }, 'not_mergeable'],
  ['does not allow unknown mergeability', v => { v.pull.mergeable = null; }, 'not_mergeable'],
  ['does not allow already closed PR', v => { v.pull.state = 'closed'; }, 'not_mergeable'],
  ['does not let empty policy waive CI', v => { v.policy.requiredChecks = []; }, 'invalid_required_checks'],
  ['does not allow a missing required check', v => { v.checks.pop(); }, 'checks_not_passed'],
  ['does not allow a skipped required check', v => { v.checks[1].state = 'skipped'; }, 'checks_not_passed'],
  ['does not allow other SHA to satisfy checks', v => { v.checks[1].sha = 'c'.repeat(40); }, 'checks_not_passed'],
  ['rejects ambiguous duplicate check evidence', v => { v.checks.push(v.checks[0]); }, 'checks_not_passed'],
];

for (const [title, change, reason] of cases) test(title, () => {
  const input = result();
  change(input);
  assert.deepEqual(mergeDecision(input), { action: 'hold', reason });
});

test('allows only the exact verified PR commit', () => {
  assert.deepEqual(mergeDecision(result()), { action: 'merge', sha: 'b'.repeat(40) });
});
