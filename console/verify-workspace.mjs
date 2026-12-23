import path from 'node:path';
import fs from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chooseRepository, openProjectView } from './verify-tests-pane.mjs';

// Leave the old document and settle its fixture work before clearing call evidence.
export async function isolateScenario(page, daemon, scenario) {
  await page.goto('about:blank');
  await daemon.drain();
  daemon.setScenario(scenario);
}

// Record only static asset categories. Query strings, request bodies and
// session data must never be copied into a failure report.
export function watchStartupAssets(page) {
  const pending = new Map();
  page.on('request', request => {
    const { pathname } = new URL(request.url());
    const asset = pathname === '/locales/manifest.json' ? 'locale-manifest'
      : pathname.startsWith('/locales/') ? 'locale-catalog'
      : pathname === '/bootstrap.mjs' ? 'bootstrap'
      : request.resourceType() === 'script' ? 'script' : null;
    if (asset) pending.set(request, asset);
  });
  const finished = request => pending.delete(request);
  page.on('requestfinished', finished);
  page.on('requestfailed', finished);
  return () => [...pending.values()].slice(0, 16);
}

export function currentDocumentRequest(request, page, url, operations = null) {
  const requestUrl = new URL(request.url());
  const operation = requestUrl.pathname.match(/^\/api\/v3\/([a-z.]+)$/)?.[1];
  return requestUrl.origin === new URL(url).origin && request.frame() === page.mainFrame() && request.frame().url() === url && request.method() === 'POST'
    && Boolean(operation) && (operations ? operations.includes(operation) : operation !== 'user.whoami');
}

export function relevantCalls(calls) {
  const keys = ['repository_id', 'headers_only', 'after_repository_id', 'after_sequence', 'limit'];
  return calls.filter(call => ['user.whoami', 'plan.overview', 'repository.list', 'test.list', 'decision.tail', 'test.evidence.get', 'test.evidence.lookup'].includes(call.operation))
    .slice(-16).map(call => ({ operation: call.operation, params: Object.fromEntries(keys.filter(key => key in call.params).map(key => {
      const value = call.params[key];
      return [key, typeof value === 'string' ? value.slice(0, 80) : value === null || ['boolean', 'number'].includes(typeof value) ? value : '[omitted]'];
    })) }));
}

export function planReadEvidence(calls) {
  const headerPages = calls.filter(call => call.operation === 'plan.overview' && !call.params.repository_id && call.params.headers_only).length;
  const aggregateReads = calls.filter(call => call.operation === 'plan.overview' && !call.params.repository_id && !call.params.headers_only).length;
  const testsReads = calls.filter(call => call.operation === 'test.list').length;
  const scopedRead = calls.some(call => call.operation === 'plan.overview' && Boolean(call.params.repository_id));
  return { headerPages, aggregateReads, testsReads, valid: scopedRead && headerPages <= 1 && aggregateReads === 0 && testsReads === 0, calls: relevantCalls(calls) };
}

export async function documentEvidence(page) {
  return page.evaluate(() => ({ pathname: location.pathname, route: location.hash.split('?')[0], readyState: document.readyState,
    appReady: typeof window.render === 'function', workspaceReady: Boolean(window.DevCoordinatorWorkspace),
    headingLinks: document.querySelectorAll('main h1 a.destination-link').length, skeletons: document.querySelectorAll('main .skeleton').length }));
}

// A fast locale response used to hide a second, sequential round of script
// downloads. Hold it until the browser has requested a late dependency.
export async function verifyStartupDownloads(page, baseUrl, verify) {
  const manifest = '**/locales/manifest.json';
  let release, continuing;
  const gate = new Promise(resolve => { release = resolve; });
  const hold = route => {
    continuing = gate.then(() => route.continue());
    return continuing;
  };
  await page.route(manifest, hold);
  try {
    const [language, script] = await Promise.all([
      page.waitForRequest(manifest, {timeout: 5000}).catch(() => null),
      page.waitForRequest('**/project-explorer.js', {timeout: 5000}).catch(() => null),
      page.goto(baseUrl, {waitUntil:'commit'}),
    ]);
    verify('startup downloads feature scripts while the language is pending', Boolean(continuing && language && script));
    verify('startup waits for the language before executing feature scripts', await page.evaluate(() =>
      !window.render && !document.querySelector('script[src="/project-explorer.js"]')
      && !performance.getEntriesByName(new URL('/api/v3/user.whoami', location.href).href, 'resource').length));
  } finally {
    release();
    await continuing;
    await page.unroute(manifest, hold);
  }
}

async function verifyWorktreePicker({page, daemon, scenario, baseUrl, verify, output, theme, viewport}) {
  const project = 'project-repo-one';
  const repo = 'r0123456789abcdef';
  const start = baseUrl + '#/projects/' + project + '?view=tests&repository=' + repo;
  const trigger = page.locator('[data-worktree-trigger]');
  const row = id => page.locator('[data-pick-worktree="' + id + '"]');
  const params = () => new URLSearchParams(new URL(page.url()).hash.split('?')[1]);
  await isolateScenario(page, daemon, {...scenario, treePaging:true, workspacePaging:true});
  await page.goto(start);
  await page.locator('[data-test-worktree="w1"]').waitFor();
  verify('worktree lists are lazy', !daemon.calls.some(c => c.params.worktree_scope));
  await trigger.click();
  const search = page.locator('[data-worktree-search]');
  await row('w1').waitFor();
  verify('primary and linked clone share one expandable repository', await row('w1').innerText().then(s => /main/i.test(s) && /Primary/.test(s))
    && await row('w2c').isVisible() && await page.locator('[data-worktree-repository]').count() === 1);
  await page.locator('[data-worktree-more]').click();
  await row('w3').waitFor();
  verify('the next page retains the previous choices', await row('w1').isVisible() && await page.locator('[data-pick-worktree]').count() === 3);
  verify('loading another page moves focus to the first added worktree', await row('w3').evaluate(el=>document.activeElement===el));
  const box = await page.locator('[data-worktree-menu]').boundingBox();
  verify('picker fits the viewport', box && box.x >= 0 && box.x + box.width <= viewport.width + 1 && box.y + box.height <= viewport.height + 1, JSON.stringify(box));
  await search.fill('export');
  await row('w1').waitFor({state:'hidden'});
  await row('w3').waitFor();
  verify('search filters registered branch names', await page.locator('[data-pick-worktree]').count() === 1);
  await search.fill('a' + '東'.repeat(100));
  await page.locator('[data-no-worktrees]').waitFor();
  verify('a long non-Latin branch query fits the server byte limit without splitting a character',
    await search.inputValue() === 'a' + '東'.repeat(66) && daemon.calls.findLast(c=>c.params.worktree_scope)?.params.worktree_scope.query === await search.inputValue());
  await search.press('Escape');
  verify('Escape closes and restores focus', await trigger.evaluate(el=>el===document.activeElement) && !params().has('tree'));
  await trigger.click();
  await row('w1').waitFor();
  await trigger.click();
  verify('clicking the same trigger dismisses the menu', await search.isHidden() && await trigger.getAttribute('aria-expanded') === 'false');
  if (await search.isVisible()) await search.press('Escape');
  await trigger.click();
  await Promise.all([
    page.waitForResponse(response => response.url().endsWith('/api/v3/test.list')
      && response.request().postDataJSON()?.worktree_id === 'w1'),
    row('w1').click(),
  ]);
  await page.waitForFunction(()=>location.hash.includes('tree=w1') && !document.querySelector('main').inert);
  await page.locator('[data-test-worktree="w1"]').waitFor();
  verify('Tests request an exact registered pair', daemon.calls.some(c=>c.operation==='test.list' && c.params.repository_id===repo && c.params.worktree_id==='w1'));
  await trigger.click();
  await row('w1').waitFor();
  verify('selected worktree is marked and preserved', await row('w1').getAttribute('aria-current') === 'true');
  await page.screenshot({path:path.join(output, 'worktree-picker-' + theme + '-' + viewport.width + '.png')});
  await search.press('Escape');
  await openProjectView(page,'deployments');
  await page.locator('.deployment-record').first().waitFor();
  verify('deployment filter uses ownership even when another generation uses that tree', await page.locator('.deployment-record').count() === 1 && params().get('tree')==='w1');
  await openProjectView(page,'usage');
  await page.locator('.usage-worktree-unavailable').waitFor();
  verify('unmeasured tree has no borrowed repository total', daemon.calls.some(c=>c.operation==='usage.repository' && c.params.worktree_ids?.join()==='w1' && c.params.include_unassigned===false)
    && !await page.locator('.usage-metrics').count());
  const notice = page.locator('[data-worktree-unavailable]');
  verify('a missing Usage mapping describes only this selection',
    (await notice.innerText()).includes('This selection has no verified usage total.')
    && !/Git root/.test(await notice.innerText()));
  // A checkout-aware producer can measure Usage even though Performance
  // reports are still repository-wide. Keep the same worktree in the URL.
  daemon.setScenario({...scenario, treePaging:true, workspacePaging:true, usageAttribution:true});
  await page.reload();
  await page.locator('.usage-metrics').waitFor();
  verify('a confirmed worktree scope clears the Usage warning', params().get('tree') === 'w1'
    && !await notice.count()
    && daemon.calls.some(c=>c.operation==='usage.repository' && c.params.worktree_ids?.join()==='w1' && c.params.include_unassigned===false));
  const count = daemon.calls.filter(c=>c.operation==='performance.overview').length;
  await openProjectView(page,'performance');
  await notice.waitFor();
  verify('Performance never presents repository-only totals as a tree', params().get('tree') === 'w1'
    && daemon.calls.filter(c=>c.operation==='performance.overview').length===count);
  verify('Performance explains its own scope without contradicting Usage',
    await notice.locator('strong').innerText() === 'Repository totals'
    && /Performance reports cover the whole repository\..*All worktrees/.test(await notice.locator('p').innerText())
    && !/Codex|Git root/.test(await notice.innerText()));
  await trigger.click();
  await page.locator('[data-pick-all]').click();
  await page.locator('[data-performance-page]').waitFor();
  verify('all worktrees returns to repository reporting', !params().has('tree') && params().get('repository')===repo);
  await openProjectView(page,'tests');
  await trigger.click();
  await row('w2c').click();
  await page.waitForFunction(()=>location.hash.includes('tree=w2c') && document.querySelector('[data-worktree-trigger]')?.innerText.includes('feature/search'));
  verify('linked checkout preserves its own identity within a single source', params().get('repository')==='release-clone'
    && await trigger.innerText().then(s=>s.includes('feature/search')));
  const prior = daemon.calls.filter(c=>c.operation==='test.list').length;
  await page.goto(start+'&tree=w2c');
  await page.locator('main [role="alert"], main .error, main .notice').first().waitFor();
  verify('foreign worktree cannot borrow the parent scope', !await page.locator('[data-test-worktree]').count()
    && daemon.calls.filter(c=>c.operation==='test.list').length===prior);

  await isolateScenario(page, daemon, {...scenario, pickerReview:true});
  await page.goto(start);
  await page.locator('[data-test-worktree="w1"]').waitFor();
  const contextRoute = '**/api/v3/project.context';
  let release;
  const gate = new Promise(resolve => { release = resolve; });
  const deferList = async route => {
    if (route.request().postDataJSON().worktree_scope?.repository_id === repo) await gate;
    await route.continue();
  };
  await page.route(contextRoute, deferList);
  try {
    await trigger.click();
    const sibling = page.locator('[data-worktree-repository="r-atlas-web"]');
    await sibling.focus();
    const button = await sibling.elementHandle();
    release();
    await row('w1').waitFor();
    verify('finishing a worktree lookup keeps the other repository button in place',
      await button.evaluate(el=>el.isConnected && document.activeElement===el));
    await sibling.press('Enter');
    await row('w4').waitFor();
    verify('expanding a sibling preserves both lists and keyboard focus',
      await row('w1').isVisible() && await sibling.evaluate(el=>el===document.activeElement));
    await search.press('Escape');
  } finally {
    release();
    await page.unroute(contextRoute, deferList);
  }
}

export async function verifyWorkspace({ page, daemon, check, scenario, baseUrl, output, theme, viewport }) {
  const repositoryId = 'r0123456789abcdef';
  const verify = (name, condition, detail = '') => check(`workspace ${theme} ${viewport.width}: ${name}`, condition, detail);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  if (process.env.CONSOLE_VERIFY_CONTEXT_DELAY_ONLY) {
    const membershipFailure = process.env.CONSOLE_VERIFY_CONTEXT_DELAY_ONLY === 'metadata-failure';
    const target = 'rffffffffffffffff';
    const valid = {...scenario, projectContextFixture:true};
    await isolateScenario(page, daemon, valid);
    await page.goto(`${baseUrl}#/projects/project-repo-one?view=performance&repository=${repositoryId}`);
    await page.locator('.performance-cost-matrix tbody tr').first().waitFor();
    daemon.setScenario({...valid, ...(membershipFailure ? {projectContextErrorRepository:target} : {projectContextHold:true})});
    const exactMembership = message => message.url().endsWith('/api/v3/project.context') && message.postDataJSON().repository_ids.includes(target);
    const targetRoute = `${baseUrl}#/performance/${target}`;
    const observeHeadlines = () => Promise.all([false, true].map(lifetime => page.waitForResponse(response => {
      if (!response.url().endsWith('/api/v3/performance.overview')) return false;
      const params = response.request().postDataJSON();
      return response.ok() && params.repository_id === target && params.totals_only === true && (params.window_start_ms === 0) === lifetime;
    })));
    let admittedAt;
    if (membershipFailure) {
      const [failure] = await Promise.all([
        page.waitForResponse(response => exactMembership(response.request())),
        page.goto(targetRoute),
      ]);
      const error = (await failure.json()).error;
      await page.getByText('Fixture project membership unavailable', {exact:false}).last().waitFor();
      const retry = page.getByRole('button', {name:'Retry'});
      verify('unavailable membership preserves the exact URL and provides a retry', error?.code === 'internal_error'
        && new URL(page.url()).hash.split('?')[0] === '#/performance/' + target && await retry.isVisible());
      verify('the failed destination does not show the previous project’s costs', await page.locator('[data-performance-page]').count() === 0);
      daemon.setScenario(valid);
      admittedAt = await page.evaluate(() => performance.now());
      await retry.click();
    } else {
      try {
        await Promise.all([page.waitForRequest(exactMembership), observeHeadlines(), page.goto(targetRoute)]);
        verify('the requested repository prefetches both headlines while membership is pending',
          daemon.calls.filter(call => call.operation === 'performance.overview' && call.params.repository_id === target && call.params.totals_only === true).length === 2);
        verify('pending membership keeps previous Performance controls and figures out of the loading page',
          await page.locator('main').evaluate(main => main.inert && main.getAttribute('aria-busy') === 'true'
            && Boolean(main.querySelector('.skeleton')) && !main.querySelector('[data-performance-page]')));
      } finally {
        admittedAt = await page.evaluate(() => performance.now());
        daemon.releaseDelayed();
      }
    }
    await page.waitForFunction(() => ['[data-performance-period-total]', '[data-performance-lifetime]'].every(selector =>
      /^\s*(?:≥\s*)?\d/.test(document.querySelector(selector)?.textContent || '')));
    const paintMs = await page.evaluate(start => Math.round(performance.now() - start), admittedAt);
    const [project, query] = new URL(page.url()).hash.split('?');
    const params = new URLSearchParams(query);
    const title = await page.locator('[data-project-title]').innerText();
    verify('Performance becomes actionable in the verified project with the exact repository and period',
      project === '#/projects/project-late' && params.get('view') === 'performance' && params.get('repository') === target && title === 'Late repository'
      && Number(params.get('to')) > Number(params.get('from')) && !await page.locator('main').evaluate(main => main.inert));
    if (!membershipFailure) verify('prepared headlines paint within one second after membership is released', paintMs < 1000, String(paintMs));
    await page.locator('[data-performance-period-total] .performance-token-detail-button').click();
    const box = await page.locator('[data-performance-period-total] .performance-token-popover:not([hidden])').boundingBox();
    verify('the verified token breakdown opens inside the viewport', box && box.x >= 0 && box.y >= 0 && box.x + box.width <= viewport.width + 1 && box.y + box.height <= viewport.height + 1);
    verify('project membership transitions have no uncaught browser errors', errors.length === 0, errors.join(', '));
    await fs.writeFile(path.join(output, membershipFailure ? 'context-failure-state.json' : 'context-delay-timing.json'),
      JSON.stringify({project, repository:params.get('repository'), paintMs, box}, null, 2) + '\n', {mode:0o600});
    return;
  }
  if (viewport.width !== 927) {
    await verifyWorktreePicker({page, daemon, scenario, baseUrl, verify, output, theme, viewport});
    if (process.env.CONSOLE_VERIFY_WORKTREE_ONLY) return;
  }
  if (viewport.width === 927) {
    await isolateScenario(page, daemon, { ...scenario, sourceWarning: true });
    await page.setViewportSize({width:832, height:925});
    await verifyStartupDownloads(page, baseUrl, verify);
    await page.locator('.hi-host, [data-project-choices]').first().waitFor();
    await page.locator('[data-project-option][data-project-id="project-repo-one"]').waitFor();
    verify('home opens Health beside one Projects list', !!await page.locator('.health-dashboard').count()
      && !await page.locator('[data-project-choices]').count());
    verify('startup reuses the main script fetched alongside the language files', await page.evaluate(() =>
      performance.getEntriesByName(new URL('/app.js', location.href).href, 'resource').length === 1));
    verify('the language and feature modules download once', await page.evaluate(() =>
      ['/bootstrap.mjs','/i18n.mjs','/navigation.js','/i18n-core.mjs','/project-explorer.js','/workspace.js']
        .every(file => performance.getEntriesByName(new URL(file, location.href).href, 'resource').length === 1)));
    await page.setViewportSize({width:1001, height:925});
    const splitter = page.locator('.project-rail-resize');
    await splitter.press('End');
    await page.locator('.hi-repo-row').first().waitFor();
    verify('Health fits beside the widest rail', await page.evaluate(() =>
      document.documentElement.scrollWidth <= innerWidth && [...document.querySelectorAll('.hi-repo-row')].every(row => row.scrollWidth <= row.clientWidth + 1)));
    await page.setViewportSize({width:832, height:925});
    await page.locator('[data-project-option][data-project-id="project-repo-one"]').click();
    const source = page.locator('.pe-overview article a');
    await source.waitFor();
    for (const width of [832, 761, 390, 1440, 999, 1000, 1001, 832]) {
      await page.setViewportSize({width, height:925});
      if (width === 999) await splitter.press('Home');
      verify('a long warning leaves the repository address and short branch readable at ' + width, await source.evaluate(link => {
        const article = link.closest('article');
        const branch = article.querySelector(':scope > span');
        return link.offsetWidth > 200 && link.offsetHeight <= 3 * parseFloat(getComputedStyle(link).lineHeight)
          && branch.innerText === 'main' && branch.offsetHeight <= Math.ceil(parseFloat(getComputedStyle(branch).lineHeight))
          && article.scrollWidth <= article.clientWidth + 1 && article.innerText.includes('previous data retained');
      }));
    }
    await page.goBack();
    await page.locator('.hi-host').waitFor();
    verify('Back restores the populated home dashboard', await page.locator('[data-project-search]').isVisible());
    await page.goto(baseUrl + '#/projects');
    await page.locator('[data-project-choices] a').first().waitFor();
    await page.locator('.brand').click();
    await page.locator('.hi-host').waitFor();
    verify('the Console name returns from the explicit directory to Health', !await page.locator('[data-project-choices]').count());
    await isolateScenario(page, daemon, { ...scenario, admin:false, denied:true });
    await page.goto(baseUrl);
    await page.locator('[data-project-choices] a').first().waitFor();
    verify('restricted accounts keep project access without requesting host data', !daemon.calls.some(call => call.operation.startsWith('health.')));
    await page.evaluate(() => localStorage.removeItem('dc2-project-rail-width'));
    await page.setViewportSize(viewport);
  }
  await page.addInitScript(() => {
    window.workspaceTiming = { lcp: 0, longTasks: [] };
    const ready = new MutationObserver(() => {
      if (document.querySelectorAll('.plan-task-select').length !== 354) return;
      ready.disconnect();
      window.workspaceTiming.domReadyAt = performance.now();
      requestAnimationFrame(() => requestAnimationFrame(() => { window.workspaceTiming.paintReadyAt = performance.now(); }));
    });
    ready.observe(document, { childList: true, subtree: true });
    new PerformanceObserver((list) => { for (const entry of list.getEntries()) window.workspaceTiming.lcp = entry.startTime; }).observe({ type: 'largest-contentful-paint', buffered: true });
    new PerformanceObserver((list) => { for (const entry of list.getEntries()) window.workspaceTiming.longTasks.push({ start: entry.startTime, duration: entry.duration }); }).observe({ type: 'longtask', buffered: true });
  });
  if ([1440, 390].includes(viewport.width)) {
    await isolateScenario(page, daemon, { ...scenario, workspaceHeaderPending: true });
    const earlyHeadlines = Promise.all([false, true].map(lifetime => page.waitForResponse(response => {
      if (!response.url().endsWith('/api/v3/performance.overview')) return false;
      const params = response.request().postDataJSON();
      return params.repository_id === repositoryId && params.totals_only === true && (params.window_start_ms === 0) === lifetime;
    }, { timeout: 3000 }).then(() => true, () => false)));
    await page.goto(`${baseUrl}#/performance/${repositoryId}`);
    verify('both Performance summaries start while repository headers are held', (await earlyHeadlines).every(Boolean));
    const scope = new URL(page.url()).hash.split('?')[1];
    daemon.releaseDelayed();
    await page.locator('.performance-cost-matrix tbody tr').first().waitFor();
    const summaryReads = daemon.calls.filter(call => call.operation === 'performance.overview' && call.params.totals_only);
    const anchored = new URLSearchParams(scope);
    verify('Performance consumes each prepared scope once after headers settle', summaryReads.length === 2
      && summaryReads.every(call => call.params.window_end_ms === Number(anchored.get(call.params.window_start_ms === 0 ? 'recordedTo' : 'to')))
      && summaryReads.some(call => call.params.window_start_ms === Number(anchored.get('from'))));
  }
  for (const [target, viewer] of [['rffffffffffffffff', false], ['rffffffffffffffff', true], ['release-clone', false]]) {
    await isolateScenario(page, daemon, { ...scenario, admin: !viewer, workspacePaging: true, workspaceViewer: viewer });
    await page.goto(`${baseUrl}#/plan/${target}`);
    await page.locator('.plan-context').waitFor();
    verify(`${viewer ? 'viewer' : 'administrator'} direct links beyond the first header page retain exact repository scope`, new URLSearchParams(new URL(page.url()).hash.split('?')[1]).get('repository')===target && await page.locator('[data-project-title]').innerText() === (target === 'release-clone' ? 'repo-one' : 'Late repository') && daemon.calls.some((call) => call.operation === 'plan.overview' && call.params.repository_id === target) && await page.locator('.plan-task-select').count() === 0);
    if (viewer) verify('viewer direct links use the authorized Plan read', daemon.calls.some((call) => call.operation === 'plan.overview' && call.params.repository_id === target));
    verify('direct route content does not request global Plan aggregates', !daemon.calls.some((call) => call.operation === 'plan.overview' && !call.params.repository_id && !call.params.headers_only) && await page.locator('.plan-context').isVisible());
    if (target === 'release-clone') {
      verify('direct clone is grouped with its canonical source from first render', await page.locator('[data-project-list] a').allTextContents().then((names) => names.filter((name) => name === 'repo-one').length === 1 && !names.includes('0.1.3-generated')));
      verify('historical repository appearance belongs to the exact checkout', await page.locator('#workspace-heading').innerText() === 'Release replica'
        && await page.locator('[data-project-repository] option[value="release-clone"]').innerText() === 'Release replica'
        && await page.locator(`[data-project-repository] option[value="${repositoryId}"]`).innerText() === 'repo-one'
        && daemon.calls.filter(call => call.operation === 'plan.overview' && call.params.repository_id === target && call.params.limit === 1).length === 1);
    }
    daemon.releaseDelayed();
  }
  if ([1440, 390].includes(viewport.width)) {
    await isolateScenario(page, daemon, { ...scenario, workspaceLargePlan: true, workspaceDeepPlan: true, workspacePaging: true, workspaceHeaderPending: true });
    await page.goto(`${baseUrl}#/plan/${repositoryId}`);
    await page.waitForFunction(() => document.querySelectorAll('.plan-task-select').length === 354);
    await page.evaluate(() => document.fonts.ready);
    await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    const timing = await page.evaluate(() => ({ ...window.workspaceTiming, readyAt: performance.now(), rows: document.querySelectorAll('.plan-task-select').length }));
    verify('complete 354-task Plan renders all four scoped pages while catalogue continuation is held',
      [0, 100, 200, 300].every((after) => daemon.calls.some((call) => call.operation === 'plan.overview' && call.params.repository_id === repositoryId && (call.params.after_sequence || 0) === after && !call.params.limit))
      && !daemon.calls.some((call) => call.operation === 'plan.overview' && !call.params.repository_id && !call.params.headers_only), JSON.stringify(timing));
    verify('selected Plan traversal runs once per scoped page', daemon.calls.filter(call => call.operation === 'plan.overview' && call.params.repository_id === repositoryId && !call.params.limit).length === 4 && await page.locator('.grow.grel').count() === 26 && await page.locator('.plan-preview-notice').isVisible());
    await page.screenshot({ path: path.join(output, `workspace-large-current-${theme}-${viewport.width}.png`), mask: [page.locator('#who-email')] });
    await page.goto('about:blank');
    daemon.releaseDelayed();
  }
  await isolateScenario(page, daemon, { ...scenario, workspaceLongList: true, workspaceDeepPlan: true, workspaceStableOptional: true });
  await page.goto(`${baseUrl}#/plan/${repositoryId}`);
  await page.waitForSelector('.plan-context');
  const initialHeading = await page.locator('[data-project-title] a').elementHandle();
  const initialAspect = await page.locator('[data-project-view][aria-current]').elementHandle();
  daemon.releaseDelayed();
  await daemon.waitForCall('project.list');
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  verify('repository navigation does not start unrelated token scans', !daemon.calls.some(call => call.operation === 'usage.repositories'));
  verify('unchanged optional totals retain navigation content and current aspect nodes', await initialHeading.evaluate(node => node.isConnected) && await initialAspect.evaluate(node => node.isConnected));
  const planReads = daemon.calls.filter(call => call.operation === 'plan.overview' && call.params.repository_id === repositoryId && !call.params.limit).length;
  const previousPlan = await page.locator('.plan-context').elementHandle();
  const refreshUrl = page.url();
  const [refreshRequest] = await Promise.all([
    page.waitForRequest(request => currentDocumentRequest(request, page, refreshUrl, ['plan.overview']) && request.postDataJSON()?.repository_id === repositoryId),
    page.evaluate(() => window.render()),
  ]);
  verify('refresh reads the current Plan again instead of reusing the consumed model', daemon.calls.filter(call => call.operation === 'plan.overview' && call.params.repository_id === repositoryId && !call.params.limit).length === planReads + 1 && !await previousPlan.evaluate(node => node.isConnected));
  verify('direct plan links select the same repository', await page.locator('[data-project-title]').innerText() === 'repo-one');
  verify('one project rail replaces page-specific repository pickers',await page.locator('[data-project-list]').count()===1 && await page.locator('#repository-sidebar, [data-project-picker], .test-repository-list').count()===0);
  verify('the directory exposes the selected project’s Sketches',await page.locator('[data-project-view="sketches"]').getAttribute('href') === `#/projects/project-repo-one?view=sketches&repository=${repositoryId}`);
  verify('all four work views are links in the same project directory',await page.locator('[data-project-view]').evaluateAll(links=>['plan','progress','usage','performance'].every(view=>links.some(a=>a.dataset.projectView===view))));
  const reads=planReadEvidence(daemon.calls);
  verify('Plan uses scoped metadata without aggregate or Tests reads',reads.valid,JSON.stringify(reads));
  if (viewport.width>760) {
    const resize=page.locator('[data-project-resize]');
    const initialWidth=Number(await resize.getAttribute('aria-valuenow'));
    await resize.focus(); await page.keyboard.press('ArrowRight');
    const adjusted=Number(await resize.getAttribute('aria-valuenow'));
    verify('keyboard widens the project list',adjusted>initialWidth);
    const handle=await resize.boundingBox();
    await page.mouse.move(handle.x+handle.width/2,handle.y+30); await page.mouse.down();
    await page.mouse.move(handle.x+handle.width/2+40,handle.y+30); await page.mouse.up();
    const dragged=Number(await resize.getAttribute('aria-valuenow'));
    verify('drag widens the project list',dragged>adjusted);
    await page.reload(); await page.locator('.plan-context').waitFor();
    verify('saved width survives reload',Number(await resize.getAttribute('aria-valuenow'))===dragged);
    await page.locator('[data-project-close]').click();
    verify('project list can be hidden without losing page context',!await page.locator('[data-project-list]').isVisible() && await page.locator('[data-project-title]').innerText()==='repo-one');
    await page.reload(); await page.locator('.plan-context').waitFor();
    verify('hidden preference survives reload',!await page.locator('[data-project-list]').isVisible());
    await page.locator('[data-project-toggle]').click();
    await resize.focus(); await page.keyboard.press('Home'); await page.keyboard.press('ArrowRight');
  }
  verify('project and repository names retain their separate identities, with an appearance editor for the administrator',
    await page.locator('[data-project-title]').innerText() === 'repo-one'
    && await page.locator('#workspace-heading').innerText() === 'repo-one'
    && await page.locator('#repository-presentation').isVisible());
  await page.locator('.plan-task-meta > .badge:visible').first().waitFor();
  const statusCounts = { releases: await page.locator('.plan-release-meta > .badge:visible').count(), tasks: await page.locator('.plan-task-meta > .badge:visible').count() };
  verify('plan readability checks cover populated release and task statuses', statusCounts.releases > 0 && statusCounts.tasks > 0, JSON.stringify(statusCounts));
  const feedback = page.locator('[data-task-row="p1111111111111106"] .plan-task-select');
  verify('feedback fixture includes an estimate, work status and request status', await feedback.locator('.plan-task-meta > *').count() === 3 && /775.*1 not estimated/.test(await feedback.innerText()));
  const compressedTitles = await page.locator('.plan-task-title').evaluateAll((elements) => elements.filter((element) => {
    const lineHeight = parseFloat(getComputedStyle(element).lineHeight);
    return element.getBoundingClientRect().height + 1 < Math.min(element.scrollHeight, lineHeight * 2);
  }).length);
  verify('plan metadata does not compress task titles into partial lines', compressedTitles === 0);
  const croppedEstimates = await page.locator('.plan-task-meta > span:first-child > span').evaluateAll((elements) => elements.flatMap((element) => {
    if (!element.getClientRects().length) return [];
    const clip = element.parentElement.getBoundingClientRect();
    const range = document.createRange(); range.selectNodeContents(element);
    const cut = [...range.getClientRects()].find(rect => rect.top < clip.top - .5 || rect.bottom > clip.bottom + .5);
    return cut ? [{ clip: clip.toJSON(), fragment: cut.toJSON() }] : [];
  }));
  verify('estimate text fragments fit the metadata line without vertical cropping', croppedEstimates.length === 0, JSON.stringify(croppedEstimates));
  const clippedStatuses = await page.locator('.plan-release-meta > .badge, .plan-task-meta > .badge').evaluateAll((badges) => badges.flatMap((badge) => {
    if (!badge.getClientRects().length) return [];
    const row = badge.closest('.grow');
    const walker = document.createTreeWalker(badge, NodeFilter.SHOW_TEXT);
    const fragments = [badge.getBoundingClientRect()];
    while (walker.nextNode()) {
      if (!walker.currentNode.textContent.trim()) continue;
      const range = document.createRange(); range.selectNodeContents(walker.currentNode);
      fragments.push(...range.getClientRects());
    }
    for (let ancestor = badge; ancestor && row?.contains(ancestor); ancestor = ancestor.parentElement) {
      const style = getComputedStyle(ancestor), rect = ancestor.getBoundingClientRect();
      const clipsX = /hidden|clip/.test(style.overflowX), clipsY = /hidden|clip/.test(style.overflowY);
      const clipped = fragments.find((fragment) => clipsX && (fragment.left < rect.left - 1 || fragment.right > rect.right + 1)
        || clipsY && (fragment.top < rect.top - 1 || fragment.bottom > rect.bottom + 1));
      if (clipped) return [{ row: row.className, status: badge.innerText.trim(), clip: ancestor.className, fragment: clipped.toJSON(), bounds: rect.toJSON() }];
    }
    return [];
  }));
  verify('release and task status badges remain readable inside their timeline rows', clippedStatuses.length === 0, JSON.stringify(clippedStatuses));
  if (clippedStatuses.length) await page.screenshot({ path: path.join(output, `plan-status-clipping-${theme}-${viewport.width}.png`), fullPage: true });
  const timelineScroll = await page.locator('[data-plan-viewport]').evaluate(element => ({ top: element.scrollTop, left: element.scrollLeft }));
  await feedback.scrollIntoViewIfNeeded();
  await page.screenshot({ path: path.join(output, `plan-feedback-status-${theme}-${viewport.width}.png`), mask: [page.locator('#who-email')] });
  await page.locator('[data-plan-viewport]').evaluate((element, scroll) => { element.scrollTop = scroll.top; element.scrollLeft = scroll.left; }, timelineScroll);
  const deepParent = page.locator('[data-collapse="p1111111111111200"]');
  const deepChild = page.locator('[data-task-row="p1111111111111210"]');
  await deepParent.click();
  verify('deep task controls still collapse their descendants', await deepParent.getAttribute('aria-expanded') === 'false' && !await deepChild.isVisible());
  await deepParent.click();
  await deepChild.waitFor();
  const sidebar = await page.locator('#project-rail').elementHandle();
  for (const [view, selector, operation] of [
    ['progress', '.progress-workspace', 'progress.repository'],
    ['usage', '[data-ui-region="usage-primary-trend"]', 'usage.repository'],
    ['plan', '.plan-context', 'plan.overview'],
  ]) {
    daemon.calls.length = 0;
    await openProjectView(page,view);
    await page.locator(selector).waitFor();
    verify(`${view} keeps the selected repository and queries its records`, daemon.calls.some((call) => call.operation === operation && call.params.repository_id === repositoryId) && await page.locator('[data-project-title]').innerText() === 'repo-one');
    const overflow = await page.evaluate(() => ({ width: document.documentElement.scrollWidth, viewport: innerWidth, elements: [...document.querySelectorAll('main > *, .plan-selection > *, .plan-context > *')].map((element) => ({ selector: element.className, right: element.getBoundingClientRect().right })).filter((element) => element.right > innerWidth + 1) }));
    verify(`${view} fits the viewport`, overflow.width <= overflow.viewport, JSON.stringify(overflow));
    if (overflow.width > overflow.viewport) await page.screenshot({ path: path.join(output, `${view}-overflow-${viewport.width}-${theme}.png`) });
  }
  await openProjectView(page,'deployments');
  await page.locator('.deployment-record').first().waitFor();
  verify('deployments are scoped, without duplicate cross-aspect summaries', await page.locator('.deployment-record').count() === 2 && await page.locator('.deployment-repository-summary').count() === 0);
  verify('domains stay beside their deployments', await page.locator('.deployment-domain').count() === 2 && await page.locator('[data-edit-domain]').count() === 2);
  verify('deployment cards fit the selected-repository pane', await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  verify('switching aspects keeps the original sidebar element', await sidebar.evaluate((element) => element.isConnected));
  await page.locator('[data-edit-domain]').first().click();
  await page.locator('#domain-dialog[open]').waitFor();
  await page.keyboard.press('Escape');
  verify('canceling a domain edit preserves the repository', await page.locator('[data-project-title]').innerText() === 'repo-one');
  await page.locator('.deployment-record-title a').first().click();
  await page.locator('[data-cmd="deployment.restart"]').first().waitFor();
  verify('deployment detail remains inside the workspace', await page.locator('[data-project-title]').innerText() === 'repo-one');
  await page.goBack();
  await page.locator('.deployment-record').first().waitFor();
  await openProjectView(page,'decisions');
  await page.locator('#decision-search').waitFor();
  const decisionSearch = await page.locator('#decision-search').boundingBox();
  const decisionContext = await page.locator('[data-project-context]').boundingBox();
  verify('the summary does not displace decision search', !await page.locator('.story').evaluate(element => element.open) && decisionSearch.y < 500, JSON.stringify({ search:decisionSearch, context:decisionContext }));
  await page.locator('.story summary').click();
  verify('the decision summary opens in context', await page.locator('.story[open]').count() === 1);
  await page.locator('.story summary').click();
  await page.locator('#decision-search input').fill('export');
  await Promise.all([
    page.waitForResponse(response => response.url().endsWith('/api/v3/decision.search')
      && response.request().postDataJSON().repository_id === repositoryId
      && response.request().postDataJSON().query === 'export' && response.ok()),
    page.locator('#decision-search button[type="submit"]').click(),
  ]);
  await page.locator('#decisions-latest').waitFor();
  await page.waitForFunction(() => document.querySelector('main')?.textContent.includes('Exports are downloadable files'));
  verify('decisions search uses the current repository', daemon.calls.some((call) => call.operation === 'decision.search' && call.params.repository_id === repositoryId));
  await chooseRepository(page, 'a-very-long-deployment-name');
  await page.waitForFunction(() => location.hash.startsWith('#/projects/project-long-name?') && new URLSearchParams(location.hash.split('?')[1]).get('view')==='decisions');
  await page.locator('#decision-search').waitFor();
  verify('switching repository preserves the current aspect', (await page.locator('[data-project-title]').innerText()).startsWith('a-very-long'));
  await page.reload();
  await page.locator('#decision-search').waitFor();
  verify('reload retains repository and aspect', (await page.locator('[data-project-title]').innerText()).startsWith('a-very-long') && await page.locator('[data-project-view][aria-current]').innerText() === 'Decisions');
  await page.goBack();
  await page.locator('#decision-search').waitFor();
  verify('Back restores the prior repository', await page.locator('[data-project-title]').innerText() === 'repo-one');
  await openProjectView(page,'tests');
  await page.locator('.test-result').first().waitFor();
  if (viewport.width <= 760) {
    // Paging re-renders the list. Read the laid-out row in the same frame
    // that proves it is visible, including when a page has just arrived.
    const firstResultY = await page.waitForFunction(() => {
      const bounds = document.querySelector('.test-result')?.getBoundingClientRect();
      return bounds?.height ? {y:bounds.y} : null;
    }).then(result => result.jsonValue());
    verify('narrow layout puts results before the project drawer', !await page.locator('#project-rail').isVisible() && firstResultY.y < 330);
    await page.click('[data-project-toggle]');
    verify('repository drawer focuses search', await page.locator('[data-project-search]:focus').count() === 1);
    verify('open phone drawer keeps background controls inactive', await page.locator('#project-rail').getAttribute('aria-modal') === 'true' && await page.locator('#project-rail').getAttribute('role') === 'dialog' && await page.locator('.workspace-content').evaluate(element => element.inert));
    await page.keyboard.press('Escape');
    verify('Escape returns to the repository trigger', await page.locator('[data-project-toggle]:focus').count() === 1 && !await page.locator('#project-rail').isVisible());
    verify('closing the drawer restores background interaction', await page.locator('.workspace-content').evaluate(element => !element.inert && !element.hasAttribute('aria-hidden')) && await page.locator('#project-rail').getAttribute('role') === null);
    await page.click('[data-project-toggle]');
  }
  const overlappingLabels = await page.locator('[data-project-list] a').evaluateAll((elements) => elements.filter((element) => {
    const row = element.getBoundingClientRect();
    const text = element.querySelector('span:last-child').getBoundingClientRect();
    return text.top < row.top - 1 || text.bottom > row.bottom + 1;
  }).length);
  verify('long duplicate checkout paths stay inside their own repository rows', overlappingLabels === 0);
  await page.locator('[data-project-search]').fill('no-such-repository');
  await page.locator('[data-project-list-status]').getByText(/No matching/).waitFor();
  verify('search has a truthful empty state', await page.locator('[data-project-list] a').count() === 0 && await page.locator('[data-project-list]').getAttribute('aria-busy') === 'false');
  await page.locator('[data-project-search]').fill('repo-one');
  await page.locator('[data-project-list] a').first().waitFor();
  verify('search filters the shared list', await page.locator('[data-project-list] a').count() === 1);
  await page.locator('[data-project-search]').fill('');
  if (viewport.width <= 760) await page.click('[data-project-close]');
  await page.click('#nav-toggle');
  await page.locator('#nav a[data-view="health"]').click();
  await page.locator('.hi-host').waitFor();
  verify('host tools do not pretend to be repository-scoped', !await page.locator('[data-project-context]').isVisible());
  await page.click('#nav-toggle');
  verify('host navigation exposes the project destination', await page.locator('#nav a[data-view="projects"]').isVisible());
  await page.keyboard.press('Escape');
  await page.goBack();
  await page.locator('.test-result').first().waitFor();
  verify('browser Back from host tools remembers the repository and aspect', await page.locator('[data-project-title]').innerText() === 'repo-one' && new URL(page.url()).hash === `#/projects/project-repo-one?view=tests&repository=${repositoryId}`);
  await page.goto(`${baseUrl}#/glossary/${repositoryId}`);
  const glossaryAspect=page.locator('[data-project-view=glossary][aria-current]');
  await glossaryAspect.waitFor();
  await page.evaluate(() => new Promise(requestAnimationFrame));
  const {selectedAspect,aspectStrip}=await glossaryAspect.evaluate(element=>({selectedAspect:element.getBoundingClientRect().toJSON(),aspectStrip:element.parentElement.getBoundingClientRect().toJSON()}));
  verify('direct links reveal the entire selected aspect on narrow screens', selectedAspect.x >= aspectStrip.x - 1 && selectedAspect.x + selectedAspect.width <= aspectStrip.x + aspectStrip.width + 1);
  await page.goto(`${baseUrl}#/plan/${repositoryId}`);
  await page.locator('.plan-context').waitFor();
  await page.screenshot({ path: path.join(output, `workspace-${theme}-${viewport.width}.png`), fullPage: true });
  await page.route('**/api/v3/test.list', route => route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code: 'internal_error', message: 'Fixture Tests unavailable' } }) }));
  await page.goto(`${baseUrl}#/tests?repository=release-clone`);
  await page.reload();
  await page.locator('[data-project-view="tests"][aria-current="page"]').waitFor();
  await page.goto(`${baseUrl}#/plan/release-clone`);
  await page.locator('.plan-context').waitFor();
  verify('source heading survives unavailable Tests and a direct clone link', await page.locator('[data-project-title]').innerText() === 'repo-one');
  verify('a physical clone keeps its original Plan identity and its owning project',new URLSearchParams(new URL(page.url()).hash.split('?')[1]).get('repository')==='release-clone' && daemon.calls.some(c=>c.operation==='plan.overview' && c.params.repository_id==='release-clone'));
  verify('the rail lists the owning project once',await page.locator('[data-project-list] a').allTextContents().then(names=>names.filter(name=>name==='repo-one').length===1 && !names.includes('0.1.3-generated')));
  await page.screenshot({path:path.join(output, `project-physical-scope-${theme}-${viewport.width}.png`),fullPage:true,mask:[page.locator('#who-email')]});
  await page.unroute('**/api/v3/test.list');
  await isolateScenario(page, daemon, { ...scenario, delayMs: 1, delayOperations: ['plan.overview'] });
  await Promise.all([
    page.waitForRequest(request => request.url().endsWith('/api/v3/plan.overview')
      && request.postDataJSON().repository_id === repositoryId),
    page.goto(`${baseUrl}#/plan/${repositoryId}`),
  ]);
  await page.goto(`${baseUrl}#/health`);
  await page.locator('.hi-host').waitFor();
  daemon.releaseDelayed();
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  verify('navigation away aborts pending Plan data without overwriting the new route', page.url().endsWith('#/health') && await page.locator('.hi-host').isVisible() && await page.locator('.plan-context').count() === 0 && !await page.locator('[data-project-context]').isVisible());
  // Change the URL as the last metadata response resolves, before the browser
  // dispatches hashchange and aborts the old view. A late canonical URL rewrite
  // must not take the user back to the project they just left.
  const rapidNavigation = await page.evaluate(async (repository) => {
    const read = Response.prototype.json;
    let navigated = false;
    Response.prototype.json = async function (...args) {
      const body = await read.apply(this, args);
      if (!navigated && this.url.endsWith('/api/v3/plan.overview') && body.data?.repository_id === repository) {
        navigated = true;
        location.hash = '#/health';
      }
      return body;
    };
    try {
      history.replaceState(null, '', '#/deployments?repository=' + repository);
      await window.render();
      return { navigated, hash: location.hash };
    } finally { Response.prototype.json = read; }
  }, repositoryId);
  verify('a project resolution finishing before hashchange preserves the latest navigation', rapidNavigation.navigated && rapidNavigation.hash === '#/health', JSON.stringify(rapidNavigation));
  verify('no uncaught browser errors', errors.length === 0, errors.join('; '));
}

// Non-browser guards for this existing acceptance harness; no installed daemon is used.
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url) && process.argv.includes('--self-test')) {
  const { default: test } = await import('node:test');
  const { default: assert } = await import('node:assert/strict');
  await test('scenario reset follows document departure and completed fixture drain', async () => {
    const order = [], scenario = {};
    let finishDrain;
    const isolation = isolateScenario({ goto: async url => { order.push(url); } }, {
      drain: () => new Promise(resolve => { order.push('drain'); finishDrain = resolve; }),
      setScenario: value => { assert.equal(value, scenario); order.push('reset'); },
    }, scenario);
    await Promise.resolve();
    assert.deepEqual(order, ['about:blank', 'drain']);
    finishDrain(); await isolation;
    assert.deepEqual(order, ['about:blank', 'drain', 'reset']);
    await assert.rejects(isolateScenario({ goto: async () => {} }, { drain: async () => { throw new Error('not idle'); }, setScenario: () => assert.fail('reset after failed drain') }, scenario), /not idle/);
  });
  await test('loading admission accepts only the intended document, origin, method and operation', () => {
    const url = 'http://console.example.test/#/tests/fixture', frame = { url: () => url }, page = { mainFrame: () => frame };
    const request = { url: () => 'http://console.example.test/api/v3/test.evidence.lookup', frame: () => frame, method: () => 'POST' };
    const accepts = value => currentDocumentRequest(value, page, url, ['test.evidence.get', 'test.evidence.lookup']);
    assert.equal(accepts(request), true);
    for (const wrong of [{ frame: () => ({ url: () => url }) }, { method: () => 'GET' }, { url: () => 'http://other.example.test/api/v3/test.evidence.lookup' }, { url: () => 'http://console.example.test/api/v3/plan.overview' }]) assert.equal(accepts({ ...request, ...wrong }), false);
    assert.equal(currentDocumentRequest(request, page, url + '-old'), false);
    assert.equal(currentDocumentRequest({ ...request, url: () => 'http://console.example.test/api/v3/user.whoami' }, page, url), false);
  });
  await test('Plan guards require a scoped read and catch duplicate headers, aggregate reads and Tests barriers', () => {
    const header = { operation: 'plan.overview', params: { headers_only: true } };
    const scoped = { operation: 'plan.overview', params: { repository_id: 'fixture', after_sequence: 100 } };
    assert.equal(planReadEvidence([header, scoped, scoped]).valid, true);
    assert.equal(planReadEvidence([scoped]).valid, true);
    for (const calls of [[], [header, header], [header, { operation: 'plan.overview', params: {} }], [header, { operation: 'test.list', params: {} }]]) assert.equal(planReadEvidence(calls).valid, false);
    const safe = relevantCalls(Array.from({ length: 20 }, () => ({ ...header, client: { identity: 'private' }, params: { ...header.params, query: 'private', cookie: 'private' } })));
    assert.equal(safe.length, 16);
    assert.equal(JSON.stringify(safe).includes('private'), false);
    assert.equal(relevantCalls([{ ...header, params: { repository_id: 'x'.repeat(500), headers_only: { private: true } } }])[0].params.repository_id.length, 80);
    assert.equal(JSON.stringify(relevantCalls([{ ...header, params: { headers_only: { private: true } } }])).includes('private'), false);
    const listeners = {};
    const pending = watchStartupAssets({ on: (event, listener) => { listeners[event] = listener; } });
    const request = path => ({ url: () => `https://example.test/${path}?private`, resourceType: () => 'fetch' });
    const manifest = request('locales/manifest.json'), catalog = request('locales/private.json');
    for (const asset of [manifest, catalog, request('api/v3/private')]) listeners.request(asset);
    assert.deepEqual(pending(), ['locale-manifest', 'locale-catalog']);
    listeners.requestfailed(manifest);
    listeners.requestfinished(catalog);
    assert.deepEqual(pending(), []);
    for (let i=0; i<20; i++) listeners.request(request('locales/private.json'));
    assert.equal(pending().length, 16);
  });
}
