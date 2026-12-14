// The same target sets drive the Actions matrices and the gate. Keep the
// matrix values literal: they are never derived from user-supplied filenames.
export const typeTargets = ['coordination', 'dashboard', 'sdk/typescript', 'dashboard/foundation'];
export const smokeTargets = ['service', 'web', 'library', 'foundation', 'rust'];

export function matrices(impact, stage) {
  const { validate, core, areas, full } = impact;
  const service = full || areas.typescript || areas.sdk || areas['worker-smoke'] || areas.deployment || areas.images;
  const web = full || validate.dashboard;
  const foundation = full || core['foundation-web'] || core['foundation-browser'];
  const rust = full || areas.core || areas.rust || core.foundation || core.mcp || core.installer || validate.rust;
  const affected = {
    coordination: service, dashboard: web, 'sdk/typescript': foundation, 'dashboard/foundation': foundation,
    service, web, library: foundation, foundation, rust,
  };
  return {
    types: typeTargets.filter(id => affected[id]),
    smoke: stage === 'draft' ? [] : smokeTargets.filter(id => affected[id]),
  };
}

export function stageErrors(results, { stage, sha, draft, pullRequest }) {
  const errors = [];
  if (stage !== 'full' && (!pullRequest || stage !== (draft ? 'draft' : 'ready'))) return ['Invalid CI stage for this event.'];
  const { detect, validate, typecheck, smoke } = results;
  if (detect?.result !== 'success') return ['Change detection did not succeed.'];
  const coverage = stage === 'full' ? 'full' : 'sources';
  if (validate?.outputs?.inventory !== coverage) errors.push('Wrong coverage inventory for this stage.');
  let expected = { types: [], smoke: smokeTargets };
  if (stage !== 'full') {
    let plan;
    try { plan = JSON.parse(detect.outputs.plan); } catch { return ['Missing PR plan.']; }
    if (!/^[a-f0-9]{40}$/.test(sha ?? '') || plan?.ready?.tree !== sha || plan.stage !== stage) {
      return ['PR plan does not match the tested revision.'];
    }
    if (!plan.impact?.areas || !plan.impact.validate || !plan.impact.core) return ['Missing PR impact.'];
    expected = matrices(plan.impact, stage);
    for (const key of ['types', 'smoke']) {
      if (JSON.stringify(plan[key]) !== JSON.stringify(expected[key])) errors.push('Invalid ' + key + ' selection.');
    }
  }
  for (const [id, job] of [['types', typecheck], ['smoke', smoke]]) {
    const output = expected[id].length ? JSON.stringify(expected[id]) : '';
    if ((detect.outputs?.[id] ?? '') !== output) errors.push('Incorrect ' + id + ' matrix output.');
    if (job?.result !== (expected[id].length ? 'success' : 'skipped')) errors.push('Missing or unsuccessful ' + id + ' matrix.');
  }
  return errors;
}
