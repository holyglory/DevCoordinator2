// Extends the real Console/PostgreSQL acceptance fixture used by Glossary.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
import {execFile} from 'node:child_process';
import {promisify} from 'node:util';
import {createHash} from 'node:crypto';
import {createRequire} from 'node:module';
import {healthFormalConfig} from './health-formal.mjs';

// Deterministic resource samples isolate the incident acceptance from host
// load. Incident reads/writes/permissions and PostgreSQL are never mocked here.
export function healthReadFixture(operation) {
  const host={cpu_percent:28.6,ncpu:48,memory_used:156*2**30,memory_total:252*2**30,fs_used:1.8*2**40,fs_free:102*2**30,fs_size:1.9*2**40,load_1:8.54,reconciliation:{managed_cpu_percent:20,other_cpu_percent:8.6,managed_memory:80*2**30,other_memory:76*2**30}};
  if(operation==='health.summary')return {host,alerts:[],unhealthy_deployments:[],active_tests:[],container_counts:{}};
  if(operation==='health.history')return {points:[0,1,2,3,4,5].map(i=>({minute:`2026-09-23T17:0${i}:00Z`,avg:20+i,min:19+i,max:22+i}))};
  if(operation==='health.repositories')return {host,repositories:[
    {repository_id:'r1111111111111111',display_name:'Mintleaf',root_path:'/fixture/sites/a9',cpu_percent:1,memory_bytes:2**30,storage_bytes:20*2**30,deployments:[{deployment_id:'d1111111111111111',name:'web',source:'worktree',state:'failed'}]},
    ...[0,1].map(i=>({repository_id:`test-tree-${i}`,display_name:i?'7.4.2-generated-workspace':'quartz-kit',root_path:i?'/fixture/copies/release-r8':'/fixture/sources/q4',repository_source:{key:'verified-group-17',name:'quartz-kit'},cpu_percent:i+1,memory_bytes:2**30,storage_bytes:(i?2:20)*2**30,deployments:Array.from({length:30},(_,n)=>({deployment_id:`fixture-${i}-${n}`,name:'web-build',source:'worktree',state:'completed'}))}))
  ]};
  if(operation==='execution.list')return healthExecutionFixture();
  return null;
}

// The health page reads this same direct-registration inventory as Servers.
// Keep the fixture deterministic while exercising available, paused, and
// disconnected hosts. A stale variant below adds an old report without
// changing the normal mockup-aligned inventory used by formal verification.
export function healthExecutionFixture({includeStale=false}={}) {
  const now=Math.floor(Date.now()/1000);
  const health=(name,os,cores,{coordinator=false,accepting=true,sampledAt=now,queue=[]}={})=>({
    worker_id:name,version:1,os,arch:'x86_64',coordinator,accepting,sampled_at:sampledAt,
    metrics:{cores,cpu_percent:38.8,memory_mb:131072,available_mb:88064,disk_mb:2097152,free_mb:1258291,
      ...({Atlas:{cpu_percent:8,memory_mb:65536,available_mb:56320,free_mb:491520},
        Studio:{cpu_percent:52,memory_mb:32768,available_mb:13312,free_mb:217088}}[name]||{})},
    queue,projects:coordinator?['Console']:[],devices:[],
  });
  const job=(id,title,phase,local,since)=>({id,title,phase,local,origin:local?'Forge':'Remote project',project:'',since,demand:{cores:4,memory_mb:8192,disk_mb:0,exclusive:[],quiet:false}});
  return {hosts:[
    {name:'local',target:'',online:true,paused:false,last_seen:now,problem:null,health:health('local','Linux',12,{coordinator:true,queue:[
      ...['first','second','third'].map(id=>job(id,'Local build','running',true,now-90)),job('next','Next check','waiting',false,now-20)]})},
    {name:'Forge',target:'forge.example.test',online:true,paused:false,last_seen:now,problem:null,health:health('Forge','Linux',16,{coordinator:true,queue:[job('build','Build · Release candidate','running',true,now-1620),job('test','Tests','running',true,now-700)]})},
    {name:'Atlas',target:'atlas.example.test',online:true,paused:true,last_seen:now,problem:null,health:health('Atlas','Windows',32,{accepting:false})},
    {name:'Studio',target:'studio.example.test',online:true,paused:false,last_seen:includeStale?now-3600:now,problem:includeStale?'last report is stale':null,health:health('Studio','macOS',8,{sampledAt:includeStale?now-3600:now,queue:[job('check','Test','running',true,now-52)]})},
    {name:'Travel',target:'travel.example.test',online:false,paused:false,last_seen:now-7200,problem:null,health:null},
  ]};
}

async function holdHealthReads(page, operations) {
  let release;
  const gate = new Promise(resolve => { release = resolve; }), pending = new Set(), errors = [];
  const hold = route => {
    const work = gate.then(() => route.continue()).catch(error => {
      if (!/already handled|Target page.*closed|Request.*aborted/i.test(error.message)) errors.push(error);
    }).finally(() => pending.delete(work));
    pending.add(work); return work;
  };
  for (const operation of operations) await page.route(`**/api/v3/${operation}`, hold);
  return async () => {
    release(); await Promise.all([...pending]);
    for (const operation of operations) await page.unroute(`**/api/v3/${operation}`, hold);
    if (errors.length) throw errors[0];
  };
}

function healthGeometry(page) {
  return page.evaluate(() => ({
    historyHeight: document.querySelector('#hi-history').getBoundingClientRect().height,
    repositoryTop: document.querySelector('#hi-repositories-heading').getBoundingClientRect().top,
    trendsHeight: document.querySelector('.hi-trends').getBoundingClientRect().height,
    incidentHeight: document.querySelector('.hi-incidents').getBoundingClientRect().height,
    hostTop: document.querySelector('.hi-host').getBoundingClientRect().top,
  }));
}

function healthFleetGeometry(page) {
  return page.evaluate(() => {
    const root = document.querySelector('.health-servers');
    const cells = [...document.querySelectorAll('.health-server-row [data-field]')];
    const fieldRows = new Map();
    for (const cell of cells) {
      const field = cell.dataset.field;
      const rect = cell.getBoundingClientRect();
      if (!fieldRows.has(field)) fieldRows.set(field, []);
      fieldRows.get(field).push(rect.height);
    }
    return {
      state: root?.dataset.state || null,
      rows: document.querySelectorAll('.health-server-row').length,
      height: root?.getBoundingClientRect().height || 0,
      top: root?.getBoundingClientRect().top || 0,
      fieldHeightSpreads: [...fieldRows.values()].map(heights => Math.max(...heights) - Math.min(...heights)),
      overflow: document.documentElement.scrollWidth - innerWidth,
      capacityCards: document.querySelectorAll('.hi-capacity-cell').length,
    };
  });
}

async function verifyIncidentResize(page) {
  const selected = page.locator('#hi-selected-detail');
  const disposition = selected.locator('[data-hi-disposition]');
  // A dismissed incident that has recovered has no usable Restore action.
  // Verify that restriction and exercise the resource or deployment action instead.
  const recovered = await selected.locator('.hi-recovered').isVisible();
  const restore = await disposition.getAttribute('data-hi-disposition') === 'escalated';
  assert.equal(await disposition.isDisabled(), recovered && restore);
  const action = recovered && restore ? selected.locator('.hi-incident-actions .btn-primary') : disposition;
  assert.equal(await action.isEnabled(), true);
  await action.focus();
  assert.equal(await action.evaluate(element => element === document.activeElement), true);
  const original = await action.elementHandle();
  try {
    for (const [width, height, parent] of [[1440, 1024, '.hi-detail-host'], [390, 844, '[data-hi-row]']]) {
      await page.setViewportSize({width, height});
      const detail = page.locator(`${parent} #hi-selected-detail`);
      await detail.waitFor({state:'attached', timeout:1500});
      assert.equal(await detail.count(), 1);
      assert.equal(await action.evaluate((element, expected) => element === expected && element === document.activeElement, original), true);
      assert.equal(await disposition.isDisabled(), recovered && restore);
    }
    return await action.isVisible();
  } finally { await original.dispose(); }
}

// The installed check only reads incident data. Exercise focus movement without
// changing the disposition of an owner's incident.
export async function verifyLiveHealth({root, base, check}) {
  const commit = process.env.CONSOLE_VERIFY_SOURCE_COMMIT;
  check('Health requires the installed commit', /^[a-f0-9]{40}$/.test(commit || ''));
  const { chromium } = createRequire(path.join(process.env.CONSOLE_VERIFY_PLAYWRIGHT || path.join(root, 'ci/playwright'), 'package.json'))('playwright');
  const browser = await chromium.launch({ args: [`--host-resolver-rules=MAP ${base.hostname} 127.0.0.1`] });
  try {
    for (const [width, height, theme] of [[1440, 1024, 'light'], [320, 844, 'light'], [401, 844, 'dark'], [390, 844, 'dark']]) {
      const page = await browser.newPage({ viewport: { width, height }, colorScheme: theme, locale: 'en-US' });
      const verify = (label, passed) => check(`Health ${width} ${label}`, passed);
      const release = await holdHealthReads(page, ['health.incidents']);
      let writes = 0, errors = 0;
      page.on('request', request => { if (request.url().endsWith('/api/v3/health.incident.update')) writes++; });
      page.on('pageerror', () => errors++);
      try {
        const [response, inventory] = await Promise.all([
          page.goto(base.href + '#/health'),
          page.waitForResponse(reply => new URL(reply.url()).pathname === '/api/v3/execution.list'),
        ]);
        verify('opens the installed revision', response?.status() === 200 &&
          response.headers()['x-ui-source-revision']?.replace(/^git:/, '') === commit);
        await page.locator('.hi-host').waitFor();
        await page.locator('.health-servers[data-state="ready"]').waitFor();
        const {hosts,contract} = (await inventory.json()).data;
        const rows = page.locator('.health-server-row');
        const names = await rows.locator('[data-field="server"] strong').allTextContents();
        verify('identifies direct execution boundaries', contract.version === 1 &&
          contract.demand.legacy_wrappers_coordinate === false && contract.runtime.live_duplex_pipe === false &&
          contract.outputs.per_job_record_zero_guarantee === false);
        verify('shows every registered machine in order', hosts[0].name === 'local' &&
          names.length === hosts.length && hosts.slice(1).every((host,i)=>host.name === names[i+1]));
        verify('compares server resources and queue counts', await rows.locator('[data-field]').count() === 7 * hosts.length);
        await page.locator('.hi-incidents[aria-busy="true"]').waitFor();
        await page.evaluate(() => document.fonts.ready.then(() => undefined));
        const before = await healthGeometry(page);
        verify('shows host capacity before the incident reply', await page.locator('.hi-capacity-cell').count() === 4);
        await release();
        await page.locator('#hi-incidents-toggle .hi-count').waitFor();
        const after = await healthGeometry(page);
        verify('keeps the incident row and host chart in place',
          Math.abs(after.incidentHeight - before.incidentHeight) <= 1 && Math.abs(after.hostTop - before.hostTop) <= 1);
        verify('keeps the repository heading in place', Math.abs(after.repositoryTop - before.repositoryTop) <= 1);
        verify('fits the window', await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
        if (width === 390) {
          await page.locator('#hi-incidents-toggle').click();
          const item = page.locator('[data-hi-select]').first();
          if (!await item.isVisible() && await page.locator('[data-hi-dismissed]').isVisible()) {
            await page.locator('[data-hi-dismissed]').click();
            await item.waitFor();
          }
          if (await item.isVisible()) {
            await item.click();
            verify('keeps focus on the same action across both layouts', await verifyIncidentResize(page));
          } else {
            verify('reports the empty incident list', await page.locator('.hi-inbox-empty').isVisible());
          }
        }
        verify('leaves incident dispositions untouched', writes === 0);
        verify('has no browser exceptions', errors === 0);
      } finally { await release(); await page.close(); }
    }
  } finally { await browser.close(); }
}

export async function verifyHealth({ page, browser, base, call, request, check, cookieFor, out, root }) {
  const list = view => call('health.incidents', {view, limit:50});
  const response = {agent_response:'Restarted once; the health check still failed.',escalation_reason:'The agent needs your decision on whether to roll back.',next_step:'Review the previous working version.'};
  const fleet = healthExecutionFixture();
  const apiOrigins = [];
  const recordApiOrigin = request => {
    if (new URL(request.url()).pathname.startsWith('/api/v3/')) apiOrigins.push(new URL(request.url()).origin);
  };
  page.on('request', recordApiOrigin);
  await check('Health home and destination expose the same registered fleet', async()=>{
    for (const route of ['#/', '#/health']) {
      await page.goto(`${base}${route}`);
      await page.locator('.health-servers[data-state="ready"]').waitFor();
      const rows = page.locator('.health-server-row');
      assert.equal(await rows.count(), fleet.hosts.length);
      const names = await rows.locator('[data-field="server"] strong').allTextContents();
      assert.equal(names.length, fleet.hosts.length);
      assert.match(names[0], /local/i);
      assert.deepEqual(names.slice(1), fleet.hosts.slice(1).map(host=>host.name));
      // The server list, host summary and incidents load independently.
      // Count the panels once both of their reads have rendered.
      const host = page.locator('.hi-host');
      const incidents = page.locator('#hi-incidents-toggle');
      await Promise.all([host.waitFor({ timeout: 1500 }), incidents.waitFor({ timeout: 1500 })]);
      assert.equal(await host.count(), 1);
      assert.match(await rows.first().locator('[data-field="memory"]').innerText(),/156\s*\/\s*252/);
      assert.equal(await rows.first().locator('[data-field="cpu"] meter').getAttribute('value'),'28.6');
      assert.match(await rows.first().locator('[data-field="running"]').innerText(),/3/);
      assert.equal(await incidents.count(), 1);
    }
  },page);
  await check('Background refresh uses one local sample and preserves the open attribution', async()=>{
    const sample = healthReadFixture('health.summary');
    sample.host.cpu_percent = 36.2;
    const update = route => route.fulfill({ json:{ ok:true, data:sample } });
    const disclosure = page.locator('.hi-attribution summary');
    await disclosure.click();
    await page.route('**/api/v3/health.summary', update);
    try {
      await page.evaluate(()=>document.dispatchEvent(new Event('visibilitychange')));
      await page.locator('.health-server-row:first-child [data-field="cpu"] meter[value="36.2"]').waitFor();
      assert.match(await page.locator('.hi-capacity-cell').first().innerText(),/36\.2/);
      assert.equal(await disclosure.evaluate(el=>el.parentElement.open && el === document.activeElement),true);
    } finally {
      await page.unroute('**/api/v3/health.summary', update);
      await disclosure.click();
    }
  },page);
  await check('Health labels each machine and preserves offline and disconnected reports', async()=>{
    const fields = ['server','status','cpu','memory','disk','running','waiting'];
    for (const host of fleet.hosts) {
      const row = host.name === 'local' ? page.locator('.health-server-row').first()
        : page.locator('.health-server-row').filter({hasText:host.name}).first();
      assert.equal(await row.count(), 1, host.name);
      assert.deepEqual(await row.locator('[data-field]').evaluateAll(nodes=>nodes.map(node=>node.dataset.field)), fields);
    }
    assert.equal(await page.locator('.health-server-row[data-status="paused"]').count(), 1);
    assert.equal(await page.locator('.health-server-row[data-status="offline"]').count(), 1);
    assert.ok(await page.locator('.health-server-row[data-status="available"], .health-server-row[data-status="online"]').count() >= 2);
    const forge = page.locator('.health-server-row').filter({hasText:'Forge'});
    assert.match(await forge.locator('[data-field="running"]').innerText(), /2/);
    const unknown = page.locator('.health-server-row').filter({hasText:'Travel'});
    assert.equal(await unknown.locator('[data-field="running"]').innerText(), '—');
    assert.equal(await unknown.locator('[data-field="waiting"]').innerText(), '—');
  },page);
  await check('Health shows the age and unavailable metrics for a stale report', async()=>{
    const stale = route => route.fulfill({json:{ok:true,data:healthExecutionFixture({includeStale:true})}});
    await page.route('**/api/v3/execution.list',stale);
    try {
      await page.locator('[data-hi-refresh]').click();
      await page.locator('.health-servers[data-state="ready"]').waitFor();
      const row = page.locator('.health-server-row').filter({hasText:'Studio'});
      assert.equal(await row.locator('.health-server-last-seen').count(),1);
      assert.ok((await row.locator('.health-server-last-seen').innerText()).length>0);
      assert.equal(await row.getAttribute('data-status'),'unavailable');
    } finally { await page.unroute('**/api/v3/execution.list',stale); }
    await page.locator('[data-hi-refresh]').click();
    await page.locator('.health-servers[data-state="ready"]').waitFor();
  },page);
  await check('Health fleet arrival leaves local charts readable and in bounds', async()=>{
    const release = await holdHealthReads(page,['execution.list']);
    try {
      await page.goto('about:blank');
      await page.goto(`${base}#/health`);
      await page.locator('.hi-host').waitFor();
      const before = await healthFleetGeometry(page);
      assert.equal(before.state,'loading');
      await release();
      await page.locator('.health-servers[data-state="ready"]').waitFor();
      const after = await healthFleetGeometry(page);
      assert.equal(after.rows, fleet.hosts.length);
      assert.equal(after.capacityCards, 4);
      assert.ok(after.fieldHeightSpreads.every(spread=>spread<=1), JSON.stringify({before,after}));
      assert.ok(after.overflow<=0, JSON.stringify(after));
      await fs.writeFile(path.join(out,'health-fleet-layout.json'),JSON.stringify({before,after}));
    } finally { await release(); }
  },page);
  await check('Health refresh reports a fleet read failure and recovers', async()=>{
    const failed = route => route.fulfill({status:503,contentType:'application/json',body:JSON.stringify({ok:false,error:{code:'service_unavailable',message:'Fleet read unavailable'}})});
    await page.route('**/api/v3/execution.list',failed);
    try {
      await page.locator('[data-hi-refresh]').click();
      await page.locator('.health-servers[data-state="stale"], .health-servers[data-state="failed"]').waitFor();
      assert.equal(await page.locator('.health-servers-message[role="status"]').count(),1);
    } finally { await page.unroute('**/api/v3/execution.list',failed); }
    await page.locator('[data-hi-refresh]').click();
    await page.locator('.health-servers[data-state="ready"]').waitFor();
    assert.equal(await page.locator('.health-server-row').count(),fleet.hosts.length);
  },page);
  await check('Health locale keeps fleet rows and labeled cells intact', async()=>{
    await page.evaluate(()=>window.DevCoordinatorI18n.setLocale('de'));
    await page.locator('html[lang="de"]').waitFor();
    await page.locator('.health-servers[data-state="ready"]').waitFor();
    assert.equal(await page.locator('.health-server-row').count(),fleet.hosts.length);
    assert.equal(await page.locator('.health-server-row [data-field="server"]').count(),fleet.hosts.length);
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1));
    await page.evaluate(()=>window.DevCoordinatorI18n.setLocale('en'));
    await page.locator('html[lang="en"]').waitFor();
  },page);
  await check('Viewer cannot read or expose the registered fleet', async()=>{
    const viewer = await browser.newContext({viewport:{width:760,height:1024},locale:'en-US'});
    try {
      await viewer.addCookies([cookieFor('viewer@example.test')]);
      const viewerPage = await viewer.newPage();
      await viewerPage.goto(`${base}#/health`);
      await viewerPage.locator('.hi-repositories, .hi-host, .health-servers').first().waitFor();
      assert.equal(await viewerPage.locator('.health-server-row').count(),0);
      assert.equal(await viewerPage.locator('.health-servers a[href="#/servers"]').count(),0);
      const fleetText = await viewerPage.locator('.health-servers').count()
        ? await viewerPage.locator('.health-servers').innerText() : '';
      assert.ok(!fleetText || /administrator|permission|unavailable|not available/i.test(fleetText));
    } finally { await viewer.close(); }
  },page);
  await check('Health fixture API calls stay on the authenticated Console route', async()=>{
    assert.ok(apiOrigins.length>0);
    assert.ok(apiOrigins.every(origin=>origin===new URL(base).origin),apiOrigins.join(','));
  },page);
  let web; let disk;
  for (const width of [390, 1440]) {
    await check(`Health ${width}: ready sections do not wait for unrelated reads`, async () => {
      const release = await holdHealthReads(page, ['health.repositories', 'health.incidents', 'health.history']);
      try {
        await page.setViewportSize({ width, height: width === 390 ? 844 : 1024 });
        await page.goto('about:blank');
        const summary = page.waitForResponse(response => response.url().endsWith('/api/v3/health.summary'));
        await page.goto(`${base}#/health`); await summary;
        await page.locator('.hi-host').waitFor({ timeout: 1500 });
        assert.equal(await page.locator('.hi-capacity-cell').count(), 4);
        assert.equal(await page.locator('.hi-repo-row').count(), 0);
        assert.equal(await page.locator('#hi-incidents-toggle').count(), 0);
      } finally {
        await release();
      }
    }, page);
    await check(`Health ${width}: repository and incident data do not wait for host summary`, async () => {
      const release = await holdHealthReads(page, ['health.summary']);
      try {
        await page.goto('about:blank'); await page.goto(`${base}#/health`);
        await page.locator('.hi-repo-row').first().waitFor({ timeout: 1500 });
        await page.locator('#hi-incidents-toggle').waitFor({ timeout: 1500 });
        assert.equal(await page.locator('.hi-host').count(), 0);
        assert.ok((await page.locator('.hi-host-pending .hi-capacity-cell strong').allTextContents()).every(value => value === '—'));
      } finally { await release(); }
    }, page);
    await check(`Health ${width}: history starts before summary but renders only after authorized host data`, async () => {
      const release = await holdHealthReads(page, ['health.summary']);
      try {
        await page.goto('about:blank');
        const historyResponses = ['cpu_percent', 'memory_used', 'storage_bytes'].map(metric => page.waitForResponse(response => {
          if (!response.url().endsWith('/api/v3/health.history')) return false;
          try { return response.request().postDataJSON()?.metric === metric; } catch { return false; }
        }));
        await page.goto(`${base}#/health`);
        const responses = await Promise.all(historyResponses);
        await Promise.all(responses.map(response => response.finished()));
        assert.equal(await page.locator('.hi-host').count(), 0);
        assert.equal(await page.locator('#hi-history svg').count(), 0);
        await release();
        await page.locator('.hi-host').waitFor();
        await page.locator('#hi-history svg').first().waitFor();
      } finally { await release(); }
    }, page);
    await check(`Health ${width}: history arrival keeps the chart and repository layout stable`, async () => {
      const release = await holdHealthReads(page, ['health.history']);
      const releaseIncidents = await holdHealthReads(page, ['health.incidents']);
      try {
        await page.goto('about:blank');
        await page.goto(`${base}#/health`);
        await page.locator('.hi-host').waitFor();
        const before = await healthGeometry(page);
        await release(); await page.locator('#hi-history svg').first().waitFor();
        await page.locator('.hi-incidents[aria-busy="true"]').waitFor();
        const withHistory = await healthGeometry(page);
        await releaseIncidents(); await page.locator('#hi-incidents-toggle .hi-count').waitFor();
        const after = await healthGeometry(page);
        const evidence = JSON.stringify({ before, withHistory, after });
        await fs.writeFile(path.join(out, `health-history-layout-${width}.json`), evidence);
        for (const field of Object.keys(before)) {
          const values = [before[field], withHistory[field], after[field]];
          assert.ok(Math.max(...values) - Math.min(...values) <= 1, `${field}: ${evidence}`);
        }
      } finally { await Promise.all([release(), releaseIncidents()]); }
    }, page);
  }
  await page.goto('about:blank');
  await check('Automatic observations are not owner escalations', async()=>{
    const a=await list('attention'); assert.equal(a.attention_count,0); assert.equal(a.incidents.length,0);
    const all=await list('all'); assert.equal(all.incidents.length,4);
    web=all.incidents.find(i=>i.deployment_id); disk=all.incidents.find(i=>i.alert_key==='host/disk');
    assert.equal(web.status,'unreviewed');
  },page);
  if(!web||!disk)throw Error('Incident acceptance prerequisites failed');
  await check('Escalation requires a recorded response, reason and next step',async()=>{
    const bad=await request('health.incident.update',{incident_id:web.incident_id,expected_revision:0,status:'escalated'});
    assert.equal(bad.ok,false);assert.equal(bad.error.code,'params_invalid');assert.equal((await list('attention')).attention_count,0);
  },page);
  await check('Development and agent-handled conditions remain outside the owner queue',async()=>{
    const all=await list('all');const test=all.incidents.find(i=>i.category==='development');const cpu=all.incidents.find(i=>i.alert_key==='host/cpu');
    assert.ok(test); const bad=await request('health.incident.update',{incident_id:test.incident_id,expected_revision:0,status:'escalated',...response});assert.equal(bad.ok,false);
    await call('health.incident.update',{incident_id:test.incident_id,expected_revision:0,status:'suppressed',agent_response:'Expected temporary scratch space during the test run.'});
    await call('health.incident.update',{incident_id:cpu.incident_id,expected_revision:0,status:'handling',agent_response:'The agent is reducing the active build load.'});
    assert.equal((await list('attention')).attention_count,0);
  },page);
  await check('Agent escalation persists an explanation with exact occurrence identity',async()=>{
    web=await call('health.incident.update',{incident_id:web.incident_id,expected_revision:0,status:'escalated',summary:'Preview is unavailable',what_happened:'The web process exited. The preview does not respond.',...response});
    disk=await call('health.incident.update',{incident_id:disk.incident_id,expected_revision:0,status:'escalated',summary:'Host storage is nearly full',what_happened:'Available root storage is below 10%.',agent_response:'Inspected the measured storage categories. No files were removed.',escalation_reason:'The largest files are retained project data; their owner must decide what to keep.',next_step:'Review storage by repository before choosing files to remove.'});
    assert.equal((await list('attention')).attention_count,2);assert.equal(web.revision,1);
    const stale=await request('health.incident.update',{incident_id:web.incident_id,expected_revision:0,status:'dismissed'});assert.equal(stale.error.code,'configuration_conflict');
  },page);

  // All incident state below travels through the real authorized control
  // plane. Unrelated host metrics use the declared samples above.
  for(const theme of ['light','dark']) for(const width of [1440,760,390]) {
    await check(`Health ${theme} ${width}: collapsed arrival and selected explanation`,async()=>{
      await page.setViewportSize({width,height:width===390?844:1024});
      await page.goto(`${base}#/health`);
      await page.evaluate(theme=>{document.documentElement.dataset.theme=theme;localStorage.setItem('dc2-theme',theme);},theme);
      await page.locator('#hi-incidents-toggle').waitFor();
      if(await page.locator('#hi-incidents-toggle').getAttribute('aria-expanded')==='true')await page.locator('#hi-incidents-toggle').click();
      assert.equal(await page.locator('#hi-incident-panel').isVisible(),false);
      assert.equal(await page.locator('.hi-count').innerText(),'2');
      await page.screenshot({path:path.join(out,`health-${theme}-${width}-collapsed.png`),fullPage:true});
      await page.locator('#hi-incidents-toggle').click();
      await page.locator(`[data-hi-select="${web.incident_id}"]`).click();
      if(!await page.locator('#hi-selected-detail').isVisible())await page.locator(`[data-hi-select="${web.incident_id}"]`).click();
      const detail=page.locator('#hi-selected-detail');
      assert.equal(await detail.locator('.hi-answer').count(),4);
      for(const text of Object.values(response))assert.ok((await detail.innerText()).includes(text));
      const deploymentHref = await detail.getByRole('link',{name:'Open deployment',exact:false}).getAttribute('href');
      assert.match(deploymentHref, /^#\/deployments\/d1111111111111111\?/);
      assert.equal(new URLSearchParams(deploymentHref.split('?')[1]).get('repository'), 'r1111111111111111');
      const layout=await page.evaluate(()=>{
        const d=document.querySelector('#hi-selected-detail');const row=d.closest('[data-hi-row]');
        return{inline:!!row,detailWidth:d.getBoundingClientRect().width,overflow:document.documentElement.scrollWidth-innerWidth,tiny:[...d.querySelectorAll('button,.btn')].some(e=>e.getBoundingClientRect().height<43)};
      });
      assert.equal(layout.inline,width<=760);assert.equal(layout.overflow,0);assert.equal(layout.tiny,false);assert.ok(layout.detailWidth>270);
      assert.ok(!await page.locator('.hi-incidents').innerText().then(t=>/test scratch|reducing the active build/.test(t)));
      await page.screenshot({path:path.join(out,`health-${theme}-${width}-expanded.png`),fullPage:true});
      await detail.locator('summary').click();assert.ok((await detail.innerText()).includes('Response recorded'));
    },page);
  }
  await check('Changing width preserves the same detail and keyboard focus',async()=>{
    assert.equal(await verifyIncidentResize(page), true);
  },page);
  await check('Search filters the inbox without replacing the focused control',async()=>{
    const field=page.locator('[data-hi-search]');await field.fill('unmatched condition');assert.equal(await page.locator('[data-hi-row]:visible').count(),0);assert.ok(await page.getByText('No incidents match your search.').isVisible());
    assert.equal(await field.evaluate(e=>e===document.activeElement),true);await field.fill('Mintleaf');assert.equal(await page.locator('[data-hi-row]:visible').count(),1);await field.fill('');
  },page);
  await check('Dismiss is saved in PostgreSQL and visible in a new browser context',async()=>{
    await page.locator(`[data-hi-select="${web.incident_id}"]`).click();
    if(!await page.locator('#hi-selected-detail').isVisible())await page.locator(`[data-hi-select="${web.incident_id}"]`).click();
    await page.locator('[data-hi-disposition]').click();await page.waitForFunction(()=>document.querySelector('.hi-count')?.textContent==='1');
    assert.equal((await list('attention')).attention_count,1);assert.equal((await list('dismissed')).incidents[0].incident_id,web.incident_id);
    const ctx = await browser.newContext();
    const layouts = [];
    try {
      await ctx.addCookies([cookieFor('owner@example.test')]);
      const p = await ctx.newPage();
      // The extra dismissed-items link can wrap the title on either side of the 400px breakpoint.
      for (const width of [320, 401, 390]) {
        await p.setViewportSize({width, height:844});
        await p.goto('about:blank');
        const release = await holdHealthReads(p, ['health.incidents']);
        try {
          await p.goto(`${base}#/health`);
          await p.locator('.hi-host').waitFor();
          await p.locator('.hi-incidents[aria-busy="true"]').waitFor();
          const before = await healthGeometry(p);
          await release();
          await p.locator('[data-hi-dismissed]').waitFor();
          assert.equal(await p.locator('.hi-count').innerText(), '1');
          const after = await healthGeometry(p);
          const fits = await p.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1);
          layouts.push({width, before, after, fits});
        } finally { await release(); }
      }
      await p.locator('[data-hi-dismissed]').click();
      await p.locator(`[data-hi-select="${web.incident_id}"]`).click();
      assert.equal(await p.locator('[data-hi-disposition="escalated"]').isEnabled(), true);
      assert.equal(await verifyIncidentResize(p), true);
      await p.locator('[data-hi-disposition="escalated"]').click();
      await p.waitForFunction(() => document.querySelector('.hi-count')?.textContent === '2');
    } finally { await ctx.close(); }
    assert.equal((await list('attention')).attention_count,2);
    await fs.writeFile(path.join(out, 'health-dismissed-layout.json'), JSON.stringify(layouts));
    assert.ok(layouts.every(({before, after, fits}) => fits && Math.abs(before.incidentHeight - after.incidentHeight) <= 1
      && Math.abs(before.hostTop - after.hostTop) <= 1), JSON.stringify(layouts));
  },page);
  await check('Failure to persist never hides the incident or reports success',async()=>{
    await page.reload();await page.locator('#hi-incidents-toggle').click();await page.locator(`[data-hi-select="${web.incident_id}"]`).click();
    await page.route('**/api/v3/health.incident.update',route=>route.fulfill({status:409,contentType:'application/json',body:JSON.stringify({ok:false,error:{code:'configuration_conflict',message:'Incident changed; refresh'}})}));
    await page.locator('[data-hi-disposition]').click();
    const failure=page.locator('#hi-selected-detail .hi-action-result');
    await failure.filter({hasText:'[configuration_conflict]: Incident changed; refresh'}).waitFor();
    const expected=await page.evaluate(()=>window.DevCoordinatorI18n.t('common.error_conflict'));
    assert.equal(await failure.innerText(),`Could not save: ${expected} [configuration_conflict]: Incident changed; refresh`);
    assert.equal((await list('attention')).attention_count,2);assert.equal(await page.locator('[data-hi-disposition]').isEnabled(),true);await page.unroute('**/api/v3/health.incident.update');
  },page);
  await check('Paging, recovery and recurrence keep exact incident identities',async()=>{
    const first=await call('health.incidents',{view:'attention',limit:1});assert.equal(first.incidents.length,1);assert.ok(first.next_before);const second=await call('health.incidents',{view:'attention',limit:1,before:first.next_before});assert.notEqual(first.incidents[0].incident_id,second.incidents[0].incident_id);
    await call('health.incident.update',{incident_id:disk.incident_id,expected_revision:disk.revision,status:'dismissed'});
    await call('fixture.incident.recur');const all=await list('all');const next=all.incidents.find(i=>i.alert_key==='host/disk'&&i.condition_active);assert.notEqual(next.incident_id,disk.incident_id);assert.equal(next.status,'unreviewed');assert.equal(all.incidents.find(i=>i.incident_id===disk.incident_id).status,'dismissed');
  },page);
  await check('Recovered incidents keep focus on an available action and cannot be restored', async () => {
    await page.reload();
    await page.locator('[data-hi-dismissed]').click();
    await page.locator(`[data-hi-select="${disk.incident_id}"]`).click();
    const detail = page.locator('#hi-selected-detail');
    await detail.locator('.hi-recovered').waitFor();
    const restore = detail.locator('[data-hi-disposition="escalated"]');
    assert.equal(await restore.isDisabled(), true);
    assert.equal(await verifyIncidentResize(page), true);
    assert.equal(await detail.locator('[data-hi-resources]').evaluate(e => e === document.activeElement), true);
    assert.equal(await restore.isDisabled(), true);
    assert.equal((await list('dismissed')).incidents.find(i => i.incident_id === disk.incident_id)?.condition_active, false);
  }, page);
  await check('Viewer cannot read or alter host incident dispositions',async()=>{
    const read=await request('health.incidents',{},'viewer@example.test');assert.equal(read.error.code,'permission_denied');const write=await request('health.incident.update',{incident_id:web.incident_id,expected_revision:3,status:'dismissed'},'viewer@example.test');assert.equal(write.error.code,'permission_denied');
  },page);
  await check('Host incident action leads to the real repository resource view',async()=>{
    const next=(await list('all')).incidents.find(i=>i.alert_key==='host/disk'&&i.condition_active);
    disk=await call('health.incident.update',{incident_id:next.incident_id,expected_revision:0,status:'escalated',...response});
    await page.reload();await page.locator('#hi-incidents-toggle').click();await page.locator(`[data-hi-select="${disk.incident_id}"]`).click();await page.locator('[data-hi-resources]').click();assert.equal(await page.locator('[data-hi-sort="storage_bytes"]').getAttribute('aria-pressed'),'true');assert.equal(await page.locator('#hi-repositories-heading').evaluate(e=>e===document.activeElement),true);
  },page);
  await check('Repository families contain generated checkouts and summarize repeat deployments',async()=>{
    const row=page.locator('.hi-repo-row').filter({hasText:'quartz-kit'});assert.equal(await row.count(),1);assert.ok((await row.innerText()).includes('60 completed'));
    assert.equal(await page.locator('.hi-repo-name').filter({hasText:'7.4.2'}).count(),0);
    await row.locator('summary').click();assert.equal(await row.locator('.hi-checkout').count(),2);assert.equal(await row.locator('.hi-checkout li').count(),2);
    const field=page.locator('[data-hi-repo-search]');await field.fill('7.4.2');assert.equal(await page.locator('.hi-repo-row').count(),1);await field.fill('');
    await page.locator('.hi-attribution summary').click();assert.equal(await page.locator('.hi-storage-breakdown>div').count(),5);
  },page);
  if(process.env.HEALTH_FORMAL === '1') {
    const index=await page.request.get(base);assert.equal(index.status(),200);
    assert.ok((await index.body()).equals(await fs.readFile(path.join(root,'console/index.html'))));
    const sourceBinding={expected:index.headers().etag,responseHeader:'etag',metaName:null};
    const reviewInputs=healthFormalConfig({root,base,theme:'light',playwrightModuleDir:'',cookie:'',sourceBinding,incidentId:web.incident_id}).targets[0].reviewInputs;
    const observed=[];
    for(const file of reviewInputs){const response=await page.request.get(new URL(file.path.slice('console/'.length),base).href);const bytes=await response.body();assert.equal(response.status(),200);assert.ok(bytes.equals(await fs.readFile(path.join(root,file.path))),file.path);observed.push({path:file.path,sha256:createHash('sha256').update(bytes).digest('hex')});}
    await fs.writeFile(path.join(out,'served-ui-inputs.json'),JSON.stringify({sourceBinding,files:observed},null,2));
    for(const theme of ['light','dark']) await check(`Formal ${theme} incident journeys`,async()=>{
      const formalOut=path.join(out,`formal-${theme}`);await fs.mkdir(formalOut,{recursive:true});
      const config=healthFormalConfig({root,base,theme,
        playwrightModuleDir:process.env.CONSOLE_VERIFY_PLAYWRIGHT?path.join(process.env.CONSOLE_VERIFY_PLAYWRIGHT,'node_modules'):'/opt/holyskills-validation-runtime/node_modules',
        cookie:`dc2_session=${cookieFor('owner@example.test').value}`,sourceBinding,incidentId:web.incident_id});
      const input=path.join(formalOut,'input.private.json');await fs.writeFile(input,JSON.stringify(config),{mode:0o600});
      try {const result=await promisify(execFile)(process.execPath,[path.join(root,'skills/formal-web-ui-verification/scripts/formal_web_ui_verify.mjs'),'--config',input,'--json-out',path.join(formalOut,'report.json'),'--markdown-out',path.join(formalOut,'report.md'),'--screenshot-dir',path.join(formalOut,'screenshots')],{cwd:root,maxBuffer:1024*1024});await fs.writeFile(path.join(formalOut,'receipt.json'),result.stdout);}finally{await fs.rm(input);}
      const report=JSON.parse(await fs.readFile(path.join(formalOut,'report.json'),'utf8'));
      assert.equal(report.formal.result,'passed',JSON.stringify({result:report.formal.result,gaps:report.formal.gaps}));
    },page);
  }
  await fs.writeFile(path.join(out,'health-fixture-identities.json'),JSON.stringify({web:web.incident_id,disk:disk.incident_id}));
}
