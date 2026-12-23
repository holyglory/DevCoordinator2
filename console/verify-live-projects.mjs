// The native self-validation runner supplies the actual project/branch IDs.
// This observes the installed Console; it never creates disposable live copies.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
import {createRequire} from 'node:module';

export function hasFreshGithubObservation(repository, now=Date.now()) {
  const observation=repository.github_observation;
  const observed=Date.parse(observation?.last_success||'');
  // A queued/running refresh may coexist with a still-valid complete remote
  // snapshot. `last_success` proves the snapshot age; the state remains
  // `refreshing` so callers can disclose that a newer observation is pending.
  return Boolean(repository.github_url && ['fresh','refreshing'].includes(observation?.state) && observation.job_id && Number.isFinite(observed) && observed<=now && now-observed<=10*60*1000);
}

// Exercise the installed page without submitting changes. Only return named
// checks. Routing rules, catalog entries and repository names stay in memory.
export async function verifyAgentSettingsJourney({page, base, repository, read, check}) {
  const ready = page.locator('main:not([aria-busy]) .agent-capability .agent-status.ok');
  const picker = page.locator('#agent-repository');
  const editor = page.locator('.agent-settings-page:not([inert])');
  const values = select => select.locator('option:not(:disabled)').evaluateAll(options =>
    options.map(option => option.value).filter(Boolean).sort());
  let writes = 0, errors = 0;
  const guard = route => {
    const operation = new URL(route.request().url()).pathname.split('/').pop();
    if (operation === 'agent.settings.get' || operation === 'agent.runtime.settings.get') return route.continue();
    writes++;
    return route.abort();
  };
  const failed = () => { errors++; };
  page.on('pageerror',failed);
  await page.route('**/api/v3/agent.*',guard);
  try {
    // The global selector opens on the saved Telegram provider. Inspect
    // Codex without ever submitting a provider change, including on reload.
    const chooseCatalog = async () => {
      const harness = editor.locator('#agent-harness');
      if (await harness.inputValue() !== 'codex') {
        await harness.selectOption('codex');
        await page.waitForFunction(() => document.activeElement?.id === 'agent-harness'
          && document.activeElement.value === 'codex');
      }
      await ready.waitFor({timeout:105000});
    };
    const [runtimeResponse] = await Promise.all([
      page.waitForResponse(r => new URL(r.url()).pathname === '/api/v3/agent.runtime.settings.get'),
      page.goto(new URL('#/admin?settings=agents',base).href),
    ]);
    const runtime = (await runtimeResponse.json()).data;
    await editor.locator('#telegram-model').waitFor();
    check('Telegram displays the saved provider and model',
      await editor.locator('#agent-harness').inputValue() === runtime.provider &&
      await editor.locator('#telegram-model').inputValue() === (runtime.model || ''));
    const telegramEffort = editor.locator('#telegram-effort');
    check('Telegram shows the matching reasoning choice and starts without an edit',
      (runtime.provider === 'antigravity' ? await telegramEffort.count() === 0 :
        await telegramEffort.inputValue() === (runtime.effort || '')) &&
      await editor.locator('#telegram-save').isDisabled());
    await chooseCatalog();
    const global = {scope:'global',harness:'codex'};
    const current = await read(global);
    const catalog = current.capabilities;
    check('Fresh catalog offers current model and effort pairs',
      catalog.fresh && catalog.expires_at_ms > Date.now() && catalog.models.length > 0 && catalog.pairs.length > 0);
    const matches = data => editor.evaluate((scope,{roles,rules}) => {
      const shown = [...scope.querySelectorAll('[data-agent-role]')];
      const active = roles.filter(role => !role.retired);
      const text = window.DevCoordinatorI18n.t;
      return active.length > 0 && active.length === shown.length && active.every(role => {
        const row = shown.find(node => node.dataset.agentRole === role.role_id);
        const rule = rules.find(r => r.role_id === role.role_id);
        if (!row || !rule) return false;
        return row.querySelector('strong').textContent === role.title &&
          row.querySelector('[data-agent-action]').value === rule.action &&
          row.querySelector('[data-agent-model]').value === (rule.model || '') &&
          row.querySelector('[data-agent-effort]').value === (rule.effort || '') &&
          row.lastElementChild.textContent === text(rule.inherited ? 'common.agent_global_default' : 'common.agent_this_scope');
      });
    }, {roles:data.roles,rules:data.rules});
    check('Global matrix shows each current role and saved rule',
      await page.locator('#agent-harness').inputValue() === 'codex' && await matches(current));
    const first = editor.locator('[data-agent-role]').first();
    const model = first.locator('[data-agent-model]');
    const effort = first.locator('[data-agent-effort]');
    check('Enabled models match the entire current catalog',
      JSON.stringify(await values(model)) === JSON.stringify([...catalog.models].sort()));
    let pairsMatch = true;
    for (const id of catalog.models) {
      await model.selectOption(id);
      const expected = catalog.pairs.filter(pair => pair.model === id).map(pair => pair.effort).sort();
      if (JSON.stringify(await values(effort)) !== JSON.stringify(expected)) pairsMatch = false;
    }
    check('Each model enables exactly its supported efforts',pairsMatch);
    await page.reload();
    await chooseCatalog();
    check('Reload restores the stored choices without saving',await matches(current));

    const choices = [], cursors = new Set();
    let after;
    do {
      const response = await read({...global,include_repositories:true,...(after ? {after_repository_id:after} : {})});
      choices.push(...response.repositories);
      after = response.next_repository_id;
      if (after) {
        assert.ok(!cursors.has(after) && cursors.size < 1000, 'Repository pagination failed to advance');
        cursors.add(after);
      }
    } while (after);
    const target = await read({scope:'repository',repository_id:repository,harness:global.harness});
    await editor.locator('[data-agent-scope="repository"]').click();
    await picker.waitFor();
    await ready.waitFor();
    check('Repository overrides leave the installation model alone',
      await editor.locator('.agent-telegram').count() === 0);
    const options = await picker.locator('option').evaluateAll(nodes => nodes.map(n => [n.value,n.textContent]));
    const suffix = await page.evaluate(() => window.DevCoordinatorI18n.t('common.agent_repository_override'));
    check('All repository pages match verified profiles and independent exceptions',
      options.length === choices.length && new Set(options.map(([id]) => id)).size === options.length &&
      choices.every((c,i) => options[i][0] === c.repository_id &&
        options[i][1] === c.display_name + (c.independent_override ? ' — ' + suffix : '')));
    check('Current source has exactly one effective profile',
      options.filter(([id]) => id === target.repository_id).length === 1);
    if (await picker.inputValue() !== target.repository_id) {
      const previous = await picker.elementHandle();
      try {
        await picker.selectOption(target.repository_id);
        await page.waitForFunction(old => !old.isConnected,previous);
      } finally { await previous.dispose(); }
      await ready.waitFor();
    }
    check('Selected repository shows the effective rules and inheritance',
      await picker.inputValue() === target.repository_id && await matches(target));
    check('The complete settings form fits without horizontal page scroll',
      await editor.locator('#agent-save').isVisible() && await page.evaluate(() =>
        document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1));
    check('Profile inspection leaves routing unchanged',
      !writes && !errors && (await read(global)).revision === current.revision);
  } finally {
    await page.unroute('**/api/v3/agent.*',guard);
    page.off('pageerror',failed);
  }
}

export async function verifyLiveAgentSettings({root,base,request,check}) {
  const repository = process.env.CONSOLE_VERIFY_REPOSITORY_ID;
  assert.match(repository || '', /^r[a-f0-9]{16}$/);
  const read = async params => {
    const response = await request('/api/v3/agent.settings.get',JSON.stringify(params));
    const reply = JSON.parse(response.body);
    assert.ok(response.status === 200 && reply.ok && reply.protocol === 3,'Settings read failed');
    return reply.data;
  };
  const {chromium} = createRequire(path.join(process.env.CONSOLE_VERIFY_PLAYWRIGHT || path.join(root,'ci/playwright'),'package.json'))('playwright');
  const browser = await chromium.launch({args:[`--host-resolver-rules=MAP ${base.hostname} 127.0.0.1`]});
  try {
    for (const [width,height,colorScheme] of [[1440,1024,'dark'],[390,844,'light']]) {
      const page = await browser.newPage({viewport:{width,height},colorScheme});
      try {
        await verifyAgentSettingsJourney({page,base,repository,read,
          check:(name,passed)=>check(`${width} ${name}`,passed)});
      } finally { await page.close(); }
    }
  } finally { await browser.close(); }
}

// Use a real project with recorded activity. A loading screen or a partial
// token summary is useful during a refresh, but cannot prove a detailed read.
export async function verifyLiveProjectUsage({root,base,check}) {
  const project = process.env.CONSOLE_VERIFY_PROJECT_ID;
  const repository = process.env.CONSOLE_VERIFY_REPOSITORY_ID;
  assert.match(project || '', /^project-[a-f0-9]{32}$/);
  assert.match(repository || '', /^r[a-f0-9]{16}$/);
  assert.match(process.env.CONSOLE_VERIFY_SOURCE_COMMIT || '', /^[a-f0-9]{40}$/);
  const {chromium} = createRequire(path.join(process.env.CONSOLE_VERIFY_PLAYWRIGHT || path.join(root,'ci/playwright'),'package.json'))('playwright');
  const browser = await chromium.launch({args:[`--host-resolver-rules=MAP ${base.hostname} 127.0.0.1`]});
  try {
    const page = await browser.newPage({viewport:{width:832,height:925},colorScheme:'dark'});
    await verifyProjectUsageJourney({page, base, check, project, repository});
  } finally { await browser.close(); }
}

export async function verifyProjectUsageJourney({page, base, check, project, repository, timeout = 120000}) {
  let errors = 0;
  page.on('pageerror', () => errors++);
  await page.goto(base.href);
  await page.locator('.health-dashboard .hi-host').waitFor();
  const option = page.locator(`[data-project-option][data-project-id="${project}"]`);
  await option.waitFor();
  check('Health opens alongside a single project list', await option.count() === 1 && await page.locator('[data-choose-project]').count() === 0);
  await option.click();
  const link = page.locator('.pe-overview article a').first();
  await link.waitFor();
  check('Overview leaves room for the source URL', await link.evaluate(element => {
    const box = element.getBoundingClientRect();
    const row = element.closest('article').getBoundingClientRect();
    return box.width >= Math.min(180, row.width * 0.4) && box.height < 100 && row.right <= innerWidth + 1;
  }));
  await page.goBack();
  await page.locator('.health-dashboard .hi-host').waitFor();
  await page.setViewportSize({width:1303,height:925});
  const visit = view => page.goto(`${base.href}#/projects/${project}?view=${view}&repository=${repository}`);
  const measure = async (view, period, action) => {
    const completed = page.waitForResponse(async response => {
      if (new URL(response.url()).pathname !== `/api/v3/${view}.repository` || !response.ok()) return false;
      const {data} = await response.json();
      if (data?.repository_id !== repository || (data.range ?? data.period) !== period) return false;
      const usage = view === 'usage';
      const coverage = usage ? data.coverage : data.coverage.tokens;
      if (!coverage.available_collectors || coverage.loading || coverage.snapshot?.refresh_failed ||
          coverage.unavailable_reasons?.detail_unavailable || ['cache_refresh','source_read'].includes(coverage.snapshot?.progress_stage)) return false;
      return usage ? data.totals.total_tokens > 0 && data.totals.model_requests != null
        : data.series.some(point => point.total_tokens > 0);
    }, {timeout});
    const [response] = await Promise.all([completed, action()]);
    return (await response.json()).data;
  };
  for (const range of ['24h','7d','30d']) {
    const data = await measure('usage', range, () => range === '24h'
      ? visit('usage') : page.locator(`[data-codex-range="${range}"]`).click());
    await page.locator('.usage-trend-row').waitFor();
    await page.locator('[data-usage-loading]').waitFor({state:'hidden'});
    const matches = await page.locator('.usage-metric .v').first().evaluate((element, count) =>
      element.textContent === window.DevCoordinatorI18n.number(count, {notation:'compact',maximumFractionDigits:1}), data.totals.total_tokens);
    check(`Usage shows the measured ${range} provider total and breakdown`, matches && await page.locator('.usage-lower').isVisible());
    const timeAndTools = await page.locator('.usage-lower').evaluate((section, input) => {
      const {t, number} = window.DevCoordinatorI18n;
      const displayed = [...section.querySelectorAll('.usage-rail strong')].map(el => el.textContent);
      if (displayed.length !== input.durations.length || !input.durations.every((item, index) => {
        if (item.unknown_intervals && !item.measured_ms) return displayed[index] === '—';
        if (!item.measured_ms) return displayed[index] === t('common.durationSeconds', {seconds:0});
        return displayed[index] !== '—';
      })) return false;
      const outcomes = section.lastElementChild;
      if (!input.outcomes.length) {
        return input.calls === 0 ? outcomes.textContent.includes(t('usage.no_tool_outcomes_in_this_window_4f3fa4'))
          : outcomes.textContent.includes(t('common.unavailable')) && (input.calls == null ||
            outcomes.textContent.includes(t('usage.tool_calls_da5122')) && outcomes.textContent.includes(number(input.calls)));
      }
      const values = [...outcomes.querySelectorAll('.usage-outcomes > div:not(.usage-outcome-total)')];
      // The Console keeps new producer outcome names visible until they have
      // a translation. Verify their exact text and count alongside known labels.
      const localized = new Set(['completed', 'failed', 'blocked', 'cancelled', 'incomplete', 'interrupted', 'rejected', 'unknown']);
      return values.length === input.outcomes.length && input.outcomes.every(({outcome, count}) =>
        values.some(row => row.firstElementChild.textContent === (localized.has(outcome) ? t('usage.tool_' + outcome) : outcome)
          && row.querySelector('strong').textContent === number(count)));
    }, {durations:[data.time.request_to_delivery, data.time.execution_wall, data.time.summed_agent_active],
      calls:data.totals.tool_calls, outcomes:data.tools.outcomes});
    check(`Usage distinguishes measured time and tool counts from missing breakdowns for ${range}`, timeAndTools);
    const bars = await page.locator('.usage-phase-chart [data-usage-chart-point]').evaluateAll((points, series) => {
      const expected = new Map();
      for (const [index, bucket] of series.entries()) {
        let total = 0;
        for (const [phase, tokens] of Object.entries(bucket.phases)) {
          if (!tokens) continue;
          expected.set(`${index}/${phase}`, tokens);
          total += tokens;
        }
        if (total !== (bucket.total_tokens ?? 0)) return false;
      }
      if (!points.length || points.length !== expected.size) return false;
      return points.every(({dataset: point}) => {
        const key = `${point.usageChartPoint}/${point.usageChartPhase}`;
        const bucket = series[Number(point.usageChartPoint)];
        return expected.get(key) === Number(point.usageChartTokens) && expected.delete(key)
          && bucket.bucket_start_ms === Number(point.usageChartStart)
          && bucket.total_tokens === Number(point.usageChartTotal);
      });
    }, data.series);
    check(`Usage chart accounts for the measured ${range} provider total by time and phase`,
      bars && data.series.reduce((sum, point) => sum + (point.total_tokens ?? 0), 0) === data.totals.total_tokens);
    check(`No unavailable notice, speculative estimate or overflow remains for ${range}`,
      !await page.locator('.usage-unavailable-summary, [data-usage-loading-estimate]:visible').count() &&
      await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
    if (range === '24h') {
      const reloaded = await measure('usage', range, () => page.reload());
      await page.locator('.usage-trend-row').waitFor({timeout});
      await page.locator('[data-usage-loading]').waitFor({state:'hidden',timeout});
      const current = await page.locator('.usage-metric .v').first().evaluate((element, count) =>
        element.textContent === window.DevCoordinatorI18n.number(count, {notation:'compact',maximumFractionDigits:1}),
      reloaded.totals.total_tokens);
      check('Reload shows the provider total returned by the new Usage request', current);
      const scope = page.locator('.usage-worktree-scope-popover');
      const toggle = page.locator('[data-usage-worktree-scope-toggle]');
      const apply = scope.locator('[data-usage-worktree-apply]');
      const choices = scope.locator('[data-usage-worktree-id]');
      const focused = () => toggle.evaluate(node => document.activeElement === node);
      await toggle.press('Enter');
      const count = await choices.count();
      // Check two distinct copies, then the subset where it differs from All.
      // A provider can identify a checkout even when it has no usage in this period.
      const ids = await choices.evaluateAll(nodes => nodes.slice(0, 2).map(node => node.dataset.usageWorktreeId));
      check('Usage shows the registered worktrees in its selection dialog', new Set(ids).size === 2
        && await scope.isVisible() && await scope.locator('[data-usage-worktree-all]').isChecked());
      const selections = ids.map(id => [id]);
      if (count > ids.length) selections.push(ids);
      selections.push([]);
      for (const [index, requested] of selections.entries()) {
        const empty = requested.length === 0;
        const response = page.waitForResponse(async result => {
          if (new URL(result.url()).pathname !== '/api/v3/usage.repository' || !result.ok()) return false;
          const params = result.request().postDataJSON();
          const sameIds = keys => keys?.length === requested.length && requested.every(id => keys.includes(id));
          if (params.repository_id !== repository || params.range !== range || params.include_unassigned !== false
              || !sameIds(params.worktree_ids)) return false;
          const {data} = await result.json();
          const selection = data?.worktree_scope;
          return data?.repository_id === repository && data.range === range && selection?.include_unassigned === false
            && sameIds(selection.selected_worktree_ids)
            && !await page.evaluate(coverage => window.DevCoordinatorUsageLoading.pending(coverage), data.coverage);
        }, {timeout});
        if (index) await toggle.press('Enter');
        await scope.locator('[data-usage-worktree-clear]').press('Enter');
        for (const id of requested) await choices.nth(ids.indexOf(id)).press('Space');
        await apply.press('Enter');
        const {data: selected} = await (await response).json();
        const supported = !empty && selected.worktree_scope.attribution_available;
        await page.locator(supported ? '.usage-metrics' : '.usage-worktree-unavailable').waitFor({timeout});
        await page.locator('[data-usage-loading]').waitFor({state:'hidden',timeout});
        const held = selected.totals.total_tokens == null && !await page.locator('.usage-metrics').count();
        const reason = Object.keys(selected.coverage.unavailable_reasons || {});
        if (empty) {
          check('Clearing all worktrees leaves an unmeasured selection without a failed read',
            held && !reason.length && selected.coverage.state === 'unobserved' && !selected.worktree_scope.attribution_available
            && !selected.coverage.snapshot?.refresh_failed && !await page.locator('.usage-coverage-indicator.bad').count()
            && await focused());
        } else if (!supported) {
          check(`Worktree selection ${index + 1} has no borrowed total when attribution is unavailable`,
            await focused() && held && selected.coverage.state === 'unavailable' && reason.length > 0
            && reason.every(key => ['worktree_mapping_unavailable','worktree_attribution_unavailable'].includes(key))
            && await page.locator('.usage-coverage-indicator.setup').count() === 1);
        } else {
          const tokens = selected.totals.total_tokens;
          const {coverage, worktree_scope: selection} = selected;
          const matches = requested.every(id => selection.worktrees.some(row => row.worktree_id === id && row.available))
            && selection.worktrees.every(row => !row.available || requested.includes(row.worktree_id));
          const exact = matches && coverage.available_collectors > 0 && !coverage.snapshot?.refresh_failed && await focused();
          const headline = page.locator('.usage-metric .v').first();
          if (coverage.state === 'unobserved') {
            check(`Worktree selection ${index + 1} without activity shows no token count`,
              exact && tokens === null && !reason.length && coverage.contributing_collectors === 0
              && await headline.innerText() === '—'
              && await page.locator('.usage-coverage-indicator').evaluate(node =>
                node.title === window.DevCoordinatorI18n.t('common.no_usage_measured_in_this_period_0fc97c')));
          } else {
            check(`Worktree selection ${index + 1} shows only its measured total`,
              exact && ['complete','partial'].includes(coverage.state) && Number.isSafeInteger(tokens) && tokens >= 0
              && await headline.evaluate((node, value) =>
                node.textContent === window.DevCoordinatorI18n.number(value, {notation:'compact',maximumFractionDigits:1}), tokens));
          }
        }
      }
      await toggle.press('Enter');
      await scope.locator('[data-usage-worktree-all]').check();
      const all = await measure('usage', range, () => apply.press('Enter'));
      await page.locator('.usage-trend-row').waitFor({timeout});
      await page.locator('[data-usage-loading]').waitFor({state:'hidden',timeout});
      check('Selecting all worktrees restores the measured repository total and focus',
        all.worktree_scope?.selected_worktree_ids == null && all.worktree_scope?.include_unassigned && await focused()
        && await page.locator('.usage-metric .v').first().evaluate((node, count) =>
          node.textContent === window.DevCoordinatorI18n.number(count, {notation:'compact',maximumFractionDigits:1}), all.totals.total_tokens));
    }
  }
  for (const period of ['day','hour','week']) {
    const data = await measure('progress', period, () => period === 'day'
      ? visit('progress') : page.locator(`[data-progress-period="${period}"]`).click());
    check(`Progress identifies the loaded ${period} interval in text and to screen readers`,
      data.period === period && await page.evaluate(period => {
        const i18n = window.DevCoordinatorI18n;
        const unit = i18n.t('progress.' + period);
        return document.querySelector('.progress-pulse h2')?.textContent === i18n.t('progress.heading_' + period)
          && document.querySelector('.progress-chart-scroll')?.getAttribute('aria-label') === i18n.t('progress.scrollableCharts') + ' · ' + unit
          && document.querySelector('.progress-period button.active')?.textContent === unit;
      }, period));
    const details = page.locator('.progress-exact');
    if (!await details.evaluate(element => element.open)) await details.locator('summary').click();
    await details.locator('tbody').waitFor();
    const matches = await page.locator('.progress-exact tbody tr').evaluateAll((rows, counts) =>
      rows.length === counts.length && rows.every((row, i) => row.cells[7].textContent ===
        (counts[i] == null ? '—' : counts[i].toLocaleString(window.DevCoordinatorI18n.locale))),
      data.series.map(point => point.total_tokens));
    check(`Progress shows the measured tokens for each ${period} bucket`, matches);
    const tests = data.series.reduce((count, point) => count + point.test_runs, 0);
    const passed = data.series.reduce((count, point) => count + point.tests_passed, 0);
    const total = data.series.reduce((sum, point) => sum + (point.total_tokens ?? 0), 0);
    check(`Progress shows the measured total and overall pass rate for ${period}`,
      await page.evaluate(({total, tests, passed}) => {
        const i18n = window.DevCoordinatorI18n;
        const token = document.querySelector('[data-progress-evidence="tokens"] > strong');
        const rate = document.querySelector('[data-progress-evidence="tests"] > strong');
        const value = i18n.number(total, { notation: 'compact', maximumFractionDigits: 1 });
        return rate?.textContent === (tests ? i18n.percent(passed / tests, { maximumFractionDigits: 0 }) : '—')
          && token?.textContent === value && token.getAttribute('aria-label') === i18n.t('progress.measuredInPeriod',
            { label: i18n.label('Token use'), value });
      }, {total, tests, passed}));
    const coverage = data.coverage.tokens;
    check(`Progress finishes the ${period} read and dates any single-source publication delay`,
      await page.evaluate(coverage => {
        if (window.DevCoordinatorUsageLoading.pending(coverage)) return false;
        const status = document.querySelector('[data-progress-evidence="tokens"] [role="status"][aria-live="polite"]');
        const i18n = window.DevCoordinatorI18n;
        if (!status || !status.textContent.trim()) return false;
        if (coverage.snapshot?.progress_stage !== 'producer_publication') return true;
        if (coverage.configured_collectors !== 1 || coverage.available_collectors !== 1) return true;
        return status.textContent.includes(i18n.t('common.usageThrough',
          { value: i18n.date(coverage.freshest_at_ms, { dateStyle:'medium', timeStyle:'short' }) }));
      }, coverage));
  }
  await verifyPerformanceReload({page, base, check, project, repository, timeout});
  check('No browser exceptions or horizontal overflow', errors === 0 && await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
}

// Pin the cutoffs so a reload cannot silently switch to a different interval.
// Period detail and lifetime totals are independent reads and may finish in either order.
export async function verifyPerformanceReload({page, base, check, project, repository, timeout = 120000}) {
  const end = Date.now();
  const start = end - 7 * 86400000;
  const params = new URLSearchParams({view:'performance',repository,range:'7d',from:start,to:end,recordedTo:end});
  const url = `${base.href}#/projects/${project}?${params}`;
  const observe = from => page.waitForResponse(async response => {
    if (!response.ok() || new URL(response.url()).pathname !== '/api/v3/performance.overview') return false;
    const request = response.request().postDataJSON();
    if (request.repository_id !== repository || request.window_start_ms !== from || request.window_end_ms !== end ||
        Boolean(request.totals_only) !== (from === 0)) return false;
    const {data} = await response.json();
    const coverage = data?.usage?.coverage ?? data?.coverage;
    return data?.repository_id === repository && data.window_start_ms === from && data.window_end_ms === end &&
      coverage?.available_collectors > 0 && !coverage.loading && !coverage.snapshot?.refresh_failed &&
      data.total_tokens?.measured > 0 && (from === 0 || data.usage?.totals?.total_tokens === data.total_tokens.measured);
  }, {timeout});
  for (const action of ['open', 'reload']) {
    const [period, lifetime] = await Promise.all([observe(start), observe(0), action === 'open' ? page.goto(url) : page.reload()]);
    for (const [field, response] of [['period-total', period], ['lifetime', lifetime]]) {
      const {data} = await response.json();
      const match = await page.waitForFunction(({field, count}) => {
        const element = document.querySelector(`[data-performance-${field}] .performance-token-detail-button, [data-performance-${field}] .performance-token-value`);
        return element && element.getBoundingClientRect().width > 0 && element.textContent.replace(/^≥\s*/, '') ===
          window.DevCoordinatorI18n.number(count, {notation:'compact',maximumFractionDigits:1});
      }, {field, count:data.total_tokens.measured}, {timeout});
      check(`Performance shows the measured ${field} on ${action}`, await match.jsonValue());
      await match.dispose();
    }
    const {data} = await period.json();
    const totals = data.totals;
    if (totals?.input_tokens != null || totals?.output_tokens != null) {
      const total = page.locator('[data-performance-period-total]');
      const button = total.locator('.performance-token-detail-button');
      const breakdown = total.locator('.performance-token-popover');
      for (const key of ['Escape', 'Tab', 'Shift+Tab']) {
        await button.press('Enter');
        const opened = await breakdown.isVisible() && await button.getAttribute('aria-expanded') === 'true';
        await page.keyboard.press(key);
        const focused = await button.evaluate(element => document.activeElement === element);
        check(`Performance dismisses the breakdown with ${key} on ${action}`, opened && await breakdown.isHidden()
          && await button.getAttribute('aria-expanded') === 'false' && focused === (key === 'Escape'));
      }
    }
  }
}

// The checkout list in project.status is paginated. Follow the selected
// repository's primary ID even when a different primary is on the first page.
export async function retainedPrimary(project, repositoryId, call) {
  const repository = project.repositories.find(row => row.repository_id === repositoryId);
  assert.ok(repository?.primary_checkout_id, 'Selected repository must identify its primary checkout');
  const worktree_id = repository.primary_checkout_id;
  const primary = project.checkouts.find(row => row.worktree_id === worktree_id)
    ?? await call('project.checkout.get', {project_id:project.project.project_id, worktree_id});
  assert.equal(primary?.worktree_id, worktree_id);
  assert.equal(primary.repository_id, repositoryId);
  assert.equal(primary.role, 'primary');
  assert.equal(primary.exists, true);
  assert.equal(primary.can_remove, false);
  return primary;
}

export async function verifyLiveProjects({root,out,base,request,check,checks}) {
  const projectId=process.env.CONSOLE_VERIFY_PROJECT_ID;
  const branchId=process.env.CONSOLE_VERIFY_BRANCH_ID;
  const commit=process.env.CONSOLE_VERIFY_SOURCE_COMMIT;
  assert.match(projectId||'',/^[a-zA-Z0-9_.:-]{1,128}$/);
  assert.match(branchId||'',/^[a-zA-Z0-9_.:-]{1,128}$/);
  assert.match(commit||'',/^[a-f0-9]{40}$/);
  const call=async(operation,params)=>{
    const response=await request(`/api/v3/${operation}`,JSON.stringify(params));
    assert.equal(response.status,200,operation);const reply=JSON.parse(response.body);assert.equal(reply.ok,true,`${operation} failed`);return reply.data;
  };
  const ping=await call('ping',{});check('Installed daemon matches the merged source',ping.source_commit===commit);
  const project=await call('project.status',{project_id:projectId});
  const branch=await call('project.branch.get',{project_id:projectId,branch_id:branchId});
  const repository=project.repositories.find(r=>r.repository_id===branch.repository_id);
  check('The real project owns the selected branch',Boolean(repository));
  check('The selected repository has a recent complete live GitHub branch observation',hasFreshGithubObservation(repository));
  const primary=await retainedPrimary(project,branch.repository_id,call);
  const {chromium}=createRequire(path.join(process.env.CONSOLE_VERIFY_PLAYWRIGHT||path.join(root,'ci/playwright'),'package.json'))('playwright');
  const browser=await chromium.launch({args:[`--host-resolver-rules=MAP ${base.hostname} 127.0.0.1`]});
  try {
    const page=await browser.newPage({viewport:{width:1487,height:1058},colorScheme:'dark'});page.setDefaultTimeout(30000);
    const errors=[];page.on('pageerror',error=>errors.push(error.name));
    const route=`${base.href}#/projects/${projectId}?view=copies&branch=${branchId}`;
    await page.goto(route);await page.locator(`[data-pe-branch="${branchId}"]`).waitFor();
    check('Live project title is visible',await page.locator('[data-project-title]').innerText()===project.project.name);
    check('Both real inventory trees are visible',await page.locator('.pe-tree-panel').count()===2);
    check('Selected branch intent is read from stored data',(await page.locator('[data-pe-inspector]').innerText()).includes(branch.branch_name));
    await page.locator('[data-pe-edit]').click();
    const owner=page.locator('[data-pe-editor] [name=owner]');
    check('Metadata editor contains the current owner',await owner.inputValue()===(branch.owner||''));
    // Opening/cancelling is read-only. Real persistence is separately exercised
    // on this task's branch metadata during authorized registry adoption.
    await page.locator('[data-pe-cancel-edit]').click();await page.locator('[data-pe-editor]').waitFor({state:'detached'});
    await page.locator('[data-pe-show-commits]').check();await page.locator('.pe-commit').first().waitFor();
    check('Selected live branch exposes commit history',await page.locator('.pe-commit').count()>0);
    for(const view of ['overview','storage','history']) {
      await page.locator(`[data-project-view=${view}]`).click();await page.locator(`.pe-${view}`).waitFor();
      check(`${view} has real visible content`,(await page.locator(`.pe-${view}`).innerText()).length>0);
    }
    await page.goto(`${base.href}#/projects/${projectId}?checkout=${primary.worktree_id}`);
    const explorer=page.locator(`[data-project-explorer][data-pe-checkout="${primary.worktree_id}"]`);
    await explorer.locator('[data-pe-inspector][aria-busy="false"]').waitFor();
    await explorer.locator('[data-pe-remove]').click();
    const dialog=page.locator('.pe-removal-dialog[data-removal-result]');
    await dialog.waitFor({timeout:300000});
    check('Retained primary has no enabled removal',
      /primary|canonical|protected|linked.worktrees/i.test(await dialog.innerText())
      && await dialog.locator('[data-start]:enabled').count()===0);
    await dialog.locator('footer [data-close]').click();
    await page.setViewportSize({width:390,height:844});await page.goto(route);await page.locator(`[data-pe-branch="${branchId}"]`).waitFor();
    check('Live phone layout fits the viewport',await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1));
    check('Live Console has no browser exceptions',errors.length===0);
    await fs.writeFile(path.join(out,'project-observation.json'),JSON.stringify({schema:1,result:'passed',project_id:projectId,branch_id:branchId,source_commit:commit,github_observations:[{repository_id:repository.repository_id,...repository.github_observation}],checked_at_ms:Date.now(),checks:checks.map(c=>({name:c.name,passed:c.passed}))}),{mode:0o600,flag:'wx'});
  } finally {await browser.close();}
}
