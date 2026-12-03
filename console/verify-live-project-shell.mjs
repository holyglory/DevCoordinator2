// Native project navigation acceptance. Only the sanitized evidence leaves this module.
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {constants} from 'node:fs';
import fs from 'node:fs/promises';
import {createRequire} from 'node:module';
import path from 'node:path';

const target = 'console-project-shell';
const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const digest = value => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value);
const identifier = value => typeof value === 'string' && /^[a-zA-Z0-9_-]{1,128}$/.test(value);
const requireProof = (condition, stage) => {
  if (!condition) throw Object.assign(new Error('Project shell evidence refused'), {stage});
};

async function privateBytes(ref, stage, max = 2 * 1024 * 1024) {
  requireProof(path.isAbsolute(ref?.path || '') && digest(ref.sha256), stage);
  let file;
  try {
    file = await fs.open(ref.path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    const stat = await file.stat();
    requireProof(stat.isFile() && stat.size <= max && (stat.mode & 0o027) === 0, stage);
    const bytes = Buffer.alloc(stat.size + 1);
    let read = 0;
    while (read < bytes.length) {
      const {bytesRead} = await file.read(bytes, read, bytes.length - read, null);
      if (bytesRead === 0) break;
      read += bytesRead;
    }
    const content = bytes.subarray(0, read);
    requireProof(read === stat.size && hash(content) === ref.sha256, stage);
    return content;
  } catch {
    requireProof(false, stage);
  } finally {
    await file?.close();
  }
}

function parse(bytes, stage) {
  try { return JSON.parse(bytes); }
  catch { requireProof(false, stage); }
}

function routeMatches(url, project, view, scope = {}) {
  const [route, query] = url.hash.split('?');
  const actual = new URLSearchParams(query);
  const expected = Object.entries({view, ...scope});
  return route === `#/projects/${encodeURIComponent(project.project_id)}` && actual.size === expected.length &&
    expected.every(([key, value]) => actual.get(key) === value);
}

async function readFormal(batch, input, base, tooling, sourceHash) {
  const theme = batch.theme;
  const stage = `formal-${theme}`;
  const directory = path.dirname(batch.report?.path || '');
  requireProof(batch.receipt?.path === path.join(directory, 'formal-receipt.json') &&
    batch.queue?.path === path.join(directory, 'review-queue.json') &&
    batch.review?.path === path.join(directory, 'manual-review.json'), stage);
  const [reportBytes, receiptBytes, , reviewBytes] = await Promise.all([
    privateBytes(batch.report, stage, 32 * 1024 * 1024), privateBytes(batch.receipt, stage),
    privateBytes(batch.queue, stage, 8 * 1024 * 1024), privateBytes(batch.review, stage, 4 * 1024 * 1024),
  ]);
  const report = parse(reportBytes, stage);
  const {formal} = parse(receiptBytes, stage);
  requireProof(formal?.result === 'passed' && formal.freshComplete === true &&
    formal.coverage?.readinessEligible === true && Array.isArray(report.pages) && report.pages.length > 0 &&
    report.pages.every(page => page.requestedOrigin === base.origin && page.finalOrigin === base.origin &&
      page.target?.theme === theme && page.sourceBinding?.status === 'matched' &&
      page.sourceBinding.expected === `git:${input.source_commit}` &&
      page.sourceBinding.observed === `git:${input.source_commit}`), stage);
  const empty = input.projects.initial;
  const collectionPages = report.pages.filter(page => page.target.stateName === 'base' &&
    routeMatches(new URL(page.target.url), empty, 'sketches', {repository: empty.repository_id}));
  requireProof(collectionPages.length > 0, `${stage}-sketches`);
  for (const page of report.pages) {
    const files = page.target.reviewEvidence?.files;
    requireProof(Array.isArray(files) && files.length > 0, `${stage}-inputs`);
    for (const file of files) {
      requireProof(await sourceHash(file.path) === file.sha256, `${stage}-inputs`);
    }
  }
  let reviewed;
  try {
    reviewed = parse(execFileSync(tooling, ['formal-ui', 'review', '--report', batch.report.path,
      '--queue', batch.queue.path, '--review', batch.review.path], {
      encoding: 'utf8', timeout: 30000, maxBuffer: 65536, stdio: ['ignore', 'pipe', 'pipe'],
    }), `${stage}-manual`);
  } catch { requireProof(false, `${stage}-manual`); }
  const manual = reviewed.manual;
  const recordedReview = parse(reviewBytes, `${stage}-manual`);
  const reviewedAt = Date.parse(recordedReview.manual?.reviewedAt);
  requireProof(reviewed.ok === true && reviewed.blockingCount === 0 && manual?.result === 'passed' &&
    manual.requiredCells === formal.coverage.requiredCells && manual.reviewedCells === manual.requiredCells &&
    manual.formalRunId === formal.runId && manual.candidateId === formal.candidateId &&
    recordedReview.reportSha256 === batch.report.sha256 && recordedReview.reviewQueueSha256 === batch.queue.sha256 &&
    Number.isFinite(reviewedAt) && reviewedAt <= Date.now(), `${stage}-manual`);
  await privateBytes(batch.review, `${stage}-manual`, 4 * 1024 * 1024);
  return {
    reviewedAt, screenshots: collectionPages.flatMap(page => Object.values(page.screenshots || {})),
    summary: {theme, run_id: formal.runId, candidate_id: formal.candidateId, cells: manual.requiredCells,
      formal_sha256: batch.receipt.sha256, report_sha256: batch.report.sha256, queue_sha256: batch.queue.sha256,
      review_sha256: batch.review.sha256, manifest_sha256: manual.formalManifestSha256,
      formal_ui_source_sha256: manual.sourceSha256},
  };
}

async function readAcceptance({root, source, base}) {
  const accepted = {path: process.env.CONSOLE_VERIFY_ACCEPTANCE, sha256: process.env.CONSOLE_VERIFY_ACCEPTANCE_SHA256};
  const input = parse(await privateBytes(accepted, 'acceptance-input', 131072), 'acceptance-input');
  const run = process.env.DEVCOORDINATOR_RUN_ID;
  const config = process.env.CONSOLE_VERIFY_CONFIG_SHA256;
  const commit = process.env.CONSOLE_VERIFY_SOURCE_COMMIT;
  const {projects, approved_artwork: artwork} = input;
  requireProof(input.schema === 1 && input.target === target && identifier(run) && input.run_id === run &&
    digest(config) && input.config_sha256 === config && input.source_sha256 === source &&
    /^[a-f0-9]{40}$/.test(commit || '') && input.source_commit === commit &&
    [projects?.initial, projects?.switched].every(project => identifier(project?.project_id) && identifier(project?.repository_id)) &&
    projects.initial.project_id !== projects.switched.project_id && projects.initial.repository_id !== projects.switched.repository_id &&
    artwork?.surface_id === target && identifier(artwork.sketch_id) && digest(artwork.sha256) &&
    artwork.repository_id === projects.switched.repository_id, 'acceptance-binding');
  const tooling = process.env.CONSOLE_VERIFY_TOOLING;
  requireProof(path.isAbsolute(tooling || ''), 'tooling-identity');
  const git = args => execFileSync('git', args, {cwd: root, encoding: 'utf8', timeout: 10000, maxBuffer: 1048576, stdio: ['ignore', 'pipe', 'pipe']});
  requireProof(git(['rev-parse', 'HEAD']).trim() === commit, 'checkout-identity');
  requireProof(execFileSync(tooling, ['--source-commit'], {encoding: 'utf8', timeout: 10000, maxBuffer: 65536, stdio: ['ignore', 'pipe', 'pipe']}).trim() === commit, 'tooling-identity');

  requireProof(Array.isArray(input.formal) && input.formal.length === 2 &&
    ['light', 'dark'].every(theme => input.formal.some(batch => batch.theme === theme)), 'formal-bundles');
  // The formal verifier records the exact product files declared by its candidate.
  // Comparing their tracked bytes also binds a receipt to this native checkout.
  const tracked = new Set(git(['ls-files', '-z', '--', 'console']).split('\0'));
  const sourceFiles = new Map();
  const sourceHash = file => {
    requireProof(file && tracked.has(file), 'formal-inputs');
    if (!sourceFiles.has(file)) {
      requireProof(sourceFiles.size < 512, 'formal-inputs');
      sourceFiles.set(file, fs.readFile(path.join(root, file)).then(hash));
    }
    return sourceFiles.get(file);
  };
  const evidence = await Promise.all(input.formal.map(batch => readFormal(batch, input, base, tooling, sourceHash)));
  const formal = evidence.map(row => row.summary);
  requireProof(new Set(formal.map(row => row.run_id)).size === 2 &&
    new Set(formal.map(row => row.candidate_id)).size === 2, 'formal-bundles');

  const audit = parse(await privateBytes(input.audit, 'audit-receipt'), 'audit-receipt');
  requireProof(audit.schema === 1 && audit.result === 'passed' && audit.target === target && audit.source_commit === commit &&
    audit.sketch_id === artwork.sketch_id && audit.sketch_sha256 === artwork.sha256 &&
    Number.isSafeInteger(audit.checked_at_ms) && audit.checked_at_ms <= Date.now() &&
    evidence.every(row => audit.checked_at_ms >= row.reviewedAt) &&
    Array.isArray(audit.formal) && audit.formal.length === 2 && formal.every(row => audit.formal.some(ref =>
      ref.theme === row.theme && ref.run_id === row.run_id && ref.candidate_id === row.candidate_id)) &&
    Array.isArray(audit.findings) && audit.findings.every(finding => finding.severity === 'P3') &&
    Array.isArray(audit.rendered) && audit.rendered.length > 0 && audit.rendered.length <= 20, 'audit-binding');
  const auditReport = await privateBytes(audit.report, 'audit-report');
  requireProof(/^\s*final result: passed\s*$/im.test(auditReport.toString('utf8')), 'audit-report');
  for (const ref of audit.rendered) {
    const bundle = evidence.find(row => row.summary.theme === ref.theme);
    requireProof(bundle?.screenshots.some(shot => shot?.path === ref.path && shot.sha256 === ref.sha256), 'audit-screenshot');
    await privateBytes(ref, 'audit-screenshot', 16 * 1024 * 1024);
  }

  const completion = await privateBytes(input.completion, 'completion', 32768);
  const inventory = parse(completion, 'completion');
  requireProof(inventory.schema_version === 1 && ['preliminary', 'complete'].includes(inventory.claim) &&
    inventory.source_sha256 === source && inventory.config_sha256 === config &&
    Array.isArray(inventory.capabilities) && inventory.capabilities.some(row => row.scope === 'product') &&
    (inventory.claim !== 'complete' || inventory.capabilities.every(row => row.scope !== 'product' || row.state === 'real_e2e')), 'completion');
  return {input, completion, gates: {schema: 1, source_commit: commit, formal,
    audit: {result: 'passed', sketch_id: artwork.sketch_id, sketch_sha256: artwork.sha256,
      checked_at_ms: audit.checked_at_ms, audit_sha256: input.audit.sha256, report_sha256: audit.report.sha256,
      rendered: audit.rendered.map(({theme, sha256}) => ({theme, sha256})), polish_findings: audit.findings.length}}};
}

const readOperations = new Set(['user.whoami', 'project.list', 'project.status', 'project.context',
  'project.branch.get', 'project.checkout.get', 'plan.overview', 'event.wait', 'design.sketch.list',
  'design.sketch.get', 'design.sketch.story', 'design.sketch.resolve', 'design.sketch.image']);

async function verifyJourney({root, base, request, input, check}) {
  const live = async (operation, params) => {
    const response = await request(`/api/v3/${operation}`, JSON.stringify(params));
    const reply = parse(response.body, operation);
    requireProof(response.status === 200 && reply.protocol === 3 && reply.ok === true, operation);
    return reply.data;
  };
  const {initial, switched} = input.projects;
  const artwork = input.approved_artwork;
  const [first, second, selection] = await Promise.all([
    live('project.status', {project_id: initial.project_id}), live('project.status', {project_id: switched.project_id}),
    live('design.sketch.resolve', {repository_id: artwork.repository_id, surface_id: artwork.surface_id}),
  ]);
  for (const [actual, expected] of [[first, initial], [second, switched]]) {
    requireProof(actual.project?.project_id === expected.project_id && typeof actual.project.name === 'string' &&
      actual.repositories?.some(row => row.repository_id === expected.repository_id), 'project-ownership');
  }
  requireProof(selection.status === 'resolved' && selection.current?.some(item => item.sketch_id === artwork.sketch_id &&
    item.repository_id === artwork.repository_id && item.sha256 === artwork.sha256), 'approved-artwork');
  check('The selected artwork and both repository memberships match the live registry', true);

  const {chromium} = createRequire(path.join(process.env.CONSOLE_VERIFY_PLAYWRIGHT || path.join(root, 'ci/playwright'), 'package.json'))('playwright');
  const resolver = `--host-resolver-rules=MAP ${base.hostname} 127.0.0.1`;
  const browser = await chromium.launch({args: [resolver]});
  const screenshots = [];
  const errors = [];
  let blocked = 0;
  let blockedRefreshes = 0;
  try {
    const context = await browser.newContext({viewport: {width: 1487, height: 1058}, colorScheme: 'light', serviceWorkers: 'block'});
    await context.route('**/*', route => {
      const browserRequest = route.request();
      const url = new URL(browserRequest.url());
      const readApi = browserRequest.method() === 'POST' && url.pathname.startsWith('/api/v3/') && readOperations.has(url.pathname.slice('/api/v3/'.length));
      if (url.origin === base.origin && (['GET', 'HEAD'].includes(browserRequest.method()) || readApi)) return route.continue();
      // The explorer schedules a refresh when Overview or Copies mounts. Abort
      // it before dispatch and test against the project's stored source data.
      if (url.origin === base.origin && browserRequest.method() === 'POST' && url.pathname === '/api/v3/project.refresh' &&
          browserRequest.postDataJSON()?.project_id === initial.project_id) blockedRefreshes++;
      else blocked++;
      return route.abort('blockedbyclient');
    });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    page.on('pageerror', () => errors.push('browser-exception'));
    const heading = page.locator('[data-project-title]');
    const collection = page.locator('.mockup-gallery [data-collection]');
    const capture = async name => {
      await page.mouse.move(0, 0);
      const bytes = await page.screenshot({animations: 'disabled', maskColor: '#555', mask: [page.locator([
        '#who-email', '[data-project-title]', '#workspace-heading', '[data-project-list]', '[data-project-choices]',
        '[data-project-search]', '[data-repository-picker]', '#banner', '[data-pe-error]', '.pe-overview article', '.pe-root-description',
        '.pe-overview-footer', '.mockup-surface h2', '.mockup-card-image', '.mockup-card h3', '.mockup-card p',
        '.mockup-story .mockup-heading h1', '.mockup-preview figure', '.mockup-preview-title h2', '.mockup-story-inspector',
      ].join(','))]});
      screenshots.push({file: `${name}.png`, bytes, viewport: page.viewportSize()});
    };
    const route = async (project, view, scope) => page.waitForURL(url =>
      url.origin === base.origin && routeMatches(url, project, view, scope));
    const gallery = async (stage, project, name, empty, action) => {
      try {
        const [response] = await Promise.all([page.waitForResponse(item =>
          new URL(item.url()).pathname === '/api/v3/design.sketch.list' && item.request().postDataJSON()?.limit === 24 &&
          item.request().postDataJSON()?.repository_id === project.repository_id), action()]);
        const reply = await response.json();
        await route(project, 'sketches', {repository: project.repository_id});
        requireProof(response.ok() && reply.protocol === 3 && reply.ok === true && Array.isArray(reply.data.sketches) &&
          reply.data.sketches.every(row => row.repository_id === project.repository_id) &&
          (reply.data.sketches.length === 0) === empty, stage);
        const visible = empty ? collection.locator(':scope > p.notice') : collection.locator('.mockup-card [data-review-set]').first();
        await visible.waitFor();
        requireProof(await heading.innerText() === name && await page.locator('[data-project-view=sketches][aria-current=page]').count() === 1 &&
          await collection.locator('[role=alert]').count() === 0, stage);
      } catch (error) { requireProof(false, error.stage || stage); }
    };
    const open = async view => {
      const link = page.locator(`[data-project-view=${view}]`);
      if (!await link.isVisible()) await page.locator('[data-project-directory-toggle]').click();
      await link.click();
    };
    const switchProject = async () => {
      const projectSearch = page.locator('[data-project-search]');
      if (!await projectSearch.isVisible()) await page.locator('[data-project-toggle]').click();
      await projectSearch.fill(second.project.name);
      await page.locator(`[data-project-option][data-project-id="${switched.project_id}"]`).press('Enter');
    };

    await page.goto(`${base.href}#/projects`, {waitUntil: 'domcontentloaded'});
    await page.locator('[data-project-search]').fill(first.project.name);
    await page.locator(`[data-choose-project][data-project-id="${initial.project_id}"]`).click();
    await route(initial, 'overview');
    await page.locator('.pe-overview').waitFor();
    requireProof(await heading.innerText() === first.project.name, 'choose-project');
    check('Choosing a real project opens its Overview', true);
    await capture('desktop-overview');

    await gallery('overview-sketches', initial, first.project.name, true, () => open('sketches'));
    check('The project directory opens the correct empty Sketches collection from Overview', true);
    await capture('desktop-empty-sketches');
    await open('copies');
    await route(initial, 'copies', {repository: initial.repository_id});
    await page.locator('[data-project-view=copies][aria-current=page]').waitFor();
    await page.locator('[data-pe-trees]').waitFor();
    await gallery('source-sketches', initial, first.project.name, true, () => open('sketches'));
    check('The same project directory opens Sketches from Copies', true);

    await gallery('switch-project', switched, second.project.name, false, switchProject);
    check('Switching projects on Sketches preserves the view with the new repository data', true);
    await capture('desktop-switched-sketches');
    await gallery('reload', switched, second.project.name, false, () => page.reload({waitUntil: 'domcontentloaded'}));
    check('Reload preserves the canonical project and repository on Sketches', true);

    const parameters = {surface: artwork.surface_id, sketch: artwork.sketch_id};
    const legacy = `${base.href}#/sketches/${encodeURIComponent(switched.repository_id)}?${new URLSearchParams(parameters)}`;
    const [detail] = await Promise.all([page.waitForResponse(item => new URL(item.url()).pathname === '/api/v3/design.sketch.get' &&
      item.request().postDataJSON()?.sketch_id === artwork.sketch_id && item.request().postDataJSON()?.repository_id === switched.repository_id),
    page.goto(legacy, {waitUntil: 'domcontentloaded'})]);
    const detailReply = await detail.json();
    await route(switched, 'sketches', {...parameters, repository: switched.repository_id});
    await page.locator(`[data-main-mockup][data-mockup="${artwork.sketch_id}"][data-loaded=true]`).waitFor();
    requireProof(detail.ok() && detailReply.ok === true && detailReply.data?.sketch?.sha256 === artwork.sha256 &&
      detailReply.data.sketch.repository_id === switched.repository_id && await heading.innerText() === second.project.name, 'legacy-sketch');
    check('A legacy sketch link opens the exact live record under its canonical project', true);
    await capture('desktop-legacy-sketch');

    await page.setViewportSize({width: 390, height: 844});
    await gallery('phone-empty-sketches', initial, first.project.name, true, () => page.goto(
      `${base.href}#/projects/${initial.project_id}?${new URLSearchParams({view: 'sketches', repository: initial.repository_id})}`));
    await gallery('phone-switch-project', switched, second.project.name, false, switchProject);
    requireProof(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1) &&
      await page.locator('[data-project-toggle]').getAttribute('aria-expanded') === 'false', 'phone-switch-project');
    check('The project drawer switches Sketches with the keyboard at phone width', true);
    await capture('phone-switched-sketches');
    requireProof(errors.length === 0 && blocked === 0, 'browser-read-only');
    check('The journey uses live reads, blocks automatic source refresh and has no browser exceptions', true);
    return {screenshots, blockedRefreshes};
  } finally { await browser.close(); }
}

export async function verifyLiveProjectShell({root, out, source, base, request, check, observeNative}) {
  const {input, completion, gates} = await readAcceptance({root, source, base});
  const {screenshots, blockedRefreshes} = await verifyJourney({root, base, request, input, check});
  const observed = await observeNative({root, out, source, base, request, check, target, expectedCommit: input.source_commit});
  const write = (file, bytes) => fs.writeFile(path.join(out, file), bytes, {mode: 0o600, flag: 'wx'});
  const rendered = [];
  for (const {file, bytes, viewport} of screenshots) {
    await write(file, bytes);
    rendered.push({file, sha256: hash(bytes), viewport, sensitive_regions_masked: true});
  }
  await write('project-shell.json', JSON.stringify({schema: 1, result: 'passed', target, source_commit: input.source_commit,
    run_id: input.run_id, source_sha256: source, checked_at_ms: observed.checked_at_ms,
    automatic_refresh_requests_blocked: blockedRefreshes, rendered}));
  await write('visual-gates.json', JSON.stringify(gates));
  await write('completion.json', completion);
  await write('delivery.json', JSON.stringify(observed));
}
