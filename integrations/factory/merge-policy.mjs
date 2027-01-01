// All inputs are trusted controller observations, never request text or agent output.
const sha = /^[a-f0-9]{40}$/;
const hold = reason => ({ action: 'hold', reason });

export function mergeDecision({ policy, tested, pull, checks } = {}) {
  if (policy?.admitted !== 'after_tests' || policy.current !== 'after_tests') return hold('manual');
  if (tested?.passed !== true) return hold('tests_not_passed');
  if (!pull || !Number.isSafeInteger(tested.number) || tested.number < 1 || pull.number !== tested.number ||
      !['repository', 'base', 'head'].every(key =>
        typeof tested[key] === 'string' && tested[key] !== '' && tested[key] === pull[key])) {
    return hold('target_mismatch');
  }
  if (![tested.headSha, tested.baseSha].every(value => typeof value === 'string' && sha.test(value))) {
    return hold('invalid_revision');
  }
  // A GitHub merge write must still pass this exact head SHA; the provider enforces branch rules.
  if (pull.headSha !== tested.headSha) return hold('head_changed');
  if (pull.baseSha !== tested.baseSha) return hold('base_changed');
  if (pull.state !== 'open' || pull.draft !== false || pull.mergeable !== true) return hold('not_mergeable');
  const required = policy.requiredChecks;
  if (!Array.isArray(required) || required.length === 0 ||
      !required.every(name => typeof name === 'string' && name.trim() === name && name.length !== 0) ||
      new Set(required).size !== required.length) return hold('invalid_required_checks');
  if (!Array.isArray(checks) || !required.every(name => {
    const observed = checks.filter(check => check?.name === name && check.sha === tested.headSha);
    return observed.length === 1 && observed[0].state === 'success';
  })) return hold('checks_not_passed');
  return { action: 'merge', sha: tested.headSha };
}
