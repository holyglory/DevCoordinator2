import path from 'node:path';

const REPO = 'r0123456789abcdef';
const metric = measured => ({ measured, exact: measured, unknown: 0 });
const cost = tokens => ({ status: 'complete', basis: 'api_equivalent', currency: 'USD', processing_tier: 'standard', estimated_usd: (tokens / 1000000).toFixed(6), estimated_usd_micros: tokens, input_usd_micros: Math.round(tokens * .55), cached_input_usd_micros: Math.round(tokens * .1), cache_write_usd_micros: 0, output_usd_micros: Math.round(tokens * .35), input_tokens: tokens, cached_input_tokens: Math.round(tokens * .1), cache_write_tokens: 0, uncached_input_tokens: Math.round(tokens * .9), output_tokens: Math.round(tokens * .35), reasoning_tokens: Math.round(tokens * .12), model_requests: 4, priced_requests: 4, unknown_requests: 0, unknown_tokens: 0, unknown_observations: 0, rate_card_refs: ['fixture-standard@1'], matched_rate_cards: [], unavailable_reasons: {} });
const effort = tokens => ({ operations: 4, retryOperations: 1, reworkOperations: 0, providerTotalTokens: metric(tokens), activeAgentMs: metric(42000), elapsedExecutionMs: metric(60000), recordedWaitMs: metric(18000), activities: { coding: metric(tokens * .6), integration_testing: metric(tokens * .4) }, cost: cost(tokens) });
const coverage = { state: 'complete', has_gaps: false, configured_collectors: 1, available_collectors: 1, contributing_collectors: 1, unavailable_reasons: {}, database_schemas: [8], taxonomy_versions: [1] };
export function performanceFixture(operation, params, scenario = {}) {
  const end = params.window_end_ms || Date.UTC(2026, 8, 22); const start = params.window_start_ms ?? end - 86400000;
  const repo = params.repository_id || REPO;
  const makeReview = (id, revision, disposition = 'retained') => ({ reference: `${id}@${revision}`, record_id: id, revision, completed: disposition !== 'proposed', recorded_at_ms: end - revision * 1000,
    record: { version: 1, repositoryId: repo, projectId: repo, workstreamId: scenario.performanceWorkstream ? 'fixture-workstream' : null, windowStartMs: end - 86400000, windowEndMs: end - 3600000, outcomeId: 'p1111111111111101', experiment: {
      hypothesis: 'Repeated usage reads delayed the same measured workload.', alternatives: ['Read in one batch.', 'Keep separate queries.'], chosenAction: disposition === 'unchanged' ? 'Keep the existing verification workflow.' : 'Read repository usage in one batch.', disposition,
      reason: 'The same workload used fewer tokens and passed the same quality checks.', baseline: { evidenceRefs: [], interpretation: 'The baseline measures the same workload.', missingMeasurements: [] }, evidenceRefs: [], resultEvidenceRefs: [], observations: [{ kind: 'intentional_validation', interpretation: 'Required validation remains part of both measurements.', evidenceRefs: [] }], comparison: { narrative: 'The same workload completed with fewer tokens.', inputChangeReason: null }, successCriteria: 'Reduce tokens with passing quality checks.', rollbackCondition: 'Revert if quality checks fail.', scopeRepoId: repo, preservesQuality: true,
    } } });
  const usage = (total, next) => {
    const base = total / 6400000;
    const rows = [
      ['p1111111111111101', 'Faster usage queries', 'improvement', 2400000], ['p1111111111111102', 'Reliable route recovery', 'improvement', 1600000],
      ['p1111111111111103', 'Console chart improvements', 'user_feedback', 1600000], ['p1111111111111104', 'Verification coverage', 'goal', 640000],
    ].map(([outcomeId, title, kind, tokens]) => ({ outcomeId, title, kind, workstreamId: null, effort: effort(tokens * base) }));
    const activityRows = [
      ['coding', 3744000, 4],
      ['integration_testing', 2496000, 4],
      ['unknown', 160000, 1],
    ].map(([activity, tokens, operations]) => ({ activity, total_tokens: tokens * base, operations, cost: { ...cost(tokens * base), model_requests: activity === 'coding' ? 3 : activity === 'unknown' ? null : 4 } }));
    const unavailableCost = { status: 'unavailable', basis: 'api_equivalent', currency: 'USD', processing_tier: 'standard', estimated_usd_micros: null };
    if (scenario.performanceDense && !scenario.usageUnavailable) {
      const names = ['coding', 'configuration', 'repository_analysis', 'diagnosis', 'work_planning', 'research', 'test_authoring', 'integration_testing'];
      const phases = ['planning', 'implementation', 'testing', 'deployment', 'reporting'];
      activityRows.splice(0, activityRows.length, ...Array.from({ length: 40 }, (_, index) => ({ phase: phases[index % 5], activity: names[Math.floor(index / 5)], total_tokens: total / 40, operations: null, cost: unavailableCost })));
      // The final operation took time even though no provider tokens were observed.
      activityRows[38].total_tokens += activityRows[39].total_tokens;
      Object.assign(activityRows[39], { total_tokens: 0, operations: 1, timing: { active_agent_ms: metric(800) } });
      const activities = {};
      for (const row of activityRows) activities[row.activity] = { measured: (activities[row.activity]?.measured || 0) + row.total_tokens, exact: null, unknown: 0 };
      const unpricedTotal = { ...unavailableCost, model_requests: 40, unavailable_reasons: { rate_card_missing: 40 } };
      const totalEffort = { ...effort(total), operations: 80, providerTotalTokens: { measured: total, exact: null, unknown: 0 }, activities, cost: unpricedTotal };
      return { coverage: { ...coverage, state: 'partial', has_gaps: true }, totals: { total_tokens: total, model_requests: 40, tool_calls: 40, operations: 80, cost: unpricedTotal }, activities: activityRows, time: {}, tools: {}, semantics: {}, outcomes: { schemaVersion: 1, coverage: 'partial', totals: totalEffort, attributed: effort(0), unattributed: { ...totalEffort, activities: {} }, unattributedReasons: { outcome_not_declared: 80 }, rows: [], totalRows: 0, nextCursor: null, kinds: { unattributed: totalEffort.providerTotalTokens }, basis: 'Measured repository activity is available; outcome attribution and costs remain unavailable.' } };
    }
    const totals = effort(total); totals.activities = Object.fromEntries(activityRows.map(row => [row.activity, metric(row.total_tokens)]));
    return { coverage: scenario.usageUnavailable ? { ...coverage, state: 'unavailable', has_gaps: true, available_collectors: 0, unavailable_reasons: scenario.performanceRefreshPending ? { api_refresh_pending: 1 } : { mapping_unavailable: 1, query_budget_exhausted: 1 }, ...(scenario.performanceRefreshPending ? { snapshot: { refreshing: true, refresh_failed: false, updated_at_ms: null }, loading: scenario.performanceLoadingEstimate ? { state: 'reading', elapsed_ms: 90000, estimated_remaining_ms: 120000, estimate_samples: 4, estimate_basis: 'recent_comparable_source_reads' } : undefined } : {}) } : scenario.performancePublicationBacklog ? { ...coverage, sources: [{ source: 'usage-v2', contract_version: 1, format_version: 3, source_watermark: 'usage-v2:fixture:g1:w2', generated_at_ms: end, generation: 1, watermark: 2, journal_watermark: 99, watermark_at_ms: end, updated_at_ms: end, freshness: 'refreshing', pending_entries: 97, pending_corrections: 0, refresh_id: null, measured_execution_interval_sum_ms: null }], snapshot: { updated_at_ms: end, refreshing: true, refresh_failed: false, progress_completed: null, progress_total: null, progress_stage: null }, loading: null } : coverage,
      totals: { total_tokens: scenario.usageUnavailable ? null : total, cost: cost(total) }, activities: scenario.empty || scenario.usageUnavailable ? [] : activityRows, time: {}, tools: {}, semantics: {},
      outcomes: { schemaVersion: 1, coverage: scenario.usageUnavailable ? 'unavailable' : 'complete', totals: scenario.usageUnavailable ? { ...effort(0), providerTotalTokens: { measured: 0, exact: null, unknown: 1 } } : totals, attributed: effort(6240000 * base), unattributed: effort(160000 * base), unattributedReasons: { outcome_not_declared: 1 }, rows: scenario.empty || scenario.usageUnavailable ? [] : next ? rows.slice(2) : rows.slice(0, 2), totalRows: scenario.empty || scenario.usageUnavailable ? 0 : 4, nextCursor: next || scenario.empty || scenario.usageUnavailable ? null : 'fixture:2', kinds: { improvement: metric(4000000 * base), user_feedback: metric(1600000 * base), goal: metric(640000 * base), unattributed: metric(160000 * base) }, basis: 'Provider total observations are counted once. Missing attribution remains explicit.' } };
  };
  function sliceActivities(u) {
    if (!scenario.performanceDense || params.totals_only || scenario.usageUnavailable) return;
    const offset = params.outcome_cursor === 'activities-23' ? 23 : 0;
    u.activity_page = { offset, total_rows: u.activities.length };
    u.activities = offset ? u.activities.slice(offset) : u.activities.slice(0, 23);
    u.outcomes.nextCursor = offset ? null : 'activities-23';
  }
  if (operation === 'performance.overview') {
    const total = params.window_start_ms === 0 ? 32000000 : 6400000;
    const u = usage(total, !!params.outcome_cursor);
    sliceActivities(u);
    if (scenario.performanceHeadlinePending && params.totals_only && params.window_start_ms !== 0) {
      u.coverage = { ...u.coverage, state: 'partial', loading: { state: 'reading', elapsed_ms: 0 }, snapshot: { refreshing: true, updated_at_ms: end, progress_stage: 'source_read' } };
    }
    const estimate = params.totals_only ? { status: 'unavailable', basis: 'api_equivalent', currency: 'USD', processing_tier: 'standard', estimated_usd_micros: null } : u.totals.cost || cost(total);
    return { repository_id: repo, window_start_ms: start, window_end_ms: end, generated_at_ms: end,
      total_tokens: u.outcomes.totals.providerTotalTokens,
      totals: { total_tokens: total, input_tokens: total, cached_input_tokens: total * .1, output_tokens: total * .35, reasoning_tokens: total * .12, ...u.totals,
        model_requests: params.totals_only ? null : 4, tool_calls: params.totals_only ? null : 2, operations: params.totals_only ? null : 4, cost: estimate },
      cost: estimate, coverage: u.coverage, usage: params.totals_only ? null : u };
  }
  if (operation === 'performance.reviews') return { total_reviews: scenario.empty ? 12 * 0 : 12, next_before: params.before || scenario.empty ? null : 20, records: scenario.empty ? [] : params.record_id ? [{ review: makeReview(params.record_id, params.before ? 1 : 2), revision_count: 2 }] : params.before ? [{ review: makeReview('review-older', 1, 'inconclusive'), revision_count: 1 }] : [{ review: makeReview('review-new', 2), revision_count: 2 }, { review: makeReview('review-unchanged', 1, 'unchanged'), revision_count: 1 }] };
  const [id, revision] = params.reference.split('@'); const r = makeReview(id, Number(revision), id.includes('older') ? 'inconclusive' : 'retained');
  const reviewUsage = usage(1000000, !!params.outcome_cursor);
  sliceActivities(reviewUsage);
  if (scenario.performanceWorkstream) {
    const repositoryUsage = usage(6400000, !!params.outcome_cursor);
    reviewUsage.totals = repositoryUsage.totals;
    reviewUsage.activities = repositoryUsage.activities;
    if (!scenario.performanceWorkstreamCost) reviewUsage.outcomes.totals.cost = { status: 'unavailable', basis: 'api_equivalent', currency: 'USD', processing_tier: 'standard', estimated_usd_micros: null };
  }
  const efficiency = revision === '2' && id === 'review-new' ? {
    design_time_ms: { metric: 'design_time_ms', before: metric(120000), after: metric(60000), reduction: 60000, reduction_percent: 50 },
    api_cost_usd_micros: { metric: 'api_cost_usd_micros', before: metric(500000), after: metric(600001), reduction: -100001, reduction_percent: -20.0002 },
  } : null;
  if (efficiency) r.record.version = 2;
  return { review: r, usage: reviewUsage, evidence: [{ source: { kind: 'decision', reference: 'QUALITY' }, title: 'Keep verification quality', body: 'Preserve the quality checks while reducing repeated reads.', available: true }, { source: { kind: 'outcome', reference: 'p1111111111111101' }, title: 'Faster usage queries', body: '', available: true }, { source: { kind: 'run', reference: 'w1/expired-run' }, title: 'Run evidence', body: '', available: false }], comparisons: id.includes('older') ? [] : [{ source: { kind: 'usage', reference: 'fixture' }, window_start_ms: end - 3600000, window_end_ms: end, verified_improvement: true, efficiency, explanation: 'Comparable workload and passing quality evidence.', metrics: [{ metric: 'tokens', before: metric(1000000), after: metric(750000), reduction: 250000, reduction_percent: 25 }, { metric: 'active_agent_ms', before: metric(42000), after: metric(28000), reduction: 14000, reduction_percent: 100 / 3 }] }] };
}

export async function verifyPerformance({ page, daemon, check, scenario, baseUrl, output, theme, viewport }) {
  const verify = (label, pass, detail = '') => check(`Performance ${theme} ${viewport.width}: ${label}`, pass, detail);
  const errors = []; page.on('pageerror', e => errors.push(e.message));
  await page.addInitScript(() => {
    window.__performanceTokenPaint = {};
    new MutationObserver(() => {
      for (const [name, selector] of [['period', '[data-performance-period-total]'], ['lifetime', '[data-performance-lifetime]']]) {
        const value = document.querySelector(selector)?.textContent?.trim() || '';
        if (window.__performanceTokenPaint[name] == null && /^(?:≥\s*)?\d/.test(value)) window.__performanceTokenPaint[name] = performance.now();
      }
    }).observe(document, { childList: true, subtree: true, characterData: true });
  });
  daemon.setScenario(scenario);
  await page.emulateMedia({colorScheme:theme});
  await page.goto(`${baseUrl}#/performance/${REPO}`);
  await page.locator('[data-performance-history] tbody tr').first().waitFor();
  await page.waitForFunction(() => document.querySelector('[data-performance-lifetime]')?.textContent.includes('32'));
  verify('opening a repository does not start an all-repository usage scan', !daemon.calls.some(call => call.operation === 'usage.repositories'));
  const topGeometry = await page.evaluate(() => {
    const top = document.querySelector('.performance-top');
    const heading = document.querySelector('.performance-heading');
    const totals = document.querySelector('.performance-totals');
    if (!top || !heading || !totals) return null;
    const topStyle = getComputedStyle(top);
    const h = heading.getBoundingClientRect(), t = totals.getBoundingClientRect();
    return { grid: topStyle.display === 'grid', sameRow: Math.min(h.bottom, t.bottom) > Math.max(h.top, t.top) };
  });
  verify('wide header and totals share one compact band', !topGeometry?.grid || topGeometry.sameRow);
  const actionIcons = await page.locator('.performance-action-icon').evaluateAll(async icons => Promise.all(icons.map(async icon => {
    const mask = getComputedStyle(icon).maskImage;
    const match = /url\(["']?([^"')]+)["']?\)/.exec(mask);
    const label = icon.closest('button')?.getAttribute('aria-label');
    if (!match || new URL(match[1], location.href).origin !== location.origin) return { label, mask, loaded: false };
    const image = new Image();
    image.src = match[1];
    try { await image.decode(); return { label, mask, loaded: image.naturalWidth > 0 && image.naturalHeight > 0 }; }
    catch { return { label, mask, loaded: false }; }
  })));
  verify('compact date and refresh actions have real icon assets', actionIcons.length === 2 && actionIcons.every(icon => icon.label && icon.loaded), JSON.stringify(actionIcons));
  verify('outcome token heading stays readable', await page.locator('.performance-outcome-table th').filter({ hasText: 'Total tokens' }).evaluate(element => {
    if (!element.getClientRects().length) return true;
    const probe = document.createElement('span');
    probe.textContent = 'tokens';
    probe.style.cssText = `position:absolute;visibility:hidden;white-space:nowrap;font:${getComputedStyle(element).font}`;
    document.body.append(probe);
    const fits = element.clientWidth >= probe.getBoundingClientRect().width;
    probe.remove();
    return fits;
  }));
  const tokenBadge = page.locator('.performance-token-detail-button').first();
  await tokenBadge.click();
  const tokenPopover = tokenBadge.locator('..').locator('.performance-token-popover');
  const tokenPopoverText = await tokenPopover.innerText();
  verify('token detail popovers retain provider components', tokenPopoverText.includes('Cached input') && !/Cached input\s+—/.test(tokenPopoverText));
  await tokenPopover.locator('strong').click();
  await page.keyboard.press('Escape');
  verify('Escape after reading the breakdown restores focus to its total',
    await tokenPopover.isHidden() && await tokenBadge.evaluate(element => document.activeElement === element));
  if (await tokenPopover.isVisible()) await tokenBadge.click();
  await page.locator('.performance-cost-matrix tbody tr').first().waitFor();
  const tokenPopoverPlacement = element => {
    const rect = element.getBoundingClientRect();
    const points = [[rect.left + 8, rect.top + 8], [rect.right - 8, rect.top + 8], [rect.left + 8, rect.bottom - 8], [rect.right - 8, rect.bottom - 8]];
    return { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom, width: innerWidth, height: innerHeight, unclipped: points.every(([x, y]) => element.contains(document.elementFromPoint(x, y))) };
  };
  const contained = placement => placement.left >= 8 && placement.top >= 8 && placement.right <= placement.width - 8 && placement.bottom <= placement.height - 8 && placement.unclipped;
  const tokenButtons = page.locator('.performance-token-detail-button');
  const dismissed = async (button, popover) =>
    await popover.isHidden() && await button.getAttribute('aria-expanded') === 'false';
  const expectedFocus = (button, key) => button.evaluate((element, key) => {
    const target = document.activeElement;
    if (key === 'Escape') return target === element;
    return target !== element && target !== document.body && target?.matches(':focus');
  }, key);
  // Exercise the fixed-position fallback on the same real control before it enters the top layer.
  const fallbackTotal = page.locator('[data-performance-period-total]');
  const fallbackButton = fallbackTotal.locator('.performance-token-detail-button');
  const fallbackPanel = fallbackTotal.locator('.performance-token-popover');
  await fallbackPanel.evaluate(panel => Object.defineProperty(panel, 'showPopover', { configurable: true, value: undefined }));
  try {
    await fallbackButton.press('Enter');
    const opened = await fallbackPanel.isVisible() && await fallbackPanel.getAttribute('popover') === null;
    await page.keyboard.press('Escape');
    verify('Escape dismisses details without native popover support', opened && await dismissed(fallbackButton, fallbackPanel)
      && await expectedFocus(fallbackButton, 'Escape'));
  } finally {
    await fallbackPanel.evaluate(panel => { delete panel.showPopover; });
  }
  for (let index = 0; index < await tokenButtons.count(); index++) {
    const button = tokenButtons.nth(index);
    const label = await button.getAttribute('aria-label');
    await button.evaluate(element => element.scrollIntoView({ block: 'end', inline: 'nearest' }));
    await button.click();
    const popover = button.locator('..').locator('.performance-token-popover');
    const placement = await popover.evaluate(tokenPopoverPlacement);
    verify(`token popover ${index + 1} fits the viewport after scrolling: ${label}`, contained(placement), JSON.stringify(placement));
    if (viewport.width === 390 && label.includes('All recorded total')) await page.screenshot({ path: path.join(output, `performance-${theme}-390-lifetime-popover.png`) });
    await page.evaluate(() => window.scrollBy(0, -80));
    await button.evaluate(element => element.closest('.tablewrap')?.scrollBy({ left: 80 }));
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(resolve)));
    const scrolled = await popover.evaluate(tokenPopoverPlacement);
    verify(`open token popover ${index + 1} stays contained while scrolling: ${label}`, contained(scrolled), JSON.stringify(scrolled));
    await button.click();
    verify(`clicking token total ${index + 1} again closes its breakdown`, await dismissed(button, popover));
    for (const key of ['Escape', 'Tab', 'Shift+Tab']) {
      await button.press(key === 'Shift+Tab' ? 'Space' : 'Enter');
      const opened = await popover.isVisible() && await button.getAttribute('aria-expanded') === 'true';
      await page.keyboard.press(key);
      verify(`${key} dismisses token breakdown ${index + 1} with the expected focus`,
        opened && await dismissed(button, popover) && await expectedFocus(button, key));
      if (await popover.isVisible()) await button.click();
    }
  }
  daemon.setScenario({ ...scenario, performancePublicationBacklog: true });
  await page.reload();
  await page.locator('.performance-cost-matrix tbody tr').first().waitFor();
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  verify('publication backlog does not restart completed source reads', !daemon.calls.some(call => call.operation === 'performance.overview' && call.params.wait_for_refresh));
  verify('published measurements clear the read progress despite a publication backlog', await page.locator('[data-usage-loading]').isHidden() && (await page.locator('[data-performance-period-total]').innerText()).includes('6.4'));
  verify('completed publication backlog does not claim the page is still updating', !/loading|updating/i.test(await page.locator('[data-performance-coverage]').innerText()));
  daemon.setScenario({ ...scenario, performanceHeadlinePending: true });
  await page.reload();
  await page.locator('.performance-cost-matrix tbody tr').first().waitFor();
  await page.waitForTimeout(1100);
  verify('completed rich data retires superseded period-headline progress', await page.locator('[data-usage-loading]').isHidden());
  daemon.setScenario({ ...scenario, performanceHoldDetails: true });
  await page.reload();
  const headlinesReady = await page.waitForFunction(() => document.querySelector('[data-performance-period-total]')?.textContent.includes('6.4') && document.querySelector('[data-performance-lifetime]')?.textContent.includes('32'), null, { timeout: 5000 }).then(() => true, () => false);
  const headlinePaint = await page.evaluate(() => window.__performanceTokenPaint);
  verify('period and lifetime headlines paint within one second while rich detail is held', headlinesReady && headlinePaint.period < 1000 && headlinePaint.lifetime < 1000, JSON.stringify(headlinePaint));
  const tokenReads = daemon.calls.filter(call => call.operation === 'performance.overview');
  verify('both lightweight summaries start before any rich read', tokenReads.length >= 2 && tokenReads[0].params.totals_only === true && tokenReads[1].params.totals_only === true && new Set(tokenReads.slice(0, 2).map(call => call.params.window_start_ms === 0 ? 'lifetime' : 'period')).size === 2);
  if (headlinesReady) {
    await page.locator('[data-performance-period-total] .performance-token-detail-button').click();
    verify('headline popover retains measured components before details finish', (await page.locator('[data-performance-period-total] .performance-token-popover').innerText()).includes('640,000'));
    verify('unmeasured headline cost stays loading while the rich read is pending', (await page.locator('[data-performance-period-cost]').innerText()).includes('Loading'));
  }
  daemon.releaseDelayed();
  await page.locator('.performance-cost-matrix tbody tr').first().waitFor();
  if (headlinesReady) {
    verify('open token details remain usable when rich data arrives', await page.locator('[data-performance-period-total] .performance-token-popover').isVisible() && await page.locator('[data-performance-period-total] button').evaluate(element => document.activeElement === element));
    await page.keyboard.press('Escape');
    const refreshed = page.locator('[data-performance-period-total] button');
    verify('Escape dismisses refreshed token details and leaves the new total focused',
      await dismissed(refreshed, page.locator('[data-performance-period-total] .performance-token-popover')) && await expectedFocus(refreshed, 'Escape'));
  }
  daemon.setScenario({ ...scenario, performanceDetailsError: true });
  await page.reload();
  await page.locator('[data-performance-charts] [role=alert]').waitFor();
  verify('failed detail read retains both measured headline totals and components', (await page.locator('[data-performance-period-total]').innerText()).includes('6.4') && (await page.locator('[data-performance-lifetime]').innerText()).includes('32') && await page.locator('[data-performance-period-total] .performance-token-detail-button').count() === 1);
  daemon.setScenario(scenario);
  await page.locator('[data-performance-charts] button').click();
  await page.locator('.performance-cost-matrix tbody tr').first().waitFor();
  verify('detail retry restores measurements without losing the summary', (await page.locator('[data-performance-period-total]').innerText()).includes('6.4') && (await page.locator('[data-performance-period-cost]').innerText()).includes('$'));
  daemon.setScenario({ ...scenario, delayMs: 1600, delayOperations: ['performance.overview'] });
  await page.goto('about:blank');
  const delayedTokenRequest = page.waitForRequest(request => request.url().endsWith('/performance.overview'));
  await page.goto(`${baseUrl}#/performance/${REPO}`);
  await delayedTokenRequest;
  await page.locator('[data-usage-loading]').waitFor({ state: 'visible', timeout: 5000 });
  verify('slow token reads show inline progress after one second', await page.locator('[data-usage-loading]').isVisible() && (await page.locator('[data-usage-loading]').innerText()).includes('Loading token usage'));
  daemon.releaseDelayed();
  await page.waitForFunction(() => document.querySelector('[data-performance-period-total]')?.textContent.includes('6.4'), null, { timeout: 15000 });
  verify('inline progress clears after token measurements complete', await page.locator('[data-usage-loading]').isHidden());
  daemon.setScenario({ ...scenario, performancePendingByWindow: true, performanceLoadingEstimate: true, performanceHoldPending: true });
  await page.goto('about:blank');
  await page.goto(`${baseUrl}#/performance/${REPO}`);
  await page.waitForFunction(() => document.querySelector('[data-performance-coverage]')?.textContent.includes('Loading usage'));
  await page.locator('[data-usage-loading]').waitFor({ state: 'visible', timeout: 5000 });
  verify('pending measurements show an evidence-based remaining-time estimate', await page.locator('[data-usage-loading]').isVisible() && (await page.locator('[data-usage-loading]').innerText()).includes('Estimated remaining: about 2 min'));
  verify('pending measurements do not claim unavailable or empty data', (await page.locator('[data-performance-charts]').innerText()).includes('Loading token breakdowns') && (await page.locator('[data-performance-outcomes]').innerText()).includes('Loading outcomes') && (await page.locator('[data-performance-period-total]').innerText()).includes('Loading') && (await page.locator('[data-performance-lifetime]').innerText()).includes('Loading'));
  const initialQueries = daemon.calls.filter(call => call.operation === 'performance.overview').map(call => call.params);
  const initialWindow = initialQueries.find(params => params.window_start_ms !== 0), initialLifetime = initialQueries.find(params => params.window_start_ms === 0);
  const routeWindow = new URLSearchParams(page.url().split('?')[1]);
  verify('ordinary repository URL retains exact query anchors before completion', Number(routeWindow.get('from')) === initialWindow.window_start_ms && Number(routeWindow.get('to')) === initialWindow.window_end_ms && Number(routeWindow.get('recordedTo')) === initialLifetime.window_end_ms);
  daemon.releaseDelayed();
  await page.waitForFunction(() => document.querySelector('[data-performance-period-total]')?.textContent.includes('6.4') && document.querySelector('[data-performance-lifetime]')?.textContent.includes('32'), null, { timeout: 15000 });
  const reloadPeriod = page.waitForRequest(request => request.url().endsWith('/performance.overview') && !request.postDataJSON().totals_only);
  const reloadLifetime = page.waitForRequest(request => request.url().endsWith('/performance.overview') && request.postDataJSON().window_start_ms === 0);
  await page.reload();
  const afterPeriod = (await reloadPeriod).postDataJSON(), afterLifetime = (await reloadLifetime).postDataJSON();
  verify('reload reuses the completed period and lifetime queries', afterPeriod.window_start_ms === initialWindow.window_start_ms && afterPeriod.window_end_ms === initialWindow.window_end_ms && afterLifetime.window_end_ms === initialLifetime.window_end_ms);
  await page.waitForFunction(() => document.querySelector('[data-performance-period-total]')?.textContent.includes('6.4') && document.querySelector('[data-performance-lifetime]')?.textContent.includes('32'), null, { timeout: 15000 });
  const refreshRequest = page.waitForRequest(request => request.url().endsWith('/performance.overview') && !request.postDataJSON().totals_only);
  await page.locator('[data-performance-refresh]').click();
  const refreshed = (await refreshRequest).postDataJSON();
  verify('explicit refresh advances the selected relative window', refreshed.window_end_ms > afterPeriod.window_end_ms && refreshed.window_end_ms - refreshed.window_start_ms === 7 * 86400000);
  daemon.setScenario({ ...scenario, performancePendingOnce: true });
  await page.reload();
  await page.locator('[data-performance-history] tbody tr').first().waitFor();
  await page.waitForFunction(() => document.querySelector('[data-performance-period-total]')?.textContent.includes('6.4'), null, { timeout: 15000 });
  await page.waitForFunction(() => document.querySelector('[data-performance-lifetime]')?.textContent.includes('32'), null, { timeout: 15000 });
  const firstResultPaint = await page.evaluate(() => window.__performanceTokenPaint);
  verify('already-completed initial reads paint both totals within one second', firstResultPaint.period < 1000 && firstResultPaint.lifetime < 1000, JSON.stringify(firstResultPaint));
  await page.locator('.performance-cost-matrix tbody tr').first().waitFor();
  verify('pending overview refresh eventually paints measured tokens', (await page.locator('[data-performance-period-total]').innerText()).includes('6.4') && daemon.calls.filter(call => call.operation === 'performance.overview' && !call.params.totals_only).length >= 2);
  verify('pending overview refresh replaces unavailable coverage and populates charts and outcomes', !(await page.locator('[data-performance-coverage]').innerText()).includes('unavailable') && await page.locator('.performance-distribution').count() === 2 && (await page.locator('[data-performance-outcomes]').innerText()).includes('Faster usage queries'));
  verify('pending lifetime refresh paints all recorded tokens', (await page.locator('[data-performance-lifetime]').innerText()).includes('32') && daemon.calls.filter(call => call.operation === 'performance.overview' && call.params.totals_only).length >= 2);
  await page.locator('[data-performance-select]').first().click();
  await page.locator('[data-performance-reader] .performance-gain').first().waitFor();
  await page.locator('[data-performance-overview]').click();
  await page.waitForFunction(() => document.querySelector('[data-performance-scope-title]')?.textContent.includes('Overview usage') && document.querySelector('main')?.style.minHeight === '');
  verify('returning to a refreshed overview keeps its measured headline', (await page.locator('[data-performance-period-total]').innerText()).includes('6.4'));
  daemon.setScenario({ ...scenario, performanceDetailsPending: true });
  await page.reload();
  await page.waitForFunction(() => document.querySelector('[data-performance-coverage]')?.textContent.includes('Loading usage'));
  await page.locator('[data-performance-select]').first().click();
  await page.locator('[data-performance-reader] .performance-gain').first().waitFor();
  daemon.releaseDelayed();
  await page.locator('[data-performance-overview]').click();
  await page.waitForFunction(() => document.querySelector('[data-performance-scope-title]')?.textContent === 'Overview usage' && document.querySelector('[data-performance-period-total]')?.textContent.includes('6.4'));
  const recoveredOverview = await page.locator('.performance-cost-matrix tbody tr').first().waitFor({ timeout: 2000 }).then(() => true, () => false);
  verify('returning after pending details complete uses fresh measurements instead of saved loading', recoveredOverview && (await page.locator('[data-performance-outcomes]').innerText()).includes('Faster usage queries'));
  daemon.setScenario({ ...scenario, performanceDense: true });
  await page.locator('[data-performance-refresh]').click();
  await page.locator('.performance-cost-matrix tbody tr').nth(39).waitFor();
  verify('activity continuation is automatic even with no outcome rows', daemon.calls.some(call => call.operation === 'performance.overview' && call.params.outcome_cursor === 'activities-23'));
  verify('large activity matrix keeps every measured row and explains missing prices', await page.locator('.performance-cost-matrix tbody tr').count() === 40 && (await page.locator('[data-performance-period-cost]').innerText()) === 'No matching rates');
  verify('zero-token effort survives pagination', (await page.locator('.performance-cost-matrix tbody tr').last().innerText()).includes('Integration testing · Reporting'));
  verify('missing activity counts stay visibly unknown', (await page.locator('.performance-cost-matrix tbody tr td:nth-child(4)').allTextContents()).every(text => text === 'Not recorded'));
  verify('activity cost status is labelled as cost data with an explicit reason', (await page.locator('.performance-cost-matrix th').allTextContents()).at(-1) === 'Cost data' && (await page.locator('.performance-cost-matrix tbody tr td:nth-child(5)').allTextContents()).every(text => text === 'No cost breakdown') && (await page.locator('[data-performance-cost-note]').textContent()) === 'Token counts are recorded; matching model prices are missing.');
  const denseHeader = await page.locator('.performance-top').evaluate(node => ({ height: node.getBoundingClientRect().height, width: node.getBoundingClientRect().width }));
  verify('unknown prices do not create a tall empty desktop header', denseHeader.width < 1000 || denseHeader.height <= 100, JSON.stringify(denseHeader));
  const legends = page.locator('.performance-legend');
  const overflow = await legends.evaluateAll(charts => charts.flatMap(chart => {
    const bounds = chart.getBoundingClientRect();
    return [...chart.children].filter(item => {
      const box = item.getBoundingClientRect();
      const range = document.createRange();
      range.selectNodeContents(item);
      return [...range.getClientRects()].some(rect =>
        rect.left < Math.max(box.left, bounds.left) - 1 || rect.right > Math.min(box.right, bounds.right) + 1);
    }).map(item => item.innerText);
  }));
  verify('both chart legends fit their labels and remaining activity count',
    await legends.count() === 2 && (await legends.first().innerText()).includes('3 more activities') && !overflow.length, JSON.stringify(overflow));
  verify('same activity in different phases is distinguishable', (await page.locator('.performance-cost-matrix').innerText()).includes('Coding · Planning') && (await page.locator('.performance-cost-matrix').innerText()).includes('Coding · Implementation'));
  daemon.setScenario(scenario);
  await page.reload();
  await page.locator('[data-performance-history] tbody tr').first().waitFor();
  await page.waitForFunction(() => document.querySelector('[data-performance-lifetime]')?.textContent.includes('32'));
  verify('Performance is active inside the selected project’s Work group', await page.locator('[data-project-view="performance"][aria-current="page"]').innerText() === 'Performance' && new URLSearchParams(new URL(page.url()).hash.split('?')[1]).get('repository') === REPO);
  verify('overall and period totals are distinct', (await page.locator('[data-performance-lifetime]').innerText()).includes('32') && (await page.locator('[data-performance-period-total]').innerText()).includes('6.4'));
  await page.locator('[data-performance-period-total] .performance-token-detail-button').click();
  verify('period total opens measured token breakdown', await page.locator('[data-performance-period-total] .performance-token-popover').isVisible() && (await page.locator('[data-performance-period-total] .performance-token-popover').innerText()).includes('Cached input'));
  await page.locator('[data-performance-period-total] .performance-token-detail-button').click();
  await page.locator('.performance-cost-matrix tbody tr').first().waitFor();
  verify('both grouping charts and outcome composition are visible', await page.locator('.performance-distribution').count() === 2 && await page.locator('.performance-outcome-table .performance-stack').count() === 3);
  for (const chart of await page.locator('.performance-distribution').all()) {
    const group = chart.locator('.performance-legend .performance-token-detail').first();
    if (await group.count()) {
      await group.locator('button').click();
      const details = await group.locator('.performance-token-popover').innerText();
      verify('group details show same-scope provider components when supplied', details.includes('Cached input') && !/Cached input\s+—/.test(details));
      await group.locator('button').click();
    } else verify('group details omit unavailable component popovers', true);
  }
  verify('cost matrix shows API-equivalent estimates', await page.locator('.performance-cost-matrix').count() === 1 && (await page.locator('.performance-cost-matrix').innerText()).includes('API-equivalent USD'));
  verify('activity request counts use measured requests and retain unavailable counts', await page.locator('.performance-cost-matrix tbody tr').first().locator('td').nth(3).textContent() === '3' && await page.locator('.performance-cost-matrix tbody tr').nth(2).locator('td').nth(3).textContent() === 'Not recorded');
  await page.locator('.performance-exact summary').first().click();
  verify('exact values can be read without color', (await page.locator('.performance-exact[open]').innerText()).includes('3,744,000'));
  await page.locator('.performance-exact summary').first().click();
  await page.locator('[data-performance-outcomes-more] button').click();
  await page.locator('.performance-outcome-table tbody tr').filter({ hasText: 'Verification coverage' }).waitFor();
  verify('outcome pagination keeps full totals', (await page.locator('.performance-outcome-table tfoot').innerText()).includes('6.4') && await page.locator('.performance-outcome-table tbody tr').count() === 5);
  await page.locator('[data-performance-select]').first().click();
  await page.locator('[data-performance-reader] .performance-gain').first().waitFor();
  verify('selecting review changes only scoped usage', (await page.locator('[data-performance-scope-total]').innerText()).includes('1M') && (await page.locator('[data-performance-period-total]').innerText()).includes('6.4') && (await page.locator('[data-performance-lifetime]').innerText()).includes('32'));
  verify('comparison and rationale are present', (await page.locator('[data-performance-reader]').innerText()).includes('25.0%') && (await page.locator('[data-performance-reader]').innerText()).includes('Alternatives considered'));
  const compared = page.locator('[data-performance-reader] .performance-metric');
  verify('time to outcome and official price lead the comparison even when cost increases',
    (await compared.locator('h4').allTextContents()).slice(0, 3).join('|') === 'Time to verified outcome|API-equivalent cost|Tokens'
    && (await compared.nth(1).innerText()).includes('$0.600001') && (await compared.nth(1).innerText()).includes('Increase'));
  verify('review selection moves focus to its reader', await page.locator('[data-performance-reader]').evaluate(e => document.activeElement === e));
  daemon.setScenario({ ...scenario, performanceReviewPendingOnce: true, performanceHoldPending: true });
  await page.reload();
  await page.waitForFunction(() => document.querySelector('[data-performance-coverage]')?.textContent.includes('Loading usage'));
  verify('pending selected review keeps its decision and honest loading state', (await page.locator('[data-performance-reader]').innerText()).includes('Decision') && (await page.locator('[data-performance-charts]').innerText()).includes('Loading token breakdowns') && (await page.locator('[data-performance-outcomes]').innerText()).includes('Loading outcomes'));
  daemon.releaseDelayed();
  await page.waitForFunction(() => document.querySelector('[data-performance-scope-total] .performance-token-detail-button')?.textContent.includes('1M'), null, { timeout: 15000 });
  verify('selected review receives its completed measurements without reload', await page.locator('.performance-cost-matrix tbody tr').count() === 3 && daemon.calls.filter(call => call.operation === 'performance.review').length >= 2);
  daemon.setScenario({ ...scenario, performanceWorkstream: true });
  await page.reload();
  await page.locator('[data-performance-reader] .performance-gain').first().waitFor();
  verify('workstream review keeps scoped totals without a repository activity table', (await page.locator('[data-performance-scope-total]').innerText()).includes('1M') && await page.locator('.performance-cost-matrix').count() === 0);
  for (const selector of ['[data-performance-scope-total]', '.performance-distribution .performance-section-head strong', '.performance-outcome-table tfoot']) {
    const detail = page.locator(selector).first().locator('.performance-token-detail');
    verify('workstream totals omit unavailable component popovers', await detail.count() === 0);
  }
  await page.locator('[data-performance-outcomes-more] button').click();
  await page.locator('.performance-outcome-table tbody tr').filter({ hasText: 'Verification coverage' }).waitFor();
  verify('workstream outcome pagination preserves the scoped view', await page.locator('.performance-cost-matrix').count() === 0 && (await page.locator('.performance-outcome-table tfoot').innerText()).includes('1M'));
  daemon.setScenario({ ...scenario, performanceWorkstream: true, performanceWorkstreamCost: true });
  await page.reload();
  await page.locator('[data-performance-reader] .performance-gain').first().waitFor();
  await page.locator('[data-performance-scope-total] button').click();
  verify('available workstream component detail retains its own measured values', await page.locator('[data-performance-scope-total] dd').first().innerText() === '1,000,000');
  await page.locator('[data-performance-scope-total] button').click();
  daemon.setScenario(scenario);
  await page.reload();
  await page.locator('[data-performance-reader] .performance-gain').first().waitFor();
  verify('repository-wide review retains its activity table', await page.locator('.performance-cost-matrix tbody tr').count() === 3);
  await page.locator('[data-performance-revisions] summary').click();
  await page.locator('[data-performance-revision-more] button').click();
  await page.locator('[data-performance-revision-list] a').filter({ hasText: 'Revision 1' }).click();
  await page.waitForFunction(() => document.querySelector('[data-performance-reader]')?.textContent.includes('Revision 1'));
  verify('older immutable revision can be opened', page.url().includes('review-new%401'));
  await page.reload(); await page.locator('[data-performance-reader] .performance-gain').first().waitFor();
  verify('reload preserves exact review and overview dates', page.url().includes('review-new%401') && page.url().includes('from='));
  await page.locator('[data-performance-overview]').click();
  await page.waitForFunction(() => document.querySelector('[data-performance-scope-title]')?.textContent === 'Overview usage');
  await page.locator('[data-performance-history-more] button').click();
  await page.locator('[data-performance-select="review-older@1"]').click();
  await page.waitForFunction(() => document.querySelector('[data-performance-reader]')?.textContent.includes('No verified before-and-after'));
  verify('inconclusive review has no fabricated gain', await page.locator('[data-performance-reader] .performance-gain').count() === 0);
  await page.locator('[data-performance-range="30d"]').click();
  await page.waitForFunction(() => document.querySelector('[data-performance-range="30d"]')?.getAttribute('aria-pressed') === 'true');
  verify('range change returns to overview', !page.url().includes('review='));
  const selectedTo = Number(new URLSearchParams(page.url().split('?')[1]).get('to'));
  const selectedRefresh = page.waitForRequest(request => request.url().endsWith('/performance.overview') && !request.postDataJSON().totals_only && request.postDataJSON().window_end_ms > selectedTo);
  await page.locator('[data-performance-refresh]').click();
  const selectedParams = (await selectedRefresh).postDataJSON();
  verify('refresh advances an explicitly routed relative range', selectedParams.window_end_ms > selectedTo && selectedParams.window_end_ms - selectedParams.window_start_ms === 30 * 86400000);
  await page.locator('[data-performance-history] tbody tr').first().waitFor();
  await page.locator('[data-performance-custom-open]').click();
  await page.waitForFunction(() => document.activeElement?.matches('.performance-date-dialog input[name=from]'));
  verify('custom dates receive focus in the viewport', await page.locator('.performance-date-dialog input[name=from]').evaluate(e => document.activeElement===e && e.getBoundingClientRect().left >= 0));
  await page.keyboard.press('Escape');
  verify('cancel dates restores the trigger', await page.locator('[data-performance-custom-open]').evaluate(e=>document.activeElement===e) && !await page.locator('.performance-date-dialog').evaluate(e=>e.open));
  await page.locator('[data-performance-custom-open]').click();
  await page.locator('.performance-date-dialog input[name=from]').fill('2026-09-10');
  await page.locator('.performance-date-dialog input[name=to]').fill('2026-09-12');
  const customResponse = page.waitForResponse(response => response.url().endsWith('/performance.overview') && response.request().postDataJSON().window_start_ms === Date.UTC(2026, 8, 10));
  await page.locator('.performance-date-dialog button[type=submit]').click();
  await customResponse;
  await page.waitForFunction(() => location.hash.includes('range=custom'));
  verify('custom range uses UTC boundaries', daemon.calls.some(call => call.operation === 'performance.overview' && call.params.window_start_ms === Date.UTC(2026, 8, 10) && call.params.window_end_ms === Date.UTC(2026, 8, 13)));
  const customRefresh = page.waitForRequest(request => request.url().endsWith('/performance.overview') && !request.postDataJSON().totals_only);
  await page.locator('[data-performance-refresh]').click();
  const customParams = (await customRefresh).postDataJSON();
  verify('refresh keeps explicit custom boundaries', customParams.window_start_ms === Date.UTC(2026, 8, 10) && customParams.window_end_ms === Date.UTC(2026, 8, 13));
  await page.locator('[data-performance-history] tbody tr').first().waitFor();
  await page.locator('[data-performance-select]').first().click(); await page.locator('[data-performance-reader] .performance-gain').first().waitFor();
  await page.screenshot({ path: path.join(output, `performance-${theme}-${viewport.width}.png`), fullPage: true });
  if (viewport.width <= 600) verify('outcome names retain a readable column', (await page.locator('.performance-outcome-table tbody tr td:first-child').first().boundingBox()).width >= 160);
  verify('no document horizontal overflow', await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
  verify('page has no JavaScript errors', errors.length === 0, errors.join('; '));
  await page.locator('[data-performance-reader] summary').filter({ hasText: 'Evidence and measurement' }).click();
  verify('expired evidence has no active link', await page.locator('.performance-evidence li').filter({ hasText: 'Evidence unavailable' }).locator('a').count() === 0);
  await page.locator('.performance-evidence a').filter({ hasText: 'Faster usage queries' }).click(); await page.locator('.plan-context').waitFor();
  verify('outcome link preserves exact task', page.url().includes('task=p1111111111111101'));
  await page.goto(baseUrl+'#/performance/r2');
  await page.locator('[data-performance-history] tbody tr').first().waitFor();
  verify('repository switch scopes the reads', daemon.calls.some(call => call.operation==='performance.reviews' && call.params.repository_id==='r2'));
  let failed=false;
  await page.route('**/api/v3/performance.overview',route=>{const params=route.request().postDataJSON();if(!params.totals_only && !failed){failed=true;return route.fulfill({status:503,contentType:'application/json',body:JSON.stringify({ok:false,error:{code:'unavailable',message:'Fixture measurements unavailable'}})});}return route.continue();});
  await page.locator('[data-performance-refresh]').click();
  await page.locator('[data-performance-charts] [role=alert]').waitFor();
  await page.locator('[data-performance-history] tbody tr').first().waitFor();
  verify('measurement failure preserves review browsing', await page.locator('[data-performance-history] tbody tr').count()===2 && (await page.locator('[data-performance-outcomes]').innerText()).includes('could not be loaded'));
  await page.locator('[data-performance-charts] button').click();
  await page.locator('.performance-distribution').first().waitFor();
  verify('failed measurements can recover', await page.locator('.performance-distribution').count()===2);
  await page.unroute('**/api/v3/performance.overview');
  daemon.setScenario({...scenario,usageUnavailable:true});
  await page.locator('[data-performance-refresh]').click();
  await page.waitForFunction(()=>document.querySelector('[data-performance-charts]')?.textContent.includes('Token measurements are unavailable'));
  verify('query failures are not mislabeled as missing setup', (await page.locator('[data-performance-coverage]').innerText()).includes('Usage data unavailable'));
  verify('unavailable measurements do not become zero totals', await page.locator('[data-performance-period-total]').innerText()==='—' && await page.locator('[data-performance-history] tbody tr').count()===2);
  daemon.setScenario({...scenario, usageUnavailable: true, performanceRefreshPending: true});
  await page.locator('[data-performance-refresh]').click();
  await page.waitForFunction(() => document.querySelector('[data-performance-coverage]')?.textContent.includes('Loading usage'));
  verify('pending source reads remain loading while review browsing stays available', (await page.locator('[data-performance-coverage]').innerText()).includes('Loading usage') && await page.locator('[data-performance-history] tbody tr').count() === 2);
  await page.locator('[data-performance-select]').first().click();
  const pendingDecision = await page.locator('[data-performance-reader] .performance-comparison').waitFor({ timeout: 3000 }).then(() => true, () => false);
  verify('stored review decision remains readable while both headline sources are pending', pendingDecision && (await page.locator('[data-performance-reader]').innerText()).includes('Decision'));
  daemon.setScenario({...scenario,empty:true});
  await page.locator('[data-performance-refresh]').click();
  await page.waitForFunction(()=>document.querySelector('[data-performance-history]')?.textContent.includes('No performance reviews'));
  verify('empty review history is explicit', await page.locator('[data-performance-count]').innerText()==='0');
  daemon.setScenario({...scenario,admin:false,denied:true});
  await page.reload(); await page.locator('main .notice').waitFor();
  verify('review information stays administrator-only', (await page.locator('main .notice').innerText()).includes('Administrator access'));

}
