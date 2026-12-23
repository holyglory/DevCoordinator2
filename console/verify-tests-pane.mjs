import path from 'node:path';

// Opening a retained run can also load thumbnails for the other visible runs.
const logReads = new Set([
  'user.whoami', 'project.status', 'project.list', 'project.context', 'plan.overview',
  'test.list', 'test.status', 'test.capacity.get', 'test.log.retention.get',
  'test.log.catalog', 'test.log.tail', 'test.evidence.lookup', 'test.evidence.get', 'test.evidence.image',
  'test.artifact.catalog', 'test.artifact.file',
]);

export function isRetainedLogRead(origin, url, method) {
  const parsed = new URL(url);
  if (parsed.origin !== origin) return false;
  const prefix = '/api/v3/';
  if (!parsed.pathname.startsWith(prefix)) return method === 'GET';
  return method === 'POST' && logReads.has(parsed.pathname.slice(prefix.length));
}

// Exercise the same click and bounded reads in the fixture and on a retained
// run. Report counts and verdicts only, keeping log text and request bodies private.
export async function openRetainedLog(page, button, check) {
  const run = await button.getAttribute('data-run-id');
  const reply = operation => page.waitForResponse(response =>
    new URL(response.url()).pathname === '/api/v3/test.log.' + operation);
  const [catalog, first] = await Promise.all([reply('catalog'), reply('tail'), button.click()]);
  const {ok, data} = await catalog.json();
  const request = catalog.request().postDataJSON();
  check('The selected run has a bounded stream catalog', catalog.ok() && ok && run && request.run_id === run
    && request.limit === 100 && data.entries?.length > 0 && data.entries.length <= request.limit
    && data.entries.every(entry => (entry.log_ref || entry).run_id === run));
  const reader = page.locator('#test-logs-dialog[open] #test-log-read-result[aria-busy="false"]');
  await reader.waitFor();
  const picker = page.locator('#test-log-stream');
  const selected = Number(await picker.inputValue());
  const index = data.entries[selected]?.bytes > 0 ? selected : data.entries.findIndex(entry => entry.bytes > 0);
  check('An output stream is retained for this run', index >= 0 && first.ok() && (await first.json()).ok);
  let tail = first;
  if (index !== selected) {
    [tail] = await Promise.all([reply('tail'), picker.selectOption(String(index))]);
    await reader.waitFor();
  }
  const selector = data.entries[index].log_ref || data.entries[index];
  const params = tail.request().postDataJSON();
  const result = await tail.json();
  check('The latest read uses the selected catalog entry', tail.ok() && result.ok && result.data.segments?.length > 0
    && params.path === request.path && !params.cursor
    && ['run_id', 'check', 'phase', 'case', 'stream'].every(key => (selector[key] ?? null) === (params[key] ?? null)));
  const output = reader.locator('pre.log').first();
  await output.waitFor();
  const segment = result.data.segments[0];
  const content = segment.text ?? `base64:${segment.base64}`;
  check('The reader shows the selected output', await output.evaluate((pre, text) =>
    pre.textContent.length > 0 && (pre.closest('.structured') !== null
      || pre.textContent === text.replace(/\r\n?/g, '\n')), content));
}

export async function verifyTestsDesign({ page, daemon, check, scenario, baseUrl, output, theme, viewport }) {
  const verify = (name, condition, detail = '') => check(`tests ${theme} ${viewport.width}: ${name}`, condition, detail);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.goto('about:blank');
  await daemon.drain();
  daemon.setScenario({ ...scenario, testEmptyContinuation: true });
  const emptyTail = page.waitForRequest((request) => request.url().endsWith('/api/v3/test.list') && request.postDataJSON()?.after_worktree_id === 'w-empty').then(() => true, () => false);
  await page.goto(`${baseUrl}#/tests?repository=r0123456789abcdef`);
  verify('the pending final empty page never reports an empty ready collection', await emptyTail && await page.locator('#test-runs-collection').getAttribute('data-state') === 'loading' && !/No test runs yet/.test(await page.locator('#test-runs-collection').innerText()));
  daemon.releaseDelayed();
  await page.locator('#test-runs-collection[data-state="ready"]').waitFor();
  verify('empty results become ready only after the scoped cursor is exhausted', /No test runs yet/.test(await page.locator('#test-runs-collection').innerText()) && daemon.calls.filter((call) => call.operation === 'test.list').every((call) => call.params.repository_id));
  daemon.setScenario({ ...scenario, admission: true, testSweepJourney: true });
  await page.goto('about:blank');
  const tail = page.waitForRequest((request) => request.url().endsWith('/api/v3/test.list') && request.postDataJSON()?.after_worktree_id === 'w3').then(() => true, () => false);
  await page.goto(`${baseUrl}#/tests?repository=r0123456789abcdef`);
  await page.locator('[data-test-run-id="t20260101T000030Z-complete1"]').waitFor();
  await page.locator('[data-test-run-id="t20260101T000030Z-complete1"]').evaluate(element => element.scrollIntoView({ block: 'end' }));
  verify('the next unloaded page is held beyond the inspected frontier', await tail);
  daemon.mutateTestSweep();
  await page.locator('[data-test-run-id="t20260101T000010Z-active2"]').waitFor({ timeout: 15000 });
  await page.locator('[data-test-run-id="t20260101T000020Z-external"]').waitFor({ timeout: 15000 });
  await page.locator('[data-test-run-id="t20260101T000030Z-complete2"]').waitFor({ timeout: 15000 });
  verify('active status updates do not starve empty or completed inspected ranges', await page.locator('[data-test-run-id="t20260101T000030Z-complete1"]').count() === 0 && daemon.calls.some((call) => call.operation === 'test.status'));
  verify('a shifted page boundary leaves no gap or repeated fetch beyond the loaded frontier', daemon.calls.some((call) => call.operation === 'test.list' && call.params.after_worktree_id === 'w05') && daemon.calls.filter((call) => call.operation === 'test.list' && call.params.after_worktree_id === 'w3').length === 1);
  daemon.releaseDelayed();
  daemon.setScenario({ ...scenario, earlierEvidence: true, admission: true, testPaged: true, testPagingJourney: true });
  await page.goto(`${baseUrl}#/tests`);
  const firstStarted = Date.now();
  await chooseRepository(page, 'repo-one');
  await page.waitForSelector('.test-result');
  verify('Tests renders its scoped first result before a held continuation', await page.locator('#test-runs-collection').getAttribute('data-state') === 'ready' && await page.locator('.test-result').count() === 1 && daemon.calls.filter((call) => call.operation === 'test.list').every((call) => call.params.repository_id), `${Date.now() - firstStarted}ms to first result`);
  daemon.releaseDelayed();
  await page.locator('[data-test-run-id="t20260101T000050Z-later1"]').waitFor();
  verify('scroll continuation follows empty cursor pages without losing later results', daemon.calls.some((call) => call.operation === 'test.list' && call.params.after_worktree_id === 'w1-sparse') && await page.locator('.test-result').count() === 2);
  daemon.setScenario({ ...scenario, earlierEvidence: true, admission: true, testPaged: true, testPagingJourney: true, testPageFailure: true });
  await page.reload();
  await page.locator('#test-live-status').filter({ hasText: /Fixture next page unavailable/ }).waitFor();
  verify('continuation errors preserve real results and stay visible', await page.locator('.test-result').count() === 1 && !/No test runs yet/.test(await page.locator('#test-runs-collection').innerText()));
  daemon.setScenario({ ...scenario, earlierEvidence: true, admission: true, testPaged: true, testPagingJourney: true });
  try {
    // Observe both waits immediately. A startup failure must reach the
    // journey report even if the request times out before the first row.
    const [pending] = await Promise.all([
      page.waitForRequest(request => request.url().endsWith('/api/v3/test.list')
        && request.postDataJSON()?.repository_id === 'r0123456789abcdef'
        && request.postDataJSON()?.after_worktree_id === 'w1'),
      page.reload().then(() => page.locator('.test-result').waitFor()),
    ]);
    const [cancelled] = await Promise.all([
      page.waitForEvent('requestfailed', { predicate: request => request === pending }),
      openProjectView(page, 'plan').then(() => page.locator('.plan-context').waitFor()),
    ]);
    verify('navigation cancels the pending page and retains the destination',
      cancelled.failure()?.errorText === 'net::ERR_ABORTED'
      && await page.locator('.tests-workspace').count() === 0 && await page.locator('.plan-context').isVisible());
  } catch (error) {
    const state = await page.evaluate(() => ({
      workspace: Boolean(window.DevCoordinatorWorkspace),
      results: document.querySelectorAll('.test-result').length,
      retry: Boolean(document.querySelector('main > button')),
      plan: Boolean(document.querySelector('.plan-context')),
    }));
    throw new Error(`Tests continuation cancellation failed (${error.name}). State ${JSON.stringify(state)}. Browser errors ${errors.length}`, {cause:error});
  } finally {
    daemon.releaseDelayed();
  }
  daemon.setScenario({ ...scenario, earlierEvidence: true, admission: true, testPaged: true });
  await page.goto(`${baseUrl}#/tests?repository=r0123456789abcdef`);
  await page.locator('.test-result').waitFor();
  verify('Tests uses the shared repository workspace', await page.locator('.workspace-tests-heading h1').innerText() === 'Tests' && await page.locator('.test-repository-list, [data-project-picker]').count() === 0);
  verify('the selected repository is not repeated over results', !/repo-one|Latest results|Latest test runs|Repositories/.test(await page.locator('#test-runs-collection').innerText()));
  const firstResult = await page.locator('.test-result-summary').first().boundingBox();
  const context = await page.locator('[data-project-context]').boundingBox();
  verify('results follow the project directory and the first summary fits in the initial viewport',
    firstResult.y < context.y + context.height + 160 && firstResult.y + firstResult.height <= viewport.height,
    JSON.stringify({ firstResult, context, height: viewport.height }));
  verify('no overflow', await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await page.locator('.test-detail summary').first().click();
  verify('queued checks show waiting without a false executing duration', /waiting/i.test(await page.locator('.test-check').first().innerText()) && !/running|executing|process time/i.test(await page.locator('.test-check').first().innerText()));
  await page.locator('.test-detail summary').first().click();

  const grouping = await page.evaluate(() => {
    const source = { key: 'verified-origin', name: 'actual-project' };
    return window.DevCoordinatorTests.groupRuns([
      { run_id: 'older', repository_id: 'clone1', repository_source: source, display_name: 'uuid-folder', started_at: '2026-09-06T00:00:00Z' },
      { run_id: 'unrelated', repository_id: 'other', display_name: 'actual-project', started_at: '2026-09-05T00:00:00Z' },
      { run_id: 'newer', repository_id: 'clone2', repository_source: source, display_name: 'another-folder', started_at: '2026-09-07T00:00:00Z' },
    ]).map((group) => ({ name: group.name, runs: group.runs.map((run) => run.run_id) }));
  });
  verify('verified origins group clones, not unrelated names, and newest comes first', grouping.length === 2 && grouping[0].name === 'actual-project' && grouping[0].runs.join() === 'newer,older');
  await page.locator('.test-thumbnail').first().waitFor();
  verify('previews need no result disclosure', await page.locator('details.test-detail[open]').count() === 0 && await page.locator('.test-thumbnail').count() === 4);
  verify('earlier screenshots keep provenance', /Earlier run/.test(await page.locator('.test-preview-provenance').innerText()));
  const dimensions = await page.locator('.test-thumbnail img').first().boundingBox();
  verify('thumbnails stay small', dimensions.width <= 112 && dimensions.height <= 76);
  await page.locator('.test-thumbnail').nth(1).click();
  await page.locator('[data-gallery-image]:visible').waitFor();
  const currentImage = async () => {
    const target = await page.locator('[data-gallery-footer] a').getAttribute('href');
    const [path, query] = target.split('?');
    const params = new URLSearchParams(query);
    if (path !== '#/projects/project-repo-one' || params.get('view') !== 'tests'
      || params.get('repository') !== 'r0123456789abcdef' || params.get('evidence') !== 't20251231T000000Z-abc111'
      || params.get('worktree') !== 'w1') return null;
    return params.get('image');
  };
  verify('preview is focused and links to the exact image', await page.locator('.test-image-preview:focus-within').count() === 1 && await currentImage() === '2'.repeat(64));
  verify('gallery includes every viewport and full-page screenshot', await page.locator('[data-gallery-index]').count() === 8);
  await page.getByRole('button', { name: 'Next screenshot', exact: true }).click();
  verify('next advances to the next exact image', await currentImage() === '2'.repeat(63) + 'f');
  await page.getByRole('button', { name: 'Previous screenshot', exact: true }).click();
  verify('previous returns to the selected image', await currentImage() === '2'.repeat(64));
  await page.keyboard.press('End');
  await page.locator('[data-gallery-image]:visible').waitFor();
  verify('keyboard navigation reaches the last thumbnail', await page.locator('[data-gallery-index="7"]').getAttribute('aria-pressed') === 'true');
  verify('selected thumbnail scrolls into view', await page.locator('[data-gallery-index="7"]').evaluate((element) => { const bounds = element.getBoundingClientRect(); const rail = element.parentElement.getBoundingClientRect(); return bounds.left >= rail.left - 1 && bounds.right <= rail.right + 1; }));
  await page.keyboard.press('ArrowRight');
  verify('navigation wraps without closing the gallery', await page.locator('[data-gallery-index="0"]').getAttribute('aria-pressed') === 'true');
  await page.locator('[data-gallery-index="2"]').click();
  verify('thumbnail selection updates the viewer link', await currentImage() === '2'.repeat(64));
  await page.keyboard.press('Escape');
  verify('closing preview returns to the thumbnail', await page.locator('.test-thumbnail:focus').count() === 1 && await page.locator('.test-image-preview').count() === 0);
  await page.locator('.test-thumbnail').nth(1).click();
  daemon.calls.length = 0;
  await page.locator('.test-image-preview a').click();
  await page.waitForSelector('.evidence-workspace');
  verify('commenter opens the exact earlier run', daemon.calls.some((call) => call.params.run_id === 't20251231T000000Z-abc111' && (call.operation === 'test.evidence.get' && call.params.path === '/srv/repos/repo-one' || call.operation === 'test.evidence.lookup' && call.params.worktree_id === 'w1')) && page.url().includes('t20251231T000000Z-abc111'));
  verify('commenter selects the clicked screenshot', await page.locator('[data-evidence-viewport][aria-pressed=true]').getAttribute('data-evidence-viewport') === 'mobile');
  await page.goto(`${baseUrl}#/tests`);
  daemon.calls.length = 0;
  await chooseRepository(page, 'a-very-long-deployment-name');
  await page.waitForSelector('[data-test-run-id="t20260101T000100Z-def456"]');
  verify('repository switching selects only its test results', await page.locator('.test-result').count() === 1);
  await page.reload();
  await page.waitForSelector('.test-result');
  verify('repository selection survives reload', !/repo-one/.test(await page.locator('[data-project-title]').innerText()));
  await page.click('#test-run-open');
  await page.locator('#test-run-form [name=tier]').selectOption('development');
  const priorTime = await page.locator('.test-result time').getAttribute('datetime');
  await page.waitForFunction((before) => document.querySelector('.test-result time')?.getAttribute('datetime') !== before, priorTime);
  verify('background refresh retains inline choices and focus', await page.locator('#test-run-form [name=tier]').inputValue() === 'development' && await page.locator('#test-run-form:focus-within').count() === 1);
  await page.locator('#test-run-form [data-cancel]').click();
  daemon.setScenario({ ...scenario, denied: true });
  await page.getByRole('button', { name: 'Run again', exact: true }).click();
  await page.locator('.test-action-error').filter({ hasText: /requires/ }).waitFor();
  verify('denied reruns preserve the result and explain the failure inline', await page.locator('.test-result-summary>.badge').textContent() === 'failed' && await page.locator('dialog[open]').count() === 0);
  daemon.setScenario({ ...scenario, earlierEvidence: true, supersededRun: 't20260101T000200Z-cab321',
    delayMs: true, delayOperations: ['test.log.tail'] });
  daemon.calls.length = 0;
  await page.getByRole('button', { name: 'Run again', exact: true }).click();
  await page.waitForFunction(() => !document.querySelector('[data-test-start]')?.disabled);
  verify('rerun acts directly on the exact checkout, named test and tier', daemon.calls.some((call) => call.operation === 'test.start' && call.params.path.includes('a-very-long-deployment-name') && call.params.test === 'ui-release' && call.params.tier === 'release') && await page.locator('#test-run-dialog').count() === 0);
  verify('replacement names the exact cancelled run', await page.locator('.test-replacement-notice').innerText() === 'Previous run t20260101T000200Z-cab321 was cancelled by this start.');
  await chooseRepository(page, 'repo-one');
  const reader = page.locator('#test-logs-dialog[open] #test-log-read-result');
  try {
    await page.getByRole('button', { name: 'Logs', exact: true }).click();
    await reader.waitFor();
    verify('logs open immediately while the first read is pending',
      await reader.getAttribute('aria-busy') === 'true' && await reader.locator('pre.log').count() === 0);
  } finally {
    daemon.releaseDelayed();
  }
  await page.locator('#test-logs-dialog[open] #test-log-read-result[aria-busy="false"]').waitFor();
  verify('the first log read displays the failed assertion without another click',
    await reader.locator('pre.log').filter({ hasText: 'assertion failed' }).count() > 0);
  await page.keyboard.press('Escape');
  await page.locator('.test-detail>summary').click();
  verify('technical metadata is optional', await page.locator('.test-technical').isVisible());
  daemon.setScenario({ ...scenario, earlierEvidence: true, testFinished: true });
  await page.waitForFunction(() => document.querySelector('.test-result-summary>.badge')?.textContent === 'passed');
  verify('live completion retains expanded details', await page.locator('.test-technical').isVisible());
  await page.click('#test-run-open');
  await page.waitForSelector('#test-run-form');
  verify('run choices appear in place without a dialog', await page.locator('#test-run-form:focus-within').count() === 1 && await page.locator('#test-run-form [name=tier]').inputValue() === 'release');
  await page.locator('#test-run-form [name=tier]').selectOption('pre-merge');
  daemon.calls.length = 0;
  await page.locator('#test-run-form button[type=submit]').click();
  await page.waitForSelector('#test-run-form', { state: 'detached' });
  verify('selected test and validation are submitted', daemon.calls.some((call) => call.operation === 'test.start' && call.params.test === 'unit' && call.params.path === '/srv/repos/repo-one' && call.params.tier === 'pre-merge'));
  await page.click('#test-run-open');
  await page.locator('#test-run-form [data-cancel]').click();
  verify('cancel restores run action focus', await page.locator('#test-run-open:focus').count() === 1);
  await revealTestSettings(page);
  await page.click('#test-capacity-open');
  await page.waitForSelector('#test-capacity-dialog[open]');
  await page.click('#test-capacity-cancel');
  await revealTestSettings(page);
  await page.click('#test-log-retention-open');
  await page.waitForSelector('#test-log-retention-dialog[open]');
  await page.keyboard.press('Escape');
  await page.keyboard.press('Escape');
  verify('settings dismiss with keyboard', await page.locator('.test-settings[open]').count() === 0);
  await page.screenshot({ path: path.join(output, `tests-pane-${theme}-${viewport.width}.png`), fullPage: true });
  await page.click('#theme-toggle');
  await page.reload();
  await page.waitForSelector('.test-results');
  verify('theme persists', await page.getAttribute('html', 'data-theme') !== theme);
  daemon.setScenario(scenario);
  await page.reload();
  await chooseRepository(page, 'repo-one');
  daemon.calls.length = 0;
  await page.getByRole('button', { name: 'Stop run', exact: true }).click();
  await page.waitForFunction(() => document.querySelector('.test-result-summary>.badge')?.textContent === 'cancelled');
  verify('stopping updates the exact run and removes its stop action', daemon.calls.some((call) => call.operation === 'test.stop' && call.params.path === '/srv/repos/repo-one') && await page.getByRole('button', { name: 'Stop run', exact: true }).count() === 0);
  daemon.setScenario({ ...scenario, empty: true });
  await page.reload();
  await page.getByText('No test runs yet.', { exact: true }).waitFor();
  verify('empty state is honest', await page.locator('#test-run-open').isDisabled());
  daemon.setScenario({ ...scenario, error: true });
  await page.reload();
  await page.waitForSelector('main .notice');
  verify('failed reads show no fake results', await page.locator('.test-result').count() === 0);
  daemon.setScenario(scenario);
  await page.getByRole('button', { name: 'Retry', exact: true }).click();
  await page.waitForSelector('.test-result');
  daemon.setScenario({ ...scenario, denied: true, admin: false });
  await page.reload();
  await page.waitForSelector('main .notice.denied');
  verify('authorization still gates the collection', await page.locator('[data-test-start], #test-run-open').count() === 0);
  if (await page.getAttribute('html', 'data-theme') !== theme) await page.click('#theme-toggle');
  daemon.setScenario({ ...scenario, phaseTimings: true, databasePhases: true });
  await page.reload();
  await chooseRepository(page, 'repo-one');
  await page.locator('.test-detail summary').first().click();
  const phaseTable = page.getByRole('table', { name: 'Phase durations' });
  verify('phase reporting distinguishes execution from elapsed time', (await phaseTable.getByRole('row').nth(1).innerText()).replace(/\s+/g, ' ').trim() === 'Build 6s 4s');
  verify('an unmeasured phase span stays unavailable', (await phaseTable.getByRole('row').nth(2).innerText()).includes('Unavailable'));
  verify('composed target names remain visible', /Alpha \+ Beta/i.test(await page.locator('.test-result-name').first().innerText()));
  verify('partial evidence is labeled as selected checks', /Selected checks/.test(await page.locator('.test-run-time').first().innerText()));
  verify('case preparation failures show skipped execution and successful cleanup', /Database setup.*failed.*Execution.*Not run.*Cleanup.*passed/s.test(await page.locator('.test-case').innerText()));
  verify('a blocked database consumer is described as not run', /Not run/.test(await page.locator('.test-check').filter({hasText:'Skipped database check'}).innerText()));
  verify('short phase durations remain measurable', /200ms/.test(await page.locator('.test-case').innerText()) && /50ms/.test(await page.locator('.test-case').innerText()));
  verify('phase details fit this viewport', await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await page.screenshot({ path: path.join(output, `tests-case-phases-${theme}-${viewport.width}.png`), fullPage: true });
  await page.getByRole('button', { name: 'Logs', exact: true }).click();
  await page.locator('#test-logs-dialog[open] .test-log-scroll').waitFor();
  for (const [phase, label] of [['fixture', 'Database setup'], ['cleanup', 'Cleanup']]) {
    daemon.calls.length = 0;
    await page.locator('#test-log-stream').selectOption({ label: `Database cases · missing-seed · ${label} · Error output` });
    await page.waitForFunction(() => document.querySelector('#test-log-read-result')?.getAttribute('aria-busy') === 'false');
    verify(`${label} opens the exact case output`, daemon.calls.some((call) => call.operation === 'test.log.tail' && call.params.check === 'database-cases' && call.params.case === 'missing-seed' && call.params.phase === phase));
  }
  await page.keyboard.press('Escape');
  daemon.setScenario({ ...scenario, phaseTimings: true, testFinished: true, supersededRun: 't20260101T000200Z-cab321' });
  await page.reload();
  await chooseRepository(page, 'repo-one');
  await page.click('#test-run-open');
  daemon.calls.length = 0;
  await page.locator('#test-run-form [name=tier]').selectOption('development');
  await page.locator('#test-run-form button[type=submit]').click();
  await page.locator('#test-run-form').waitFor({ state: 'detached' });
  verify('run form preserves a composed target selection', daemon.calls.some((call) => call.operation === 'test.start' && call.params.targets?.join() === 'alpha,beta' && call.params.test === undefined && call.params.tier === 'development'));
  verify('Run tests restores the complete graph after a focused result', daemon.calls.some((call) => call.operation === 'test.start' && call.params.checks === undefined && call.params.cases === undefined));
  verify('run form retains the replacement notice after refresh', /t20260101T000200Z-cab321/.test(await page.locator('.test-replacement-notice').innerText()));
  verify('no browser exceptions', errors.length === 0, errors.join('; '));
}

export async function revealTestRows(page) {
  await page.waitForSelector('.test-result-summary');
}

export async function revealTestSettings(page) {
  const [path, query] = new URL(page.url()).hash.split('?');
  const view = new URLSearchParams(query).get('view');
  if (path === '#/tests' || (path.startsWith('#/projects/') && view === 'tests')) {
    const settings = page.locator('details.test-settings');
    await settings.waitFor();
    if (!await settings.evaluate(element => element.open)) await settings.locator('summary').click();
  } else if (path !== '#/admin') {
    await page.locator('#nav-toggle').click();
    await page.locator('#nav-admin').click();
  }
  await page.locator('#test-capacity-open').waitFor();
}

export async function chooseRepository(page, name) {
  const link=page.locator('[data-project-list] a').filter({hasText:name}).first();
  await link.waitFor({state:'attached'});
  if (!await link.isVisible()) await page.locator('[data-project-toggle]').click();
  await link.click();
  await page.waitForFunction(value=>document.querySelector('[data-project-title]')?.textContent.includes(value),name);
}

export async function openProjectView(page, view) {
  const link=page.locator(`[data-project-view="${view}"]`);
  await link.waitFor({state:'attached'});
  if(!await link.isVisible()) await page.locator('[data-project-directory-toggle]').click();
  await link.click();
}
