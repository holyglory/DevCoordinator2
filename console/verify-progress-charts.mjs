import path from 'node:path';

export async function verifyProgressCharts({ page, daemon, check, scenario, baseUrl, output, settle }) {
  const failures = [];
  const onError = (error) => failures.push(error.message);
  page.on('pageerror', onError);
  const originalViewport = page.viewportSize();
  daemon.setScenario(scenario);
  await page.goto(`${baseUrl}#/progress/r0123456789abcdef`);
  await page.waitForSelector('.progress-bar-line-chart');
  await page.evaluate(() => document.fonts.ready);
  for (const viewport of [{ width: 1398, height: 888 }, { width: 927, height: 873 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    for (const period of ['hour', 'day', 'week']) {
      const prefix = `Progress ${viewport.width} ${period}`;
      daemon.calls.length = 0;
      const response = page.waitForResponse(response => response.url().endsWith('/api/v3/progress.repository') && response.request().postDataJSON()?.period === period);
      await page.click(`[data-progress-period="${period}"]`);
      await settle(period);
      const data = (await (await response).json()).data;
      check(`${prefix}: period control reads the requested real API shape`, daemon.calls.some((call) =>
        call.operation === 'progress.repository' && call.params.period === period));
      const unit = { hour: 'Hour', day: 'Day', week: 'Week' }[period];
      const title = { hour: 'Hourly progress', day: 'Daily progress', week: 'Weekly progress' }[period];
      check(`${prefix}: visible heading and accessible chart labels match the loaded buckets`,
        data.period === period && await page.locator('.progress-pulse h2').innerText() === title
        && await page.locator('.progress-chart-scroll').getAttribute('aria-label') === `Scrollable progress charts · ${unit}`
        && await page.locator('[data-progress-series]').evaluateAll((charts, unit) =>
          charts.length >= 2 && charts.every(chart => chart.getAttribute('aria-label')?.endsWith(' · ' + unit)), unit));
      for (const scrollToEnd of [false, true]) {
        await page.locator('.progress-chart-scroll').evaluate((element, atEnd) => {
          element.scrollLeft = atEnd ? element.scrollWidth : 0;
        }, scrollToEnd);
        const geometry = await page.locator('.progress-bar-line-chart').evaluateAll((charts) => charts.map((chart) => {
          const headings = [...chart.querySelectorAll('[data-ui-verify-svg-overlap]')];
          const plotted = [...chart.querySelectorAll('.progress-bar,.progress-bar-value')];
          const intersects = (first, second) => Math.min(first.right, second.right) - Math.max(first.left, second.left) > 1
            && Math.min(first.bottom, second.bottom) - Math.max(first.top, second.top) > 1;
          const completed = [...chart.querySelectorAll('.progress-completed-bar')];
          return {
            headings: headings.length,
            renderedScale: chart.getScreenCTM()?.a,
            collisions: headings.flatMap((heading) => plotted.filter((item) =>
              intersects(heading.getBoundingClientRect(), item.getBoundingClientRect()))).length,
            firstMaximum: completed.length > 0 && Number(completed[0].getAttribute('height'))
              === Math.max(...completed.map((bar) => Number(bar.getAttribute('height')))),
            compactValue: chart.querySelector('.progress-bar-value')?.textContent,
          };
        }));
        check(`${prefix}: protected labels clear maximum bars at ${scrollToEnd ? 'end' : 'start'}`,
          geometry.length === 2 && geometry.every((chart) => chart.headings === 2 && chart.collisions === 0 && chart.firstMaximum),
          JSON.stringify(geometry));
        check(`${prefix}: chart text is not compressed below its declared size`, geometry.every((chart) => chart.renderedScale >= .99));
        check(`${prefix}: first planned-line value uses compact thousands`, /5[.,]5\s?k/i.test(geometry[1]?.compactValue || ''));
        check(`${prefix}: complete legend stays visible while the chart pans`, await page.locator('.progress-pulse').evaluate(card => {
          const bounds = card.getBoundingClientRect();
          return [...card.querySelectorAll('.progress-chart-legend span')].every(item => {
            const rect = item.getBoundingClientRect();
            return rect.left >= bounds.left && rect.right <= bounds.right && item.scrollWidth <= item.clientWidth + 1;
          });
        }));
      }
      await page.locator('.progress-chart-scroll').evaluate((element) => { element.scrollLeft = 0; });
      const tooltip = page.locator('#progress-point-tooltip');
      const readValues = () => tooltip.locator('dl > div').evaluateAll(rows => Object.fromEntries(rows.map(row => [row.querySelector('dt').textContent, row.querySelector('dd').textContent])));
      const countBefore = daemon.calls.length;
      for (const [lane, completed, incoming] of [[0, 'tasks_completed', 'tasks_created'], [1, 'planned_lines_completed', 'planned_lines_added']]) {
        const chart = page.locator('.progress-bar-line-chart').nth(lane);
        const first = chart.locator('[data-progress-point="0"]');
        await first.hover(); await tooltip.waitFor({ state: 'visible' });
        const values = Object.values(await readValues());
        check(`${prefix}: lane ${lane + 1} hover shows exact completed and added values`, values[0] === data.series[0][completed].toLocaleString('en-US') && values[1] === data.series[0][incoming].toLocaleString('en-US'));
        const tooltipBounds = await tooltip.boundingBox();
        check(`${prefix}: lane ${lane + 1} tooltip stays inside the viewport`, tooltipBounds.x >= 0 && tooltipBounds.y >= 0 && tooltipBounds.x + tooltipBounds.width <= viewport.width && tooltipBounds.y + tooltipBounds.height <= viewport.height);
        await page.setViewportSize({ width: viewport.width, height: viewport.height + 100 });
        check(`${prefix}: lane ${lane + 1} visible point values survive viewport height changes`, await tooltip.isVisible());
        await page.setViewportSize(viewport);
        await page.locator('.progress-chart-legend').hover();
        check(`${prefix}: lane ${lane + 1} pointer exit dismisses values`, !await tooltip.isVisible());
        await first.hover();
        await first.focus();
        await page.keyboard.press('End');
        await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
        const lastValues = Object.values(await readValues());
        const total = data.series.reduce((sum, point) => sum + point[completed], 0);
        check(`${prefix}: lane ${lane + 1} keyboard reaches exact final bucket and running total`, lastValues[0] === data.series.at(-1)[completed].toLocaleString('en-US') && lastValues[2] === total.toLocaleString('en-US') && await chart.locator('[data-progress-point]:focus').getAttribute('data-progress-point') === String(data.series.length - 1));
        await page.keyboard.press('Home');
        await page.keyboard.press('ArrowRight');
        check(`${prefix}: lane ${lane + 1} zero is shown as zero`, Object.values(await readValues())[0] === data.series[1][completed].toLocaleString('en-US'));
        await page.keyboard.press('Escape');
        check(`${prefix}: lane ${lane + 1} Escape dismisses values`, !await tooltip.isVisible());
        if (viewport.width === 390) {
          await first.tap();
          check(`${prefix}: lane ${lane + 1} touch reveals values`, await tooltip.isVisible());
          await page.locator('.progress-chart-legend').tap();
          check(`${prefix}: lane ${lane + 1} tapping outside dismisses values`, !await tooltip.isVisible());
        }
      }
      check(`${prefix}: point inspection does not refetch the report`, daemon.calls.length === countBefore);
      await page.evaluate(() => window.scrollTo(0, 0));
      check(`${prefix}: no document overflow`, await page.evaluate(() =>
        document.documentElement.scrollWidth <= document.documentElement.clientWidth));
      await page.screenshot({ path: path.join(output, `progress-${viewport.width}-${period}-initial.png`) });
      await page.screenshot({ path: path.join(output, `progress-${viewport.width}-${period}-full.png`), fullPage: true });
    }
  }
  daemon.setScenario({ ...scenario, progressReference: false, progressTokenPartial: true });
  await page.reload();
  await page.locator('[data-progress-evidence="tokens"] .progress-point-target').first().waitFor();
  const tokenChart = page.locator('[data-progress-evidence="tokens"]');
  check('Progress: the overall pass rate uses all runs in the period, including earlier failures',
    await page.locator('[data-progress-evidence="tests"] > strong').innerText() === '91%');
  check('Progress: missing token buckets have no invented point', await tokenChart.locator('[data-progress-point="0"]').count() === 0);
  await tokenChart.locator('[data-progress-point="1"]').hover();
  check('Progress: measured token values remain exact', await page.locator('#progress-point-tooltip dd').first().innerText() === '120,000');
  await tokenChart.locator('[data-progress-point="3"]').focus();
  check('Progress: measured zero tokens remain distinct from missing buckets', await page.locator('#progress-point-tooltip dd').first().innerText() === '0');
  await page.locator('[data-progress-evidence="tests"] [data-progress-point="2"]').focus();
  check('Progress: test points reveal pass rate and measured run counts', await page.locator('#progress-point-tooltip dd').allTextContents().then(values => values.join() === '75%,3,4'));
  check('Progress: each test value has the correct label', await page.locator('#progress-point-tooltip dl > div')
    .evaluateAll(rows => rows.map(row => [row.querySelector('dt').textContent, row.querySelector('dd').textContent].join('=')).join('|'))
    === 'Test pass rate=75%|Tests passed=3|Recorded test runs=4');
  check('Progress: the measured period total is identified to screen readers', await tokenChart.locator(':scope > strong')
    .getAttribute('aria-label') === 'Token use measured in this period: 500K');
  const reads = () => daemon.calls.filter(call => call.operation === 'progress.repository').length;
  const before = reads();
  await page.evaluate(async () => {
    document.querySelector('.progress-exact').open = true;
    await window.DevCoordinatorI18n.setLocale('de');
  });
  check('Progress: changing languages keeps the open table, keyboard focus and the selected point', await page.evaluate(() => {
    const active = document.querySelector('[data-progress-evidence="tests"] [data-progress-point="2"]:focus');
    const tooltip = document.querySelector('#progress-point-tooltip');
    return !!active && active.getAttribute('aria-describedby') === tooltip.id && !tooltip.hidden
      && document.querySelector('.progress-exact').open && document.querySelector('.progress-period .active').dataset.progressPeriod === 'day'
      && document.querySelector('.progress-pulse h2').textContent === 'Täglicher Fortschritt'
      && document.querySelector('.progress-chart-scroll').getAttribute('aria-label') === 'Scrollbare Fortschrittsdiagramme · Tag'
      && tooltip.querySelector('strong').textContent === window.DevCoordinatorI18n.label('Test pass rate')
      && tooltip.querySelector('dd').textContent === window.DevCoordinatorI18n.percent(.75)
      && document.querySelector('.progress-exact tbody tr:nth-child(3) td:nth-child(7)').innerText === window.DevCoordinatorI18n.percent(.75)
      && document.querySelector('.progress-lane-title').textContent === window.DevCoordinatorI18n.label('Tasks finished and created');
  }) && reads() === before);
  await page.evaluate(() => window.DevCoordinatorI18n.setLocale('en'));
  check('Progress: switching back preserves the active English test tooltip without another read',
    await page.locator('#progress-point-tooltip:visible dt').allTextContents().then(values => values.join() === 'Test pass rate,Tests passed,Recorded test runs')
    && reads() === before);
  await page.keyboard.press('Escape');
  for (const [collectors, measurement, showDate] of [[1, Date.UTC(2026, 8, 1), true], [2, Date.UTC(2026, 8, 1), false],
    [1, null, false], [1, Date.now() + 86400000, false]]) {
    daemon.setScenario({ ...scenario, progressReference: false, progressTokenCoverage: {
      state: 'partial', configured_collectors: collectors, available_collectors: collectors,
      freshest_at_ms: measurement, snapshot: { progress_stage:'producer_publication',
        refreshing: true, refresh_failed: false, updated_at_ms: Date.now() },
    } });
    await page.reload();
    const status = page.locator('[data-progress-evidence="tokens"] [role="status"]');
    await status.waitFor();
    check(`Progress: a cutoff requires one verified collector and a past measurement (${collectors}, ${measurement})`,
      (await status.innerText()).includes('Usage through') === showDate
      && !/updating|loading/i.test(await status.innerText()));
  }
  for (const [failed, message] of [[false, 'No token data recorded for this period.'], [true, 'Usage unavailable; refresh failed.']]) {
    daemon.setScenario({ ...scenario, empty: true, progressReference: false, progressTokenCoverage: {
      state: 'unavailable', available_collectors: 0, contributing_collectors: 0,
      unavailable_reasons: failed ? { mapping_unavailable: 1, source_unavailable: 1 } : { mapping_unavailable: 2 },
      snapshot: { refreshing: false, refresh_failed: failed, updated_at_ms: failed ? null : Date.now() },
    } });
    await page.reload();
    await page.locator('[data-progress-evidence="tokens"] p').waitFor();
    check(`Progress: ${failed ? 'failed source remains an error' : 'confirmed missing repository history is an empty result'}`,
      await page.locator('[data-progress-evidence="tokens"] p').innerText() === message);
    check('Progress: missing usage is not displayed as zero', await page.locator('[data-progress-evidence="tokens"] > strong').innerText() === '—');
    check('Progress: the independent empty test result remains visible',
      await page.locator('[data-progress-evidence="tests"] p').innerText() === 'No test runs recorded for this period.');
  }
  check('Progress: no browser runtime errors', failures.length === 0, JSON.stringify(failures));
  page.off('pageerror', onError);
  await page.setViewportSize(originalViewport);
  daemon.setScenario(scenario);
  daemon.calls.length = 0;
  await page.click('[data-progress-period="day"]');
  await settle('day');
}
