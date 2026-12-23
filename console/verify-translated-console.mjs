import fs from 'node:fs/promises';
import path from 'node:path';
import { formatMessage } from './i18n-core.mjs';

// Measure native labels in the same font and container as the real control.
// The selected option may fit while another translated option is cut off.
function clippedLabels(selector) {
  const clipped = [];
  for (const field of document.querySelectorAll(selector)) {
    if (!field.clientWidth) continue;
    const select = field.matches('select');
    const measure = document.createElement('span');
    const style = getComputedStyle(field);
    const hidden = 'position:fixed;visibility:hidden;left:0;top:0;width:max-content!important;max-width:none!important;min-width:0!important;white-space:pre';
    measure.style.cssText = hidden;
    measure.style.font = select ? style.font : getComputedStyle(field, '::placeholder').font;
    measure.style.letterSpacing = style.letterSpacing;
    field.after(measure);
    const labels = select ? Array.from(field.options, option => option.label) : [field.placeholder];
    const width = Math.max(...labels.map(label => {
      measure.textContent = label;
      return measure.getBoundingClientRect().width;
    }));
    measure.remove();
    let available = field.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
    if (select) {
      // Measure the native arrow and padding independently. Browsers can
      // underestimate the room required by the longest translated label.
      const empty = field.cloneNode(false);
      empty.append(new Option(''));
      empty.style.cssText = hidden;
      field.after(empty);
      available = field.getBoundingClientRect().width - empty.getBoundingClientRect().width;
      empty.remove();
    }
    if (width > available + 1) clipped.push({ id: field.id || selector, over: Math.ceil(width - available) });
  }
  return clipped;
}

export async function verifyTranslatedConsole({ page, daemon, scenario, check, baseUrl, output, theme, viewport }) {
  const locale = process.env.CONSOLE_VERIFY_LOCALE || 'uk';
  const verify = (name, pass, detail = '') => check(`Translated ${locale} ${theme} ${viewport.width}: ${name}`, pass, detail);
  const manifest = JSON.parse(await fs.readFile(new URL('./locales/manifest.json', import.meta.url)));
  // A draft may be verified against its actual files before public admission.
  const entry = manifest.locales.find(entry => entry.tag === locale);
  if (!entry) throw new Error('Unknown test locale');
  entry.status = 'enabled';
  await page.route('**/locales/manifest.json', route => route.fulfill({ json: manifest }));
  const catalogs = {};
  for (const [ns, files] of Object.entries(entry.files)) {
    catalogs[ns] = Object.assign({}, ...await Promise.all(files.map(file => fs.readFile(new URL('./locales/' + file, import.meta.url), 'utf8').then(JSON.parse))));
  }
  await page.addInitScript(tag => localStorage.setItem('dc2-locale', tag), locale);
  const errors = []; page.on('pageerror', error => errors.push(error.message));
  const repository = 'r0123456789abcdef';
  // A startup failure can precede every translated assertion. Record only
  // the static asset category and failure, never a request URL or headers.
  const startupFailures = [];
  const recordFailure = (request, problem) => {
    const file = new URL(request.url()).pathname;
    const kind = file === '/locales/manifest.json' ? 'manifest' : file.startsWith('/locales/') ? 'catalog'
      : request.resourceType() === 'script' ? 'script' : null;
    if (kind && startupFailures.length < 16) startupFailures.push({ kind, problem });
  };
  page.on('requestfailed', request => recordFailure(request, request.failure()?.errorText?.match(/^net::ERR_[A-Z_]+$/)?.[0] || 'transport'));
  page.on('response', response => { if (response.status() >= 400) recordFailure(response.request(), response.status()); });
  // Loading Usage first would hide a missing shared translation on a
  // bookmarked Progress page. Hold its first read until we see the label.
  daemon.setScenario({ ...scenario, cacheState:'loading' });
  const lane = page.locator('[data-progress-evidence="tokens"]');
  const live = lane.locator('[role="status"][aria-live="polite"]');
  try {
    await page.goto(`${baseUrl}?entry=progress#/progress/${repository}`);
    await lane.waitFor().catch(error => {
      throw new Error(`Progress did not load (${error.name}). Static failures ${JSON.stringify(startupFailures)}. Browser errors ${errors.length}`, {cause:error});
    });
    verify('Opening Progress directly announces indexing in the selected language',
      !!catalogs.common.usageIndexingCache && await live.count() === 1
      && (await live.innerText()).includes(catalogs.common.usageIndexingCache)
      && (await live.innerText()).includes('87%')
      && (await lane.locator(':scope > strong').innerText()) === '—');
    verify('The loading message fits the visible part of the chart without panning', await live.evaluate(node => {
      const bounds = node.getBoundingClientRect();
      const clip = node.closest('.progress-chart-scroll').getBoundingClientRect();
      return bounds.left >= clip.left && bounds.right <= clip.right + 1 && node.scrollWidth <= node.clientWidth + 1;
    }));
    daemon.releaseDelayed();
    await lane.locator('.progress-evidence-chart').waitFor();
    const progress = catalogs.progress;
    const expectedTitles = [catalogs.common.label_tasks_finished_and_created, catalogs.common.label_planned_lines_completed_and_added];
    verify('Both chart titles and period controls use the selected language',
      JSON.stringify(await page.locator('.progress-lane-title').allTextContents()) === JSON.stringify(expectedTitles)
      && JSON.stringify(await page.locator('[data-progress-period]').allTextContents()) === JSON.stringify([progress.hour, progress.day, progress.week]));
    verify('The heading and scroll area name the loaded period in the selected language',
      await page.locator('.progress-pulse h2').innerText() === progress.heading_day
      && await page.locator('.progress-chart-scroll').getAttribute('aria-label') === progress.scrollableCharts + ' · ' + progress.day);
    const geometry = await page.locator('.progress-bar-line-chart').evaluateAll(charts => charts.map(chart => {
      const start = chart.querySelector('.progress-zero-line').getBoundingClientRect().left;
      const title = chart.querySelector('.progress-lane-title').getBoundingClientRect();
      const caption = chart.querySelector('.progress-lane-detail').getBoundingClientRect();
      return Math.ceil(Math.max(title.right - start, caption.right - start, title.bottom - caption.top));
    }));
    verify('Translated chart labels stay clear of each other and of the plotted values',
      geometry.length === 2 && geometry.every(overlap => overlap <= 0), JSON.stringify(geometry));
    const forecastWidths = viewport.width === 390 ? [320, 350, 560, 760, 1321, 1487, 390] : [viewport.width];
    for (const width of forecastWidths) {
      if (width !== page.viewportSize().width) await page.setViewportSize({ width, height: viewport.height });
      const problems = await page.locator('.progress-forecast').evaluate(async forecast => {
        // The project pane switches layout in a ResizeObserver.
        await document.fonts.ready;
        await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        const parts = [...forecast.querySelectorAll('.progress-forecast-summary > *, .progress-forecast-quality > *')];
        const issues = [];
        if (parts.length !== 5) issues.push('missing forecast field');
        const rects = part => [...part.querySelectorAll('span')].flatMap(label => [...label.getClientRects()]);
        for (const [index, part] of parts.entries()) {
          const bounds = part.parentElement.getBoundingClientRect();
          if (part.scrollWidth > part.clientWidth + 1) issues.push(`field ${index} overflows`);
          for (const box of rects(part)) {
            if (box.left < bounds.left - 1 || box.right > bounds.right + 1) issues.push(`field ${index} outside section`);
            for (const next of parts.slice(index + 1)) for (const other of rects(next)) {
              if (Math.min(box.bottom, other.bottom) - Math.max(box.top, other.top) > 1
                && Math.max(box.left, other.left) - Math.min(box.right, other.right) < 7) {
                issues.push(`field ${index} runs into the next label`);
              }
            }
          }
        }
        return issues;
      });
      verify(`Forecast dates, confidence, remaining work and quality stay separate at ${width}px`,
        problems.length === 0, problems.join(', '));
    }
    const tests = page.locator('[data-progress-evidence="tests"]');
    await tests.locator('[data-progress-point="2"]').focus();
    const tooltip = page.locator('#progress-point-tooltip');
    const labels = await tooltip.locator('dt').allTextContents();
    const rate = await page.evaluate(() => window.DevCoordinatorI18n.percent(.75));
    verify('The test tooltip identifies the rate, passes and total runs in order',
      await tooltip.isVisible() && labels.join('|') === [catalogs.common.label_test_pass_rate, progress.testsPassed, progress.recordedRuns].join('|')
      && (await tooltip.locator('dd').allTextContents()).join('|') === [rate, '3', '4'].join('|'), JSON.stringify(labels));
    const summary = lane.locator(':scope > strong');
    verify('The accessible token total describes the selected period',
      !!progress.measuredInPeriod && await summary.getAttribute('aria-label') === formatMessage(progress.measuredInPeriod,
        { label: catalogs.common.label_token_use, value: await summary.innerText() }, locale));
    await page.keyboard.press('Escape');
    const saved = await live.innerText();
    verify('The saved measurement replaces the loading message without opening Usage',
      Boolean(catalogs.common.usageSavedAt)
      && catalogs.common.usageSavedAt.split('{time}').every(piece => saved.includes(piece.trim()))
      && !saved.includes(catalogs.common.usageIndexingCache)
      && !await page.evaluate(() => performance.getEntriesByType('resource')
        .some(entry => new URL(entry.name).pathname.endsWith('/usage.json'))));
  } finally {
    daemon.releaseDelayed();
    daemon.setScenario(scenario);
  }
  await page.goto(`${baseUrl}?entry=performance#/projects/project-repo-one?view=performance&repository=${repository}&tree=w1`);
  const notice = page.locator('[data-worktree-unavailable]');
  await notice.waitFor();
  const noticeFits = section => section.scrollWidth <= section.clientWidth + 1
    && section.getBoundingClientRect().right <= document.documentElement.clientWidth + 1;
  verify('Direct Performance links explain repository coverage in the selected language',
    await notice.locator('strong').innerText() === catalogs.performance.repository_totals_3058a4
    && await notice.locator('p').innerText() === catalogs.performance.worktreeScope
    && catalogs.performance.worktreeScope.includes(catalogs.shell.allTrees)
    && await notice.evaluate(noticeFits)
    && !await page.locator('[data-performance-page]').count()
    && !await page.evaluate(() => performance.getEntriesByType('resource')
      .some(entry => new URL(entry.name).pathname.endsWith('/usage.json'))));
  const routes = ['deployments',`deployments?repository=${repository}`,'deployments/d0123456789abcdef',`plan/${repository}`,`progress/${repository}`,`usage/${repository}`,`performance/${repository}`,`decisions/${repository}`,`tests?repository=${repository}`,'health','health/containers','bugs','admin',`sketches/${repository}`,'storage'];
  for (const route of routes) {
    await page.goto(`${baseUrl}#/${route}`);
    await page.waitForFunction(() => !document.querySelector('.skeleton'));
    await page.locator('main h1, main .notice').first().waitFor();
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    verify(`${route}: locale is active`, await page.locator('html').getAttribute('lang') === locale);
    const marked = await page.locator('[data-i18n]').evaluateAll(nodes => nodes.filter(node => node.getBoundingClientRect().width).map(node => ({ key: node.dataset.i18n, args: JSON.parse(node.dataset.i18nArgs || '{}'), value: node.textContent })));
    const wrong = [];
    for (const item of marked) {
      const dot = item.key.indexOf('.'); const pattern = catalogs[item.key.slice(0,dot)]?.[item.key.slice(dot+1)];
      if (pattern == null || item.value !== formatMessage(pattern,item.args,locale)) wrong.push(item.key);
    }
    verify(`${route}: rendered bindings use the real translated catalog`, wrong.length === 0, wrong.join(', '));
    if (route === `deployments?repository=${repository}`) {
      const recorded = page.locator('[data-deployment-id="d0123456789abcdef"] .deployment-record-status');
      verify('A saved deployment state is not presented as a live observation',
        !!catalogs.deployments.recordedState && (await recorded.innerText()).includes(catalogs.deployments.recordedState)
        && (await recorded.innerText()).includes(catalogs.common.status_running));
    }
    if (route.startsWith('deployments') && route !== 'deployments') {
      const lifecycle = await page.locator('[data-cmd="deployment.start"], [data-cmd="deployment.stop"], [data-cmd="deployment.restart"]').evaluateAll(nodes => nodes.map(node => ({ action: node.dataset.cmd.split('.')[1], text: node.textContent })));
      verify(`${route}: lifecycle controls are localized`, lifecycle.length > 0 && lifecycle.every(item => item.text === catalogs.deployments['action_' + item.action]), JSON.stringify(lifecycle));
    }
    if (route.startsWith('usage/')) {
      await page.locator('.usage-metrics .k').first().waitFor();
      const toggle = page.locator('[data-usage-worktree-scope-toggle]');
      const selection = page.locator('.usage-worktree-scope-popover');
      const caption = await page.locator('.usage-coverage > .muted').innerText();
      const scope = catalogs.usage;
      verify('Worktree scope and the freshness of the measurement use the selected language',
        (await toggle.innerText()) === [scope.treeScope, scope.treeAll].join(' · ')
        && Boolean(scope.dataCurrent) && scope.dataCurrent.split('{time}').every(piece => caption.includes(piece.trim())));
      await toggle.focus();
      await page.keyboard.press('Enter');
      await selection.waitFor();
      const options = await selection.innerText();
      verify('Worktree options and actions are translated, including the accessible name',
        (await selection.getAttribute('aria-label')) === scope.treeScope
        && [scope.treeAll, scope.treeHelp, scope.treeClear, scope.treeApply, scope.treeNoDetail,
          scope.treeRegistered && formatMessage(scope.treeRegistered, { count: 3 }, locale)].every(text => text && options.includes(text)));
      for (const width of viewport.width === 390 ? [320, 350, 601, 721, 760, 761, 820, 1171, 390] : [viewport.width]) {
        if (viewport.width === 390) await page.setViewportSize({width, height:viewport.height});
        const fits = await selection.evaluate(dialog => {
          const fitsWidth = node => node.scrollWidth <= node.clientWidth + 1
            && node.getBoundingClientRect().left >= 0 && node.getBoundingClientRect().right <= innerWidth + 1;
          return [dialog, dialog.previousElementSibling, ...dialog.querySelectorAll('p, button, .usage-worktree-all small')]
            .every(fitsWidth);
        });
        verify(`Worktree scope keeps its explanation and controls readable at ${width}px`, fits);
      }
      await page.keyboard.press('Escape');
      verify('Worktree scope returns focus on Escape', await selection.isHidden()
        && await toggle.evaluate(element => document.activeElement === element));
      if (viewport.width === 390) {
        // A wide-enough dialog can still leave Apply below a short screen.
        // Open it again at each size, before a click can scroll it into view.
        for (const [width, height] of [[320, 568], [320, 730], [390, 664], [568, 320], [760, 590]]) {
          await page.setViewportSize({ width, height });
          await page.evaluate(() => window.scrollTo({ top: 0, behavior: 'instant' }));
          await toggle.focus();
          await page.keyboard.press('Enter');
          await selection.waitFor();
          verify(`Worktree actions are visible on open at ${width}×${height}`, await selection.evaluate(dialog => {
            const rect = dialog.getBoundingClientRect();
            const apply = dialog.querySelector('[data-usage-worktree-apply]').getBoundingClientRect();
            const hit = document.elementFromPoint(apply.x + apply.width / 2, apply.y + apply.height / 2);
            return rect.top >= 0 && rect.bottom <= innerHeight + 1
              && apply.bottom <= rect.bottom && Boolean(hit?.closest('[data-usage-worktree-apply]'));
          }));
          await page.keyboard.press('Escape');
        }
        await page.setViewportSize(viewport);
      }
      const metrics = await page.locator('.usage-metrics .k, .usage-metric-detail, .usage-model-pulse h2, .usage-outcome-pulse h2').allTextContents();
      verify('Usage prices, cache and provider labels use the selected language',
        [catalogs.usage.reportedByProvider, catalogs.usage.label_api_equivalent_estimate, catalogs.usage.label_cache_efficiency]
          .every(label => label && metrics.includes(label)), JSON.stringify(metrics));
      const models = page.locator('[data-usage-model-index]');
      if (await models.count()) {
        for (const width of viewport.width === 390 ? [320, 350, 601, 721, 760, 761, 820, 1171, 390] : [viewport.width]) {
          if (viewport.width === 390) await page.setViewportSize({width, height:viewport.height});
          const aligned = await page.locator('.usage-activity-table').evaluate(table => {
            const headers = table.querySelector('.usage-activity-head').children;
            const rows = [...table.querySelectorAll('.usage-activity-row')];
            const fits = el => el.clientWidth > 0 && el.scrollWidth <= el.clientWidth + 1;
            const readable = el => el && el.clientHeight <= 3 * parseFloat(getComputedStyle(el).lineHeight) + 1;
            // The decorative bar can collapse. The four headings must stay
            // aligned with their values, including the total token count.
            return table.closest('section').scrollWidth <= table.closest('section').clientWidth + 1
              && headers.length === 4 && table.querySelectorAll('[role="columnheader"]').length === 4
              && rows.length > 0 && rows.every(row => row.querySelectorAll('[role="cell"]').length === 3
                && readable(row.querySelector('[role="rowheader"]')) &&
                [0, 2, 3, 4].every((index, i) => {
                  const header = headers[i], value = row.children[index];
                  const a = header.getBoundingClientRect(), b = value.getBoundingClientRect();
                  return fits(header) && fits(value) && Math.abs(a.left - b.left) <= 1
                    && (i === 0 || Math.abs(a.right - b.right) <= 1);
                }));
          });
          verify(`Activity labels align with all token, price and percentage values at ${width}px`, aligned);
          const toolsFit = await page.locator('.usage-outcomes').evaluate(table =>
            table.scrollWidth <= table.clientWidth + 1 && [...table.children].every(row => {
              const [label, count, share] = row.children;
              return [label, count, share].every(cell => cell.scrollWidth <= cell.clientWidth + 1)
                && label.getBoundingClientRect().right <= count.getBoundingClientRect().left
                && count.getBoundingClientRect().right <= share.getBoundingClientRect().left;
            }));
          verify(`Tool results fit beside their counts and shares at ${width}px`, toolsFit);
          const costsFit = await page.locator('.usage-dashboard').evaluate(root => {
            const fit = selector => [...root.querySelectorAll(selector)].every(el =>
              !el.clientWidth || el.scrollWidth <= el.clientWidth + 1);
            const metrics = root.querySelector('.usage-metrics');
            const min = Number(metrics.dataset.uiVerifyMinContentInset);
            return min >= 12 && [...metrics.querySelectorAll('.usage-metric')].every(item =>
              parseFloat(getComputedStyle(item).paddingInlineStart) >= min
              && parseFloat(getComputedStyle(item).paddingInlineEnd) >= min)
              && fit('.usage-metric .k,.usage-metric .v,.usage-model-detail dl div')
              && fit('.usage-outcome-pulse .tablewrap,.usage-outcome-pulse th,.usage-outcome-pulse td,.usage-outcome-pulse td small')
              && fit('.usage-model-name small,.usage-model-amount,.usage-model-row .badge');
          });
          verify(`Translated model and outcome prices fit without cutting off counts or headings at ${width}px`, costsFit);
          const split = await page.locator('.usage-dashboard').evaluate(root => {
            const selectors = [
              '.usage-metric .v', '.usage-model-amount', '.usage-model-detail dd',
              '.usage-activity-row > strong', '.usage-activity-row > [role="cell"]:last-child',
              '.usage-outcome-pulse td:nth-child(3)', '.usage-outcome-pulse td:nth-child(4) > strong',
              '.usage-outcome-pulse td:nth-child(6)',
            ];
            // Width checks alone miss a currency code or percent sign
            // broken across lines inside a perfectly fitting cell.
            const wrapped = el => {
              const range = document.createRange();
              const text = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
              const lines = new Set();
              while (text.nextNode()) {
                range.selectNodeContents(text.currentNode);
                for (const rect of range.getClientRects()) if (rect.width) lines.add(Math.round(rect.top));
              }
              return lines.size > 1;
            };
            const issues = selectors.filter(selector => [...root.querySelectorAll(selector)].some(wrapped));
            const price = root.querySelector('.usage-metric:nth-child(2) .v');
            const context = document.createElement('canvas').getContext('2d');
            const style = getComputedStyle(price);
            context.font = [style.fontWeight, style.fontSize, style.fontFamily].join(' ');
            const larger = window.DevCoordinatorI18n.number(1605.25, { style: 'currency', currency: 'USD' });
            if (context.measureText(larger).width > price.clientWidth + 1) issues.push('four-digit price');
            return issues;
          });
          verify(`Token, cost and share measurements keep their units at ${width}px`, !split.length, split.join(', '));
        }
        const railLabels = await page.locator('.usage-rail > div:first-child > span:first-child').allTextContents();
        const toolLabels = await page.locator('.usage-outcomes > div:not(.usage-outcome-total) > span:first-child').allTextContents();
        verify('Time and tool results use the selected language',
          [catalogs.common.label_request_to_delivery_wall, catalogs.common.label_execution_wall_union, catalogs.common.label_summed_agent_active]
            .every(label => label && railLabels.includes(label))
          && toolLabels.length === 5 && ['completed', 'failed', 'blocked', 'cancelled', 'incomplete']
            .every((status, i) => catalogs.usage['tool_' + status] && toolLabels[i] === catalogs.usage['tool_' + status]));
        const bar = page.locator('[data-usage-chart-point]').first();
        await bar.focus();
        const hoverText = await page.locator('[data-usage-chart-tooltip]').innerText();
        verify('The chart describes the same estimate on keyboard focus and in the SVG',
          [catalogs.usage.phaseTokens, catalogs.usage.estimatedCost, catalogs.usage.chartHelp].every(text => hoverText.includes(text))
          && (await bar.locator('title').textContent()).includes(catalogs.usage.proportional));
        await models.last().click();
        const detail = await page.locator('[data-usage-model-detail]').innerText();
        verify('Selecting another model keeps the localized cost details',
          metrics.includes(catalogs.usage.modelCosts) && detail.includes(catalogs.common.cachedInput)
          && detail.includes(catalogs.common.apiEquivalentUsd) && detail.includes(catalogs.usage.unknownSamples));
      }
      const visible = await page.locator('main').innerText();
      await toggle.click();
      await selection.locator('[data-usage-worktree-id]').last().uncheck();
      const apply = selection.locator('[data-usage-worktree-apply]');
      await apply.click();
      const held = page.locator('.usage-worktree-unavailable');
      await held.waitFor();
      verify('Selecting a subset explains why totals cannot be attributed',
        (await toggle.innerText()).includes(formatMessage(scope.treeSelected, { count: 2 }, locale))
        && (await held.innerText()).includes(scope.treeWhy) && await held.evaluate(noticeFits)
        && !(await page.locator('.usage-metrics').count()));
      await toggle.click();
      await selection.locator('[data-usage-worktree-clear]').click();
      await apply.click();
      await held.locator('strong').getByText(scope.treeNone, { exact: true }).waitFor();
      verify('The empty selection explains how to restore usage', (await held.innerText()).includes(scope.treeChoose));
      await toggle.click();
      await selection.locator('[data-usage-worktree-all]').check();
      await apply.click();
      await page.locator('.usage-metrics .k').first().waitFor();
      verify('Selecting all worktrees restores the consolidated total', (await toggle.innerText()).includes(scope.treeAll)
        && !(await held.count()));
      if (locale !== 'en') verify('Usage coverage does not inject English environment nouns', !/\bconfigured Codex environment(s)?\b/i.test(visible), visible.match(/.{0,24}configured Codex environment.{0,24}/i)?.[0] || '');
    }
    if (route === 'bugs') {
      const fields = await page.locator('#bug-form label').evaluateAll(nodes => nodes.map(node => ({ field: node.querySelector('input,textarea').name, text: node.firstElementChild.textContent })));
      const keys = { component: 'component_ce54f0', summary: 'summary_8e76a9', expected: 'expected', actual: 'actual', steps: 'steps_1de3df' };
      verify('Bug report field labels are localized', fields.length === 5 && fields.every(item => item.text === catalogs.bugs[keys[item.field]]), JSON.stringify({formCount:await page.locator('#bug-form').count(), fields, expected: Object.fromEntries(Object.entries(keys).map(([field,key]) => [field,catalogs.bugs[key]]))}));
    }
    if (route === 'health') {
      const details = page.locator('.hi-repo-details').first();
      await details.locator('summary').click();
      const labels = await page.locator('.hi-repo-row [data-label]').evaluateAll(nodes => nodes.slice(0,3).map(node => node.dataset.label));
      verify('Health responsive metric names are localized', JSON.stringify(labels) === JSON.stringify([catalogs.health.cpu_db9a4c,catalogs.health.memory_c3963a,catalogs.health.storage_a69c4d]));
      const metrics = await details.locator('.hi-checkout small').first().innerText();
      verify('Health expanded checkout metrics are localized', metrics.includes(catalogs.health.memory_c3963a) && metrics.includes(catalogs.health.storage_a69c4d), metrics);
      await page.screenshot({path:path.join(output,`translated-health-${locale}-${theme}-${viewport.width}.png`),mask:[page.locator('#who-email')]});
    }
    if (route.startsWith('performance/')) {
      // Exercise either side of the compact header change and the project rail.
      // Long labels can cross a panel border without widening the document.
      const widths = viewport.width === 390 ? [320, 350, 601, 654, 820, 390] : [viewport.width];
      for (const width of widths) {
        if (width !== page.viewportSize().width) await page.setViewportSize({ width, height: viewport.height });
        const bounds = await page.evaluate(async () => {
          await document.fonts.ready;
          const heading = document.querySelector('.performance-heading');
          const panel = heading.closest('.performance-top').getBoundingClientRect();
          const controls = heading.querySelectorAll('h1 a, [data-performance-range], [data-performance-custom-open], [data-performance-refresh]');
          const boxes = Array.from(controls, node => node.getBoundingClientRect());
          const outside = Math.max(0, ...boxes.map(box => Math.max(panel.left - box.left, box.right - panel.right)));
          const invisible = boxes.some(box => !box.width || !box.height);
          const overlap = boxes.some((a, i) => boxes.slice(i + 1).some(b =>
            Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 1 && Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1));
          const centers = boxes.slice(1).map(box => box.top + box.height / 2);
          const aligned = centers.every(center => Math.abs(center - centers[0]) <= 1);
          const overflow = Array.from(document.querySelectorAll('.top .who, .performance-totals, .performance-section-head'),
            node => node.scrollWidth - node.clientWidth);
          return { count: boxes.length, outside, invisible, overlap, aligned, overflow: Math.max(...overflow) };
        });
        verify(`Translated Performance actions, totals and account controls fit at ${width}px`,
          bounds.count === 6 && bounds.outside <= 1 && !bounds.invisible && !bounds.overlap && bounds.aligned && bounds.overflow <= 1,
          JSON.stringify(bounds));
        const oneRow = await page.evaluate(() => {
          const top = document.querySelector('.top');
          const buttons = ['.brand', '#nav-toggle', '#language-toggle', '#theme-toggle', 'a[href="/auth/logout"]']
            .map(selector => top.querySelector(selector));
          const boxes = buttons.map(button => button.getBoundingClientRect());
          const centers = boxes.map(box => box.top + box.height / 2);
          const range = document.createRange();
          range.selectNodeContents(buttons[4].querySelector('span'));
          return top.clientHeight <= (innerWidth > 760 ? 68 : 64)
            && Math.max(...centers) - Math.min(...centers) <= 2
            && boxes.every((box, i) => box.width >= 24 && box.left >= 0 && box.right <= innerWidth
              && (!i || box.left >= boxes[i - 1].right) && buttons[i].scrollWidth <= buttons[i].clientWidth + 1)
            && [...range.getClientRects()].every(line => line.left >= boxes[4].left && line.right <= boxes[4].right);
        });
        verify(`Global header and account controls stay on one row at ${width}px`, oneRow);
        if (width > 760) {
          const search = await page.evaluate(clippedLabels, '[data-project-search]');
          verify(`Project search hint fits at ${width}px`, search.length === 0, JSON.stringify(search));
        }
      }
    }
    if (route.startsWith('performance/')) {
      const { common, performance } = catalogs;
      const table = page.locator('.performance-cost-matrix');
      await table.locator('tbody tr').first().waitFor();
      const headings = await table.locator('th').allTextContents();
      verify('The activity table includes localized cost and token columns',
        [performance.activity_38da15, common.label_tokens, common.apiEquivalentUsd].every(label => label && headings.includes(label))
        && (await table.innerText()).includes(performance.activityCostNote), JSON.stringify(headings));
      const button = page.locator('[data-performance-period-total] .performance-token-detail-button');
      await button.press('Enter');
      const panel = page.locator('[data-performance-period-total] .performance-token-popover');
      await panel.waitFor();
      const fields = await panel.locator('dt').allTextContents();
      verify('The token panel and its accessible name use the selected language',
        await panel.getAttribute('aria-label') === performance.tokenDetails
        && [common.inputTokens, common.cachedInput, common.outputTokens, performance.writeCost, performance.reasoningOutput]
          .every(label => label && fields.includes(label)), JSON.stringify(fields));
      await page.keyboard.press('Escape');
    }
    if (route.startsWith('sketches/') && viewport.width === 390) {
      const filters = page.locator('.mockup-search details');
      await filters.locator('summary').click();
      for (const width of [320, 350, 390, 420, 421]) {
        await page.setViewportSize({ width, height: viewport.height });
        const fit = await page.evaluate(() => {
          const controls = [...document.querySelectorAll('.mockup-search input[type="search"], .mockup-search>button, .mockup-search summary, .mockup-filters')];
          return controls.length === 4 && controls.every(node => {
            const rect = node.getBoundingClientRect();
            return rect.width && rect.left >= -1 && rect.right <= innerWidth + 1;
          }) && document.documentElement.scrollWidth <= innerWidth + 1;
        });
        verify(`Sketch search, Details and its filters fit at ${width}px`, fit);
      }
      await filters.locator('summary').click();
      await page.setViewportSize(viewport);
    }
    if (route === 'storage') {
      await page.locator('.storage-list[aria-busy="false"]').waitFor();
      const { storage } = catalogs;
      const empty = await page.locator('.storage-empty').innerText();
      verify('Storage inventory and search use the selected language', !!storage
        && await page.locator('.storage-heading h1').innerText() === storage.title
        && await page.locator('#storage-query').getAttribute('placeholder') === storage.search
        && empty.includes(storage.not_scanned) && !await page.locator('#storage-retry').count());
      const policyButton = page.locator('#storage-policy');
      await policyButton.click();
      const dialog = page.locator('dialog.storage-dialog[open]');
      await dialog.waitFor();
      const formText = await dialog.innerText();
      verify('Storage policy, backup floor and protection warning use the selected language', !!storage
        && await dialog.getAttribute('aria-label') === storage.policies
        && ['automatic_label','cache_days','other_days','backup_floor','policy_protection','cancel','save']
          .every(key => formText.includes(storage[key])));
      await dialog.locator('[data-cancel]').click();
      await dialog.waitFor({ state: 'detached' });
      verify('Closing the policy restores focus', await policyButton.evaluate(button => button === document.activeElement));
      await page.locator('#storage-query').fill('retained-copy');
      const inspect = page.locator('[data-storage-inspect]').first();
      await inspect.click();
      const facts = page.locator('.storage-inspector');
      verify('Storage identifies who manages the copy and why deployment data is protected',
        !!storage?.owner_recognized && !!storage.reason_retained_process_data
        && (await facts.locator('.storage-facts dd').allTextContents()).includes(storage.owner_recognized)
        && await facts.locator('.storage-reasons li').innerText() === storage.reason_retained_process_data
        && !await page.locator('[data-storage-select], #storage-delete').count());
      await facts.locator('#storage-close').click();
      verify('Closing the details restores focus to the inspected copy', await inspect.evaluate(button => button === document.activeElement));
      // Check the header and the body after the inventory has loaded. Text
      // can overlap the next column without widening the page.
      const widths = viewport.width === 390 ? [320, 600, 601, 900, 901, 1200, 1201, 390] : [viewport.width];
      for (const width of widths) {
        if (width !== page.viewportSize().width) await page.setViewportSize({ width, height: viewport.height });
        const bounds = await page.evaluate(async () => {
          await document.fonts.ready;
          const cells = [...document.querySelectorAll('.storage-table th, .storage-table td')].filter(cell => cell.clientWidth);
          const overflow = Math.max(...cells.map(cell => cell.scrollWidth - cell.clientWidth));
          const controls = [...document.querySelectorAll('.storage-heading .btn')].map(button => button.getBoundingClientRect());
          // A group header still spans six columns when the narrow layout
          // hides some of them. Catch a spare column squeezing the warning
          // into single letters even when every letter fits inside its cell.
          const labels = [...document.querySelectorAll('.storage-row .storage-safety>span:last-child')];
          const safety = labels.map(label => {
            const range = document.createRange();
            range.selectNodeContents(label);
            return { lines: range.getClientRects().length, gap: label.closest('tr').getBoundingClientRect().right
              - label.closest('td').getBoundingClientRect().right };
          });
          const name = document.querySelectorAll('.storage-row .storage-name > span:not(.ti)')[1]?.firstChild;
          const range = document.createRange();
          if (name) range.selectNodeContents(name);
          const nameLines = name?.textContent === 'PostgreSQL' ? range.getClientRects().length : 0;
          return { cells: cells.length, overflow, safety, nameLines, document: document.documentElement.scrollWidth - innerWidth,
            reachable: controls.length === 2 && controls.every(box => box.width && box.left >= -1 && box.right <= innerWidth + 1) };
        });
        verify(`Storage columns and actions fit at ${width}px`, bounds.cells > 0 && bounds.overflow <= 1
          && bounds.document <= 1 && bounds.reachable, JSON.stringify(bounds));
        verify(`Storage safety labels use the full final column and remain readable at ${width}px`,
          bounds.safety.length > 0 && bounds.safety.every(({ lines, gap }) => lines > 0 && lines <= 4 && gap <= 1),
          JSON.stringify(bounds.safety));
        verify(`Storage keeps the database name together at ${width}px`, bounds.nameLines === 1,
          JSON.stringify({ lines:bounds.nameLines }));
        const filters = await page.evaluate(clippedLabels, '.storage-filters input, .storage-filters select, #storage-kind');
        verify(`Storage search and all filter options fit at ${width}px`, filters.length === 0, JSON.stringify(filters));
      }
      if (viewport.width === 1440 && theme === 'light') {
        const owners = ['owner_managed','owner_retention_owned','owner_cleanup_owned','owner_observed_cleanup_candidate',
          'owner_docker_host_network','owner_local_builder_cache','unknown_ownership','unknown_ownership'];
        for (const [index, owner] of owners.entries()) {
          await page.locator('[data-storage-inspect]').nth(index + 1).click();
          const values = await facts.locator('.storage-facts dd').allTextContents();
          const explanation = await facts.locator('.storage-reasons li').innerText();
          verify('Storage translates ownership for ' + owner, !!storage?.[owner] && values.includes(storage[owner])
            && (owner !== 'owner_cleanup_owned' || explanation === storage.reason_worktree_index_review_required)
            && (index !== owners.length - 1 || explanation === storage.reason_unknown));
          await facts.locator('#storage-close').click();
        }
      }
      await page.locator('#storage-query').fill('new-lease');
      await page.locator('[data-storage-select]').nth(1).waitFor();
      const selectAll = page.locator('#storage-select-all');
      await selectAll.press('Space');
      const blockers = page.locator('.storage-blockers li');
      await blockers.nth(1).waitFor();
      const messages = await blockers.allTextContents();
      const reviewFilters = await page.evaluate(clippedLabels, '.storage-filters select, #storage-kind');
      verify('Storage filters fit after the search changes the project list',
        reviewFilters.length === 0, JSON.stringify(reviewFilters));
      verify('A new reservation holds the entire Console selection with both reasons translated',
        messages.includes(storage.reason_active_lease) && messages.includes(storage.reason_atomic_selection_blocked)
        && await page.locator('#storage-delete').isDisabled()
        && await page.locator('[data-storage-select]:checked').count() === 2);
      const safetyLabels = page.locator('.storage-row .storage-safety');
      const checkHold = async (label, explanation) => {
        const text = await facts.innerText();
        return (await facts.locator('.storage-safety').first().textContent()).trim() === label
          && (await facts.locator('section h3').first().textContent()).trim() === storage.why_keep
          && (await facts.locator('.storage-reasons').first().allTextContents()).includes(explanation)
          && !text.includes(storage.reason_retired_disposal_approved)
          && !text.includes(storage.permanent_body) && await page.locator('#storage-delete').isDisabled();
      };
      verify('Reservation and whole-selection holds supersede the earlier safe inventory in both views',
        (await safetyLabels.allTextContents()).map(text => text.trim()).join('|') ===
          [storage.safety_in_use, storage.safety_needs_review].join('|')
        && !await page.locator('.storage-row .storage-safety.safe').count()
        && await checkHold(storage.safety_in_use, storage.reason_active_lease));
      verify('The selection review receives focus and retains it after planning',
        await facts.evaluate(panel => panel.contains(document.activeElement)));
      await page.keyboard.press('Escape');
      verify('Escape returns to the selection control without clearing the selection',
        !await facts.count() && await selectAll.evaluate(input => input.checked && input === document.activeElement));
      await page.locator('[data-storage-inspect]').nth(1).click();
      verify('Inspecting the other volume shows the reason for its own hold',
        await checkHold(storage.safety_needs_review, storage.reason_atomic_selection_blocked));
      await page.keyboard.press('Escape');
      await selectAll.press('Space');
      verify('Clearing a selection does not turn a reserved volume back into a safe one',
        !await page.locator('[data-storage-select]:checked').count()
        && (await safetyLabels.first().textContent()).trim() === storage.safety_in_use
        && (await safetyLabels.nth(1).textContent()).trim() === storage.safety_safe);
      const chooseFirst = page.locator('[data-storage-select]').first();
      daemon.nextStorageReview('non-atomic');
      await chooseFirst.press('Space');
      await page.locator('#storage-retry').waitFor();
      verify('A mismatched plan cannot erase a known reservation',
        (await safetyLabels.first().textContent()).trim() === storage.safety_in_use
        && await checkHold(storage.safety_in_use, storage.reason_active_lease));
      await page.keyboard.press('Escape');
      await chooseFirst.press('Space');
      await chooseFirst.press('Space');
      await page.locator('#storage-delete:enabled').waitFor();
      verify('A fresh review after the lease ends restores the safety decision for this volume',
        (await safetyLabels.first().textContent()).trim() === storage.safety_safe
        && (await facts.locator('section h3').first().textContent()).trim() === storage.why_safe
        && (await facts.innerText()).includes(storage.permanent_body) && !await blockers.count()
        && await page.locator('[data-storage-select]:checked').count() === 1);
      await page.keyboard.press('Escape');
      await chooseFirst.press('Space');
      daemon.nextStorageReview('delay');
      let requestIndex = daemon.calls.length;
      const finished = page.waitForResponse(response => response.url().endsWith('/api/v3/storage.cleanup.plan')
        && response.request().postDataJSON().artifact_ids.length === 1);
      try {
        await chooseFirst.press('Space');
        while ((await daemon.waitForReceivedAfter(requestIndex++)).operation !== 'storage.cleanup.plan') { /* other reads */ }
        await page.keyboard.press('Escape');
        await page.locator('[data-storage-select]').nth(1).press('Space');
        await blockers.nth(1).waitFor();
      } finally {
        daemon.releaseDelayed();
      }
      await (await finished).finished();
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      verify('A late ready reply for an earlier selection cannot replace a newer hold',
        await page.locator('[data-storage-select]:checked').count() === 2
        && await page.locator('#storage-delete').isDisabled() && await blockers.count() === 2
        && !await page.locator('.storage-row .storage-safety.safe').count());
    }
    if (route.startsWith('plan/')) {
      const work = ['plan','progress','usage','performance'];
      const tabs = await page.locator('a[data-project-view]').evaluateAll(nodes => nodes.map(node => ({
        view: node.dataset.projectView, text: node.textContent, current: node.getAttribute('aria-current'),
        target: new URLSearchParams(node.hash.split('?')[1]).get('view'),
      })));
      verify('All four Work links use the selected language and target the right view',
        work.every(view => tabs.some(tab => tab.view === view && tab.target === view
          && tab.text === catalogs.common['destination_' + view] && (tab.current === 'page') === (view === 'plan'))),
        JSON.stringify(tabs.filter(tab => work.includes(tab.view))));
      if (/^(cnr|sr)-(Cyrl|Latn)$/.test(locale)) {
        const script = locale.endsWith('-Cyrl') ? /^\p{Script=Cyrillic}/u : /^\p{Script=Latin}/u;
        const labels = tabs.filter(tab => work.includes(tab.view)).map(tab => tab.text.replace(/Codex\w*/gu,'').trim());
        verify('Work navigation uses the selected writing system',
          labels.length >= work.length && labels.every(label => script.test(label)), JSON.stringify(labels));
      }
      const requested = page.locator('[data-elaborate-task][aria-disabled="true"] .plan-elaborate-label');
      const requestedLabels = await requested.allTextContents();
      verify('Plan explanation request status is localized', requestedLabels.length > 0 && requestedLabels.every(text => text === catalogs.plan.requested_2d9e28), JSON.stringify({actual:requestedLabels, expected:catalogs.plan.requested_2d9e28}));
      if (locale !== 'en') {
        const summaries = await page.locator('.plan-total-progress, .plan-task-meta, .plan-release-meta').allTextContents();
        verify('Plan generated summaries contain no English sentence fragments', summaries.every(text => !/\b(not estimated|lines done|tasks done|your request)\b/i.test(text)));
      }
    }
    const overflow = await page.evaluate(() => ({ width: document.documentElement.scrollWidth - innerWidth, elements: [...document.querySelectorAll('body *')].map(element => ({ tag: element.tagName, cls: element.className, right: element.getBoundingClientRect().right, left: element.getBoundingClientRect().left })).filter(item => item.right > innerWidth + 1 || item.left < -1).slice(0, 8) }));
    verify(`${route}: no document overflow`, overflow.width <= 1, JSON.stringify(overflow));
  }
  await page.goto(`${baseUrl}#/plan/${repository}`);
  await page.waitForFunction(() => !document.querySelector('.skeleton'));
  verify('The language button shows the registered language code',
    await page.locator('#language-toggle [data-language-tag]').textContent() === entry.tag.split('-')[0].toUpperCase());
  await page.locator('#language-toggle').click();
  const row = page.locator(`.language-option[data-locale="${locale}"]`).first();
  verify('native name retained', await row.locator('.language-names > span').nth(1).innerText() === entry.nativeName);
  verify('localized name and native name both present', await row.locator('.language-names > span').count() === 2);
  await page.screenshot({ path: path.join(output, `translated-${locale}-${theme}-${viewport.width}.png`), mask: [page.locator('#who-email')] });
  verify('no page errors across routes', errors.length === 0, errors.join('; '));
}
