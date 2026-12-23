import fs from 'node:fs/promises';
import path from 'node:path';
import { createRequire } from 'node:module';

// Synthetic translations stay in the browser fixture. They deliberately differ
// from English so this journey tests bindings rather than catalog content quality.
export async function verifyLocalization({ page, daemon, check, baseUrl, output, theme, viewport }) {
  const verify = (name, pass, detail = '') => check(`Localization ${theme} ${viewport.width}: ${name}`, pass, detail);
  const manifest = JSON.parse(await fs.readFile(new URL('./locales/manifest.json', import.meta.url)));
  const languages = ['en','uk','ru','de','fr','zh-Hans','zh-Hant','ja','ko'];
  manifest.locales = manifest.locales.filter(entry => languages.includes(entry.tag)).map(entry => ({ ...entry, status: 'enabled' }));
  await page.route('**/locales/manifest.json', route => route.fulfill({ json: manifest }));
  let fail = false;
  const loads = [];
  await page.route(/\/locales\/[^/]+\/[^/]+\.json$/, async route => {
    const [, locale, file] = new URL(route.request().url()).pathname.match(/\/locales\/([^/]+)\/([^/]+)$/);
    loads.push(`${locale}/${file}`);
    if (fail && locale === 'ko') return route.fulfill({ status: 503 });
    const source = JSON.parse(await fs.readFile(new URL(`./locales/en/${file}`, import.meta.url)));
    const messages = Object.fromEntries(Object.entries(source).map(([id, text]) => [id, locale === 'en' ? text : typeof text === 'string' ? `[${locale}] ${text}` : { ...text, forms: Object.fromEntries(Object.entries(text.forms).map(([form, value]) => [form, `[${locale}] ${value}`])) }]));
    await route.fulfill({ json: messages });
  });
  await page.addInitScript(() => {
    Object.defineProperty(navigator, 'languages', { get: () => ['uk-UA','zh-TW','de-DE','en-GB','xx-XX'] });
  });
  const errors = []; page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${baseUrl}#/bugs`);
  try {
    await page.waitForSelector('#language-toggle');
    await page.waitForSelector('#bug-form');
  } catch (error) {
    await fs.writeFile(path.join(output, `localization-startup-${theme}-${viewport.width}.json`), JSON.stringify({ errors, state: await page.evaluate(() => ({ lang: document.documentElement.lang, main: document.querySelector('main')?.textContent, resources: performance.getEntriesByType('resource').map(entry => ({ name: new URL(entry.name).pathname, status: entry.responseStatus, start: entry.startTime, duration: entry.duration })) })) }, null, 2));
    await page.screenshot({ path: path.join(output, `localization-startup-${theme}-${viewport.width}.png`), mask: [page.locator('#who-email')] });
    throw error;
  }
  verify('initial language matches browser preference', await page.locator('html').getAttribute('lang') === 'uk');
  verify('only active namespaces loaded', !loads.some(value => /performance|glossary/.test(value)));
  verify('closed language menu does not fetch unused flags before page content', await page.evaluate(() =>
    !performance.getEntriesByType('resource').some(entry => new URL(entry.name).pathname.startsWith('/icons/flags/'))));
  await page.locator('#bug-form input[name=summary]').fill('Repositories <script>user content</script>');
  const draft = await page.locator('#bug-form input[name=summary]').inputValue();
  await page.locator('#bug-form').evaluate(node => { node.dataset.identityProof = 'retained'; });
  await page.evaluate(() => {
    const status = document.createElement('p'); status.id = 'localization-status-fixture'; document.querySelector('main').append(status);
    window.DevCoordinatorI18n.text(status, 'common.requestFailed');
    status.textContent = ''; // a successful retry cleared the earlier error
  });
  await page.locator('#language-toggle').click();
  const recent = page.locator('.language-results section').first();
  verify('Recent includes browser matches and preserves Chinese script', JSON.stringify(await recent.locator('[data-locale]').evaluateAll(nodes => nodes.map(n => n.dataset.locale))) === JSON.stringify(['uk','zh-Hant','de','en']));
  const row = page.locator('.language-option[data-locale="uk"]').first();
  verify('dual names are rendered', await row.locator('.language-names > span').count() === 2);
  verify('browser preference badge is present', await row.locator('small').count() === 1);
  const contrast = await row.evaluate(element => {
    const luminance = color => {
      const channels = color.match(/[\d.]+/g).slice(0,3).map(value => Number(value)/255).map(value => value <= .04045 ? value/12.92 : ((value+.055)/1.055)**2.4);
      return .2126*channels[0]+.7152*channels[1]+.0722*channels[2];
    };
    const bg = luminance(getComputedStyle(element).backgroundColor);
    return Math.min(...[...element.querySelectorAll('.language-names > span, .language-names small')].map(node => { const fg = luminance(getComputedStyle(node).color); return (Math.max(bg,fg)+.05)/(Math.min(bg,fg)+.05); }));
  });
  verify('selected language names and browser badge remain readable', contrast >= 4.5, `minimum contrast ${contrast}`);
  verify('one to three local flags per row', await page.locator('.language-option').evaluateAll(nodes => nodes.every(node => { const images = node.querySelectorAll('.language-flags img'); return images.length >= 1 && images.length <= 3 && [...images].every(image => image.getAttribute('src').startsWith('/icons/flags/')); })));
  await page.locator('#language-menu input').fill('日本語');
  verify('search matches native names', await page.locator('.language-option').count() === 1 && await page.locator('.language-option').getAttribute('data-locale') === 'ja');
  await page.locator('.language-option').click();
  await page.waitForFunction(() => document.documentElement.lang === 'ja');
  verify('switch preserves route and original form', page.url().endsWith('#/bugs') && await page.locator('#bug-form[data-identity-proof=retained]').count() === 1);
  verify('draft remains exact', await page.locator('#bug-form input[name=summary]').inputValue() === draft);
  verify('cleared errors do not reappear after a language switch', await page.locator('#localization-status-fixture').innerText() === '');
  verify('existing static labels translate', (await page.locator('#bug-form button').innerText()).includes('[ja]'));
  verify('cookie mirrors manual choice', (await page.context().cookies()).some(cookie => cookie.name === 'dc2-locale' && cookie.value === 'ja'));
  await page.locator('#language-toggle').click();
  await page.locator('#language-menu input').fill('');
  await page.locator('#language-menu input').press('ArrowDown');
  verify('arrow keys focus a language', await page.evaluate(() => !!document.activeElement.dataset.locale));
  await page.keyboard.press('Escape');
  verify('Escape returns focus', await page.locator('#language-toggle').evaluate(node => node === document.activeElement));
  await page.reload(); await page.waitForSelector('#language-toggle');
  verify('manual choice survives reload', await page.locator('html').getAttribute('lang') === 'ja');
  await page.locator('#language-toggle').click(); await page.locator('#language-menu input').fill('');
  verify('chosen language leads Recent', await page.locator('.language-results section').first().locator('button').first().getAttribute('data-locale') === 'ja');
  await page.locator('[data-browser-language]').click(); await page.waitForFunction(() => document.documentElement.lang === 'uk');
  verify('automatic selection clears explicit cookie', !(await page.context().cookies()).some(cookie => cookie.name === 'dc2-locale'));
  fail = true;
  await page.locator('#language-toggle').click(); await page.locator('#language-menu input').fill('ko'); await page.locator('.language-option[data-locale=ko]').click();
  await page.waitForFunction(() => document.documentElement.lang === 'ko');
  verify('failed fragments fall back to readable English', (await page.locator('#bug-form button').innerText()) === 'Report');
  await page.locator('#language-toggle').click();
  verify('menu fits viewport', await page.locator('#language-menu').evaluate(node => { const r = node.getBoundingClientRect(); return r.left >= 0 && r.right <= innerWidth && r.bottom <= innerHeight; }));
  verify('no document overflow', await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
  await page.screenshot({ path: path.join(output, `languages-${theme}-${viewport.width}.png`), mask: [page.locator('#who-email')] });
  await page.keyboard.press('Escape');
  fail = false;
  await page.goto(`${baseUrl}#/plan/r0123456789abcdef`);
  const estimate = page.locator('[data-task-row="p1111111111111101"] .plan-task-meta');
  await estimate.waitFor();
  const estimateBefore = await estimate.innerText();
  await estimate.evaluate(node => { node.dataset.identityProof = 'retained'; });
  await page.locator('#repository-presentation').click();
  const dialog = page.locator('dialog[open]');
  await dialog.locator('input[name=display_name]').fill('Unsaved name 日本語');
  await dialog.locator('#language-toggle').click();
  await page.locator('#language-menu input').fill('de');
  await page.locator('.language-option[data-locale=de]').first().click();
  await page.waitForFunction(() => document.documentElement.lang === 'de');
  verify('language selector remains usable in a native modal', await dialog.locator('#language-toggle').isVisible());
  verify('modal draft survives rendered language selection', await dialog.locator('input[name=display_name]').inputValue() === 'Unsaved name 日本語');
  verify('Plan computed estimate text and title change language on the retained element', await estimate.getAttribute('data-identity-proof') === 'retained' && (await estimate.innerText()).includes('[de]') && (await estimate.getAttribute('title')).includes('[de]') && await estimate.innerText() !== estimateBefore);
  await dialog.locator('[data-presentation-cancel]').click();
  await page.locator('.who #language-toggle').waitFor();
  verify('selector returns to header after modal closes', await page.locator('#language-toggle').count() === 1);
  await page.locator('[data-plan-zoom="fit"]').click();
  const taskBar = page.locator('[data-hover-task="p1111111111111104"]');
  await taskBar.focus();
  await page.locator('#plan-tooltip:not([hidden])').waitFor();
  await page.evaluate(() => window.DevCoordinatorI18n.setLocale('fr'));
  verify('focused task tooltip and cached estimate change language without replacing the task bar', await taskBar.evaluate(node => node === document.activeElement) && (await page.locator('#plan-tooltip').innerText()).includes('[fr]') && (await estimate.innerText()).includes('[fr]'));
  await page.goto(`${baseUrl}#/deployments?repository=r0123456789abcdef`);
  const firstDeployment = page.locator('.deployment-record').first();
  await firstDeployment.waitFor();
  await firstDeployment.evaluate(node => { node.dataset.identityProof = 'retained'; });
  await page.locator('#language-toggle').click();
  await page.locator('#language-menu input').fill('uk');
  await page.locator('.language-option[data-locale=uk]').first().click();
  await page.waitForFunction(() => document.documentElement.lang === 'uk');
  verify('deployment language switch preserves the deployment nodes', await page.locator('.deployment-record[data-identity-proof=retained]').count() === 1);
  verify('deployment lifecycle labels update without changing commands', await page.locator('[data-cmd="deployment.start"]').evaluateAll(nodes => nodes.length > 0 && nodes.every(node => node.textContent === '[uk] Start')));
  verify('deployment accessibility descriptions update', (await firstDeployment.locator('[data-edit-domain]').getAttribute('aria-label')).startsWith('[uk]'));
  await page.goto(`${baseUrl}#/health`);
  const healthSearch=page.locator('[data-hi-repo-search]');
  await healthSearch.fill('repo');
  const healthDetails=page.locator('.hi-repo-details').first();
  await healthDetails.locator('summary').click();
  const expandedRepository=await healthDetails.getAttribute('data-hi-repo');
  // The previous charts stay visible while the next range is loading.
  const readyChart = page.locator('#hi-history[data-state="ready"][aria-busy="false"] svg').first();
  await readyChart.waitFor();
  const rangeStart = daemon.calls.length;
  await page.locator('[data-hi-range="7d"]').click();
  await readyChart.waitFor();
  const metrics = daemon.calls.slice(rangeStart)
    .filter(call => call.operation === 'health.history' && call.params.minutes === 7 * 24 * 60)
    .map(call => call.params.metric);
  verify('Health loads the selected week before switching languages',
    ['cpu_percent', 'memory_used', 'storage_bytes'].every(metric => metrics.includes(metric)));
  const healthCalls=daemon.calls.filter(call=>call.operation.startsWith('health.')).length;
  const healthScroll=await healthSearch.evaluate(node=>{node.dataset.identityProof='retained';node.focus({preventScroll:true});node.setSelectionRange(1,3);window.scrollTo(0,200);return {x:scrollX,y:scrollY};});
  await page.evaluate(()=>window.DevCoordinatorI18n.setLocale('fr'));
  verify('Health language switch retains search input, query, focus and selection', await healthSearch.evaluate(node=>node.dataset.identityProof==='retained'&&node.value==='repo'&&node===document.activeElement&&node.selectionStart===1&&node.selectionEnd===3));
  verify('Health language switch retains expanded checkout and history range', await page.locator(`.hi-repo-details[data-hi-repo="${expandedRepository}"]`).evaluate(node=>node.open) && await page.locator('[data-hi-range="7d"]').getAttribute('aria-pressed')==='true');
  verify('Health language switch retains scroll position', await page.evaluate(position=>Math.abs(scrollX-position.x)<=1&&Math.abs(scrollY-position.y)<=1,healthScroll));
  verify('Health language switch uses existing data without another request', daemon.calls.filter(call=>call.operation.startsWith('health.')).length===healthCalls);
  await page.route('**/app.js', route => route.abort());
  await page.reload();
  await page.waitForFunction(() => document.querySelector('#main p')?.textContent.includes('[fr] The Console could not load.'));
  verify('startup failure and reload action use the selected language', (await page.locator('#main button').innerText()) === '[fr] Reload');
  await page.unroute('**/app.js');
  const starts = () => daemon.calls.filter(call => call.operation === 'user.whoami').length;
  await verifyStartupRecovery({ page, starts, verify, theme, locale: 'fr', translatedPrefix: '[fr] ' });
  verify('no page errors', errors.length === 0, errors.join('; '));
}

// In the installed Console the browser drops only exact, same-origin static
// requests in its own tab. Every successful response comes from the live site.
async function verifyStartupRecovery({ page, starts, verify, theme, locale, translatedPrefix }) {
  const address = page.url();
  const origin = new URL(address).origin;
  const english = JSON.parse(await fs.readFile(new URL('./locales/en/shell.json', import.meta.url)));
  const catalog = url => url.origin === origin && url.pathname === '/locales/en/health.json';
  const ready = page.locator('[data-hi-repo-search]');
  const reload = page.locator('#main > button.btn');
  const outcomes = ['interrupted once', 'offline'];
  // Synthetic responses belong only to the isolated, translated fixture.
  if (translatedPrefix) outcomes.push('HTTP error', 'invalid JSON');
  for (const outcome of outcomes) {
    const before = starts();
    let attempts = 0;
    await page.route(catalog, route => {
      attempts++;
      if (outcome === 'HTTP error') return route.fulfill({ status: 503 });
      if (outcome === 'invalid JSON') return route.fulfill({ contentType: 'application/json', body: '{' });
      if (outcome === 'interrupted once' && attempts > 1) return route.fallback();
      return route.abort('connectionreset');
    });
    try {
      await page.reload();
      await ready.or(reload).first().waitFor();
    } finally { await page.unroute(catalog); }
    if (outcome === 'interrupted once') {
      verify('one interrupted catalog recovers automatically before the only application start',
        attempts === 2 && starts() === before + 1 && await ready.isVisible() && !await reload.count());
    } else {
      verify(`catalog ${outcome} leaves one working Reload and stops before application startup`,
        attempts === (outcome === 'offline' ? 2 : 1) && starts() === before &&
        await reload.count() === 1 && await reload.isVisible() && await reload.innerText() === english.reload);
    }
    if (await reload.isVisible()) await reload.click();
    await ready.waitFor();
    verify(`catalog ${outcome} recovery preserves the original address, theme and language`,
      starts() === before + 1 && page.url() === address &&
      await page.locator('html').getAttribute('data-theme') === theme &&
      await page.locator('html').getAttribute('lang') === locale);
  }
  const graph = ['navigation.js', 'i18n.mjs', 'i18n-core.mjs'];
  const interruptions = [
    ...['bootstrap.mjs', ...graph, 'theme.js'].map(file => [file, [file]]),
    ['module group', graph],
    ['both entry scripts', ['theme.js', 'bootstrap.mjs']],
    ['appearance and imports', ['theme.js', ...graph]],
  ];
  for (const [file, paths] of interruptions) {
    const matches = url => url.origin === origin && paths.includes(url.pathname.slice(1));
    const before = starts();
    let interrupted = 0;
    await page.route(matches, route => {
      interrupted++;
      return route.abort('connectionreset');
    });
    try {
      await page.reload();
      // Module evaluation can continue after the document load event.
      // Keep the failure in place until the user gets a result.
      await page.locator('#main > button.btn, #main [data-hi-repo-search]').first().waitFor();
    } finally { await page.unroute(matches); }
    const prefix = file === 'theme.js' ? translatedPrefix : '';
    const retry = page.getByRole('button', { name: prefix + english.reload, exact: true });
    const offered = await retry.isVisible();
    verify(`${file} interruption offers one retry before the application starts`,
      interrupted === (file === 'theme.js' ? 2 : paths.length) && offered && starts() === before &&
      await page.locator('#main > .skeleton').count() === 0 &&
      await page.locator('#main > p').innerText() === prefix + english.loadFailed);
    if (paths.includes('theme.js')) {
      verify(`${file} interruption disables the unavailable appearance control and respects the browser theme`,
        await page.locator('#theme-toggle').isDisabled() && await page.locator('html').getAttribute('data-theme') === theme);
    }
    if (!offered) continue;
    await retry.click();
    await page.locator('[data-hi-repo-search]').waitFor();
    verify(`${file} retry returns to the same page in the selected language`,
      starts() === before + 1 && page.url() === address && await page.locator('#theme-toggle').isEnabled() &&
      await page.locator('html').getAttribute('lang') === locale);
  }

  const appearance = url => url.origin === origin && url.pathname === '/theme.js';
  const before = starts();
  let downloads = 0;
  await page.route(appearance, route => ++downloads === 1 ? route.abort('connectionreset') : route.continue());
  try {
    await page.reload();
    await page.locator('[data-hi-repo-search]').waitFor();
  } finally { await page.unroute(appearance); }
  const currentTheme = () => page.locator('html').getAttribute('data-theme');
  verify('one interrupted appearance script recovers before the only application start',
    downloads === 2 && starts() === before + 1 && await currentTheme() === theme);
  await page.locator('#theme-toggle').click();
  const saved = theme === 'dark' ? 'light' : 'dark';
  verify('recovered appearance control switches exactly once', await currentTheme() === saved);
  await page.route(appearance, route => route.abort('connectionreset'));
  try {
    await page.reload();
    await page.locator('#main > button.btn').waitFor();
    verify('an explicit appearance choice overrides the browser theme during recovery',
      await currentTheme() === saved && starts() === before + 1);
  } finally { await page.unroute(appearance); }
  await page.locator('#main > button.btn').click();
  await page.locator('[data-hi-repo-search]').waitFor();
  verify('recovering the application retains the explicit appearance choice',
    await currentTheme() === saved && starts() === before + 2 && page.url() === address);
}

export async function verifyLiveStartup({root,base,check}) {
  const commit = process.env.CONSOLE_VERIFY_SOURCE_COMMIT;
  check('Startup requires the installed commit', /^[a-f0-9]{40}$/.test(commit || ''));
  const {chromium} = createRequire(path.join(process.env.CONSOLE_VERIFY_PLAYWRIGHT || path.join(root,'ci/playwright'),'package.json'))('playwright');
  const browser = await chromium.launch({args:[`--host-resolver-rules=MAP ${base.hostname} 127.0.0.1`]});
  try {
    for (const [theme,width,height] of [['light',1487,1058],['dark',390,844]]) {
      const page = await browser.newPage({viewport:{width,height},colorScheme:theme,locale:'en-US'});
      const verify = (name,passed) => check(`Startup ${theme} ${width} ${name}`,passed);
      let launches = 0, errors = 0;
      page.on('pageerror', () => errors++);
      page.on('request', request => {
        if (request.url() === base.href + 'api/v3/user.whoami') launches++;
      });
      const response = await page.goto(base.href + '#/health');
      verify('opens the installed revision',response?.status() === 200 &&
        response.headers()['x-ui-source-revision']?.replace(/^git:/,'') === commit);
      await page.locator('[data-hi-repo-search]').waitFor();
      verify('starts once with the Health view open',launches === 1 && page.url() === base.href + '#/health');
      await verifyStartupRecovery({page,starts:() => launches,verify,theme,locale:'en',translatedPrefix:''});
      verify('no browser exceptions during recovery',errors === 0);
      await page.close();
    }
  } finally { await browser.close(); }
}
