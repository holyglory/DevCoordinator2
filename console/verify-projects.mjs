// Extends the existing real edge/ControlPlane/PostgreSQL browser harness.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { createHash } from 'node:crypto';
import { agentSettingsFormalConfig, explorerFormalConfig, projectNavigationFormalConfig } from './project-explorer-formal.mjs';
import { hasFreshGithubObservation, retainedPrimary, verifyAgentSettingsJourney } from './verify-live-projects.mjs';
import { verifyTelegramSettings } from './verify-telegram-settings.mjs';
const execute = promisify(execFile);

const atlas = { project: 'project-atlas', repository: 'r1111111111111111' };
const beacon = { project: 'project-beacon', repository: 'r2222222222222222' };

async function assertProjectRoute(page, destination, view, expected = {}) {
  // A hash navigation can leave the old gallery in the outlet while the new
  // project membership is resolving. Wait for the final scoped identity.
  await page.waitForFunction(({project,view,expected}) => {
    const [path,search] = location.hash.split('?');
    const params = new URLSearchParams(search);
    return path === `#/projects/${project}` && params.get('view') === view
      && Object.entries(expected).every(([key,value]) => params.get(key) === value);
  }, {project:destination.project,view,expected});
}

async function selectFeature(page, view) {
  const link = page.locator(`[data-project-view="${view}"]`);
  await link.waitFor({state:'attached'});
  if (!await link.isVisible()) await page.locator('[data-project-directory-toggle]').click();
  await link.click();
}

async function verifyProjectNavigation({page,browser,base,cookieFor,check}) {
  await page.setViewportSize({width:1487,height:1058});
  await check('Choose a project, open Sketches directly, switch projects, and return to the exact collection', async () => {
    await page.goto(`${base}#/projects`);
    await page.locator('main [data-choose-project]').filter({hasText:'Atlas'}).click();
    await page.locator('.pe-overview').waitFor();
    await assertProjectRoute(page, atlas, 'overview');
    const rail = await page.locator('[data-project-list]').elementHandle();
    const features = await page.locator('[data-project-view]').evaluateAll(links => links.map(link => link.dataset.projectView));
    assert.deepEqual(features, ['overview','copies','branches','storage','history','plan','progress','usage','performance','deployments','tests','sketches','decisions','glossary']);
    const sketchFeature = page.locator('[data-project-view="sketches"]');
    assert.equal(await sketchFeature.isVisible(), true);
    const read = page.waitForRequest(request => request.url().endsWith('/design.sketch.list'));
    await sketchFeature.click();
    assert.equal((await read).postDataJSON().repository_id, atlas.repository);
    const empty = page.locator('[data-collection] .notice');
    await empty.waitFor();
    assert.match(await empty.innerText(), /No sketches/);
    await assertProjectRoute(page, atlas, 'sketches', {repository:atlas.repository});
    assert.equal(await page.locator('#repository-sidebar:visible, .pe-projects:visible').count(),0);
    const search=page.locator('.mockup-search input[type="search"], .mockup-search input[name=q]').first();
    await search.fill('Atlas only');
    await search.press('Enter');
    await page.waitForURL(url => new URLSearchParams(url.hash.split('?')[1]).get('q') === 'Atlas only');
    const beaconRead=page.waitForResponse(response=>response.url().endsWith('/design.sketch.list') && response.request().postDataJSON().repository_id===beacon.repository);
    await page.locator('[data-project-list] a').filter({hasText:'Beacon'}).click();
    await beaconRead;
    await empty.waitFor();
    await assertProjectRoute(page, beacon, 'sketches', {repository:beacon.repository,q:null,sketch:null,surface:null});
    assert.equal(await page.locator('[data-project-title]').innerText(),'Beacon');
    assert.equal(await rail.evaluate(node => node.isConnected), true, 'the persistent project rail survives feature and project changes');
    await page.reload();
    await empty.waitFor();
    await assertProjectRoute(page, beacon, 'sketches', {repository:beacon.repository});
    await page.goBack();
    await page.locator('.mockup-search').waitFor();
    await assertProjectRoute(page, atlas, 'sketches', {repository:atlas.repository,q:'Atlas only'});
  }, page);
  await check('Bare feature bookmarks request an explicit project despite remembered context', async () => {
    await page.goto(`${base}#/sketches/${atlas.repository}`);
    await page.locator('[data-collection]').waitFor();
    await assertProjectRoute(page, atlas, 'sketches', {repository:atlas.repository});
    await page.goto(`${base}#/sketches`);
    const link=page.locator('main [data-choose-project]').filter({hasText:'Beacon'});
    await link.waitFor();
    assert.equal(new URL(page.url()).hash,'#/projects?view=sketches');
    assert.equal(await page.locator('.mockup-gallery').count(),0);
    await link.click();
    await page.locator('[data-collection]').waitFor();
    await assertProjectRoute(page, beacon, 'sketches', {repository:beacon.repository});
    await page.locator('#nav-toggle').click();
    assert.equal(await page.locator('#nav a[data-view=sketches], #nav [data-view=test-capacity], #nav [data-view=test-retention], #nav [data-view=agent-settings]').count(),0);
    assert.match(await page.locator('#nav-storage').innerText(),/Host storage/i);
    await page.locator('#nav a[data-view=admin]').click();
    // The loading placeholder already has this heading while the previous
    // project's rail is still on screen. Check the settled destination.
    await page.locator('main:not([aria-busy]) #test-capacity-open').waitFor();
    await page.locator('main h1').filter({hasText:'Administration'}).waitFor();
    assert.equal(await page.locator('[data-project-list]:visible, [data-project-view]:visible').count(),0);
  }, page);
  await check('An explicitly mismatched repository cannot open its Sketches under another project', async () => {
    const reads=[];
    const observe=req=>{if(/\/design\.sketch\.(?:list|search)$/.test(req.url())) reads.push(req.postDataJSON().repository_id);};
    page.on('request',observe);
    try {
      await page.goto(`${base}#/projects/${atlas.project}?view=sketches&repository=${beacon.repository}`);
      await page.locator('main > .notice, main [role=alert]:visible, main [data-choose-repository]').first().waitFor();
      assert.equal(await page.locator('.mockup-gallery:visible').count(),0);
      assert.deepEqual(reads,[]);
    } finally { page.off('request',observe); }
  },page);
  await check('A viewer sees authorized projects and cannot choose administrator-only destinations', async () => {
    const context=await browser.newContext({viewport:{width:1440,height:900}});
    try {
      await context.addCookies([cookieFor('viewer@example.test')]);
      const p=await context.newPage();
      await p.goto(`${base}#/plan/${atlas.repository}`);
      await p.locator('.plan-context').waitFor();
      await p.locator('[data-project-list] a').filter({hasText:'Atlas'}).waitFor();
      await assertProjectRoute(p,atlas,'plan',{repository:atlas.repository});
      assert.equal(await p.locator('[data-project-list] a').filter({hasText:'Beacon'}).count(),0);
      assert.equal(await p.locator('[data-project-view="sketches"], [data-project-view="performance"]').count(),0);
    } finally { await context.close(); }
  });
}

async function verifyAgentProfiles({page, base, call, check, fixture, temporary}) {
  const rootId = fixture.repository_id;
  const harness = 'other';
  const role = 'backend_implementation';
  const row = page.locator('[data-agent-role="' + role + '"]');
  const picker = page.locator('#agent-repository');
  const options = () => picker.locator('option').evaluateAll(nodes => nodes.map(o => ({id:o.value, name:o.textContent})));
  const profile = id => call('agent.settings.get', {scope:'repository', repository_id:id, harness}, null);
  const assignment = async id => (await call('agent.instruction.current', {repository_id:id}, null))
    .assignments.find(a => a.role_id === role);
  const clone = async name => {
    const directory = path.join(temporary, name);
    await execute('git', ['clone', '--quiet', '--no-hardlinks', fixture.primary, directory]);
    const registered = await call('repository.register', {path:directory}, null);
    assert.notEqual(registered.repository_id, rootId);
    return {directory, id:registered.repository_id};
  };
  const open = async () => {
    await page.goto(base + '#/admin?settings=agents');
    await page.locator('main:not([aria-busy]) #agent-harness').waitFor();
    await page.selectOption('#agent-harness', harness);
    await row.locator('[data-agent-model] option[value="fixture-small"]').waitFor({state:'attached'});
    await page.locator('[data-agent-scope="repository"]').click();
    await picker.waitFor();
  };
  const select = async id => {
    if (await picker.inputValue() === id) return;
    const before = await picker.elementHandle();
    await picker.selectOption(id);
    await page.waitForFunction(old => !old.isConnected, before);
    await before.dispose();
    await picker.waitFor();
    assert.equal(await picker.inputValue(), id);
  };

  if (process.env.CONSOLE_VERIFY_CODEX_CLI) await check('Agent Settings discovers actual CLI choices on first read and persists a supported pair', async () => {
    const browserReads = [];
    const capture = request => {
      if (request.url().endsWith('/agent.settings.get')) browserReads.push(request.postDataJSON());
    };
    page.on('request', capture);
    try {
      await page.goto(base + '#/admin?settings=agents');
      await page.locator('#agent-harness').waitFor();
      assert.equal(await page.locator('#agent-harness').inputValue(), 'codex');
      assert.equal(await page.locator('[data-agent-role]').count(), 13);
      assert.equal(await page.locator('.agent-row-status.warn').count(), 0);
      assert.equal(browserReads[0].scope, 'global');
      assert.equal(browserReads[0].harness, 'codex');
      // Exercise the bounded second discovery when the provider was busy.
      await page.locator('.agent-capability .agent-status.ok').waitFor({timeout:105000});
      const read = () => call('agent.settings.get', {scope:'global',harness:'codex'}, null);
      const current = await read();
      assert.equal(current.capabilities.fresh, true);
      assert.ok(current.capabilities.expires_at_ms > Date.now());
      const models = row.locator('[data-agent-model]'), efforts = row.locator('[data-agent-effort]');
      const pairs = current.capabilities.pairs;
      assert.ok(pairs.length > 0);
      const values = select => select.locator('option:not(:disabled)').evaluateAll(options => options.map(o => o.value).filter(Boolean).sort());
      assert.deepEqual(await values(models), [...current.capabilities.models].sort());
      await row.locator('[data-agent-action]').selectOption('always_spawn');
      for (const model of current.capabilities.models) {
        await models.selectOption(model);
        assert.deepEqual(await values(efforts), pairs.filter(pair => pair.model === model).map(pair => pair.effort).sort());
      }
      const pair = pairs.at(-1);
      await models.selectOption(pair.model);
      await efforts.selectOption(pair.effort);
      const saved = page.waitForResponse(response => response.url().endsWith('/agent.settings.save'));
      await page.locator('#agent-save').click();
      const result = await (await saved).json();
      assert.equal(result.ok, true);
      assert.equal(result.data.revision, current.revision + 1);
      await page.reload();
      await page.locator('.agent-capability .agent-status.ok').waitFor();
      assert.equal(await models.inputValue(), pair.model);
      assert.equal(await efforts.inputValue(), pair.effort);
      const stored = (await read()).rules.find(rule => rule.role_id === role);
      assert.equal(stored.model, pair.model);
      assert.equal(stored.effort, pair.effort);
      assert.equal(stored.inherited || stored.stale, false);
      console.log(JSON.stringify({cliCatalog:true, models:current.capabilities.models.length, pairs:pairs.length,
        initialReads:browserReads.length, revision:result.data.revision}));
    } finally { page.off('request', capture); }
  }, page);
  if (process.env.CONSOLE_VERIFY_CODEX_CLI) await check('Installed profile inspection checks every model and repository without a write',async()=>{
    await page.reload();
    await verifyAgentSettingsJourney({page,base,repository:rootId,
      read:params=>call('agent.settings.get',params,null),check:(name,passed)=>assert.ok(passed,name)});
    await page.reload();
  },page);
  let derived;
  await check('Agent Settings lists a verified source once and keeps unrelated repositories', async () => {
    await call('agent.capabilities.report', {
      harness, models:['fixture-small','fixture-large'], efforts:['medium','high'],
      pairs:[{model:'fixture-small',effort:'medium'},{model:'fixture-large',effort:'high'}],
    }, null);
    derived = await clone('temporary-agent-copy');
    await page.setViewportSize({width:1487,height:1058});
    await open();
    const entries = await options();
    assert.equal(entries.filter(r => r.id === rootId && r.name.trim()).length, 1);
    assert.equal(entries.some(r => r.id === derived.id), false);
    assert.ok(entries.some(r => r.id === beacon.repository));
  }, page);
  await check('Agent Settings saves an allowed pair and applies it to linked and derived copies after reload', async () => {
    await select(rootId);
    await row.locator('[data-agent-action]').selectOption('always_spawn');
    await row.locator('[data-agent-model]').selectOption('fixture-small');
    assert.equal(await row.locator('[data-agent-effort] option[value="high"]').isDisabled(), true);
    await row.locator('[data-agent-effort]').selectOption('medium');
    const saved = page.waitForResponse(response => response.url().endsWith('/agent.settings.save'));
    await page.locator('#agent-save').click();
    const result = await (await saved).json();
    assert.equal(result.ok, true);
    assert.equal(result.data.repository_id, rootId);
    assert.equal(result.data.revision, 1);
    await page.reload();
    await open();
    await select(rootId);
    assert.equal(await row.locator('[data-agent-action]').inputValue(), 'always_spawn');
    assert.equal(await row.locator('[data-agent-model]').inputValue(), 'fixture-small');
    assert.equal(await row.locator('[data-agent-effort]').inputValue(), 'medium');
    const linked = await call('repository.register', {path:fixture.feature}, null);
    assert.equal(linked.repository_id, rootId);
    for (const id of [rootId,linked.repository_id,derived.id]) {
      const current = await profile(id), instruction = await assignment(id);
      assert.equal(current.repository_id, rootId);
      assert.equal(current.revision, 1);
      assert.equal(instruction.action, 'always_spawn');
      assert.equal(instruction.model, 'fixture-small');
      assert.equal(instruction.effort, 'medium');
    }
    assert.equal((await assignment(beacon.repository)).action, 'never_spawn');
  }, page);
  await check('Agent Settings only pins edited roles and follows later global changes', async () => {
    const untouched = current => current.rules.find(rule => rule.role_id === 'testing');
    assert.equal(untouched(await profile(rootId)).inherited, true);
    const global = await call('agent.settings.save', {
      scope:'global', harness, expected_revision:0,
      rules:[{role_id:'testing',action:'always_spawn',model:'fixture-large',effort:'high'}],
    }, null);
    assert.equal(untouched(global).inherited, false);
    for (const id of [rootId, derived.id]) {
      const rule = untouched(await profile(id));
      assert.equal(rule.inherited, true);
      assert.equal(rule.model, 'fixture-large');
    }
    await page.reload();
    await open();
    await select(rootId);
    assert.equal(await page.locator('[data-agent-role="testing"] [data-agent-model]').inputValue(), 'fixture-large');
  }, page);
  await check('Agent Settings clears an incompatible effort when the model changes', async () => {
    await select(rootId);
    await row.locator('[data-agent-model]').selectOption('fixture-large');
    assert.equal(await row.locator('[data-agent-effort]').inputValue(), '');
    assert.equal(await row.locator('[data-agent-effort] option[value="medium"]').isDisabled(), true);
    await row.locator('[data-agent-effort]').selectOption('high');
    await row.locator('[data-agent-model]').selectOption('fixture-small');
    assert.equal(await row.locator('[data-agent-effort]').inputValue(), '');
  }, page);
  await check('Agent Settings retains distinct names and a per-copy exception until an explicit reset is saved', async () => {
    const register = async directory => (await call('repository.register', {path:directory}, null)).repository_id;
    const init = async name => {
      const directory = path.join(temporary, name, 'same-name');
      await fs.mkdir(directory, {recursive:true});
      await execute('git', ['init','--quiet',directory]);
      await execute('git', ['-C',directory,'-c','user.name=Fixture','-c','user.email=fixture@example.test','commit','-q','--allow-empty','-m',name]);
      return directory;
    };
    const parent = await init('first'), other = await init('second');
    const copy = path.join(temporary, 'older-copy');
    await execute('git', ['clone','--quiet','--no-hardlinks',parent,copy]);
    const copyId = await register(copy);
    const save = (id, model, effort) => call('agent.settings.save', {
      scope:'repository', repository_id:id, harness, expected_revision:0,
      rules:[{role_id:role,action:'always_spawn',model,effort}],
    }, null);
    await save(copyId, 'fixture-small', 'medium');
    const parentId = await register(parent), otherId = await register(other);
    assert.notEqual(parentId, otherId);
    await save(parentId, 'fixture-large', 'high');
    await page.reload();
    await open();
    const entries = await options();
    const label = id => entries.find(r => r.id === id)?.name;
    assert.ok(label(parentId) && label(otherId) && label(parentId) !== label(otherId));
    assert.match(label(copyId), /Repository override/);
    await select(copyId);
    assert.equal(await row.locator('[data-agent-model]').inputValue(), 'fixture-small');
    await page.locator('#agent-reset').click();
    await row.locator('[data-agent-model] option[value="fixture-large"]:checked').waitFor({state:'attached'});
    assert.equal((await assignment(copyId)).model, 'fixture-small', 'reset only stages an edit');
    const saved = page.waitForResponse(response => response.url().endsWith('/agent.settings.save'));
    await page.locator('#agent-save').click();
    const response = await saved;
    assert.deepEqual(response.request().postDataJSON().rules, []);
    assert.equal(response.request().postDataJSON().repository_id, copyId);
    assert.equal((await response.json()).data.repository_id, parentId);
    await picker.locator('option[value="' + parentId + '"]:checked').waitFor({state:'attached'});
    assert.equal((await options()).some(r => r.id === copyId), false);
    assert.equal((await profile(copyId)).repository_id, parentId);
    assert.equal((await profile(parentId)).revision, 1);
    assert.equal((await assignment(copyId)).model, 'fixture-large');
    assert.equal((await assignment(otherId)).action, 'never_spawn');
  }, page);
}

export async function verifyProjects({page,browser,base,call,request,check,cookieFor,out,root,temporary}) {
  page.setDefaultTimeout(8000);
  const fixture=await call('fixture.projects.context');
  const id=fixture.project_id, route=`${base}#/projects/${encodeURIComponent(id)}`;
  if (process.env.CONSOLE_VERIFY_AGENT_SETTINGS_ONLY) {
    await verifyTelegramSettings({page, base, call, request, check});
    return verifyProjectFormals({page,base,call,check,cookieFor,out,root,temporary,id});
  }
  await verifyProjectNavigation({page,browser,base,cookieFor,check});
  const branch=()=>page.locator('[data-pe-branch]').filter({hasText:'feature/sample-list-sort'});
  await check('Live handoff requires a recent complete GitHub observation independent of local availability',async()=>{
    const now=Date.now(),last_success=new Date(now).toISOString();
    const fresh={github_url:'https://github.com/fixture-owner/fixture-project',refresh_state:'failed',error:'Local snapshot unavailable',github_observation:{job_id:'fixture-refresh',state:'fresh',last_success}};
    assert.equal(hasFreshGithubObservation(fresh,now),true);
    for(const observation of [null,{...fresh.github_observation,state:'failed'},{...fresh.github_observation,job_id:null},{...fresh.github_observation,last_success:'invalid'},{...fresh.github_observation,last_success:new Date(now-11*60*1000).toISOString()},{...fresh.github_observation,last_success:new Date(now+1000).toISOString()}]) {
      assert.equal(hasFreshGithubObservation({...fresh,refresh_state:'fresh',error:null,last_success,github_observation:observation},now),false);
    }
  });
  await check('Project lists preserve explicit product membership',async()=>{
    const result=await call('project.list',{},'owner@example.test');
    assert.equal(result.projects.filter(p=>p.project_id===id).length,1);
    assert.equal(result.projects.find(p=>p.project_id===id).repository_count,2);
    const other=await call('project.list',{},'outsider@example.test');
    assert.equal(other.projects.some(p=>p.project_id===id),false);
  });
  await check('Select a registered worktree from Tests and reopen the same checkout', async () => {
    const repository = fixture.repository_id, tree = fixture.feature_worktree_id;
    const state = await call('project.status', {project_id:id});
    const primary = state.checkouts.find(row => row.role === 'primary' && row.repository_id === repository);
    assert.ok(primary);
    const selector = '[data-pick-worktree="' + tree + '"]';
    const trigger = page.locator('[data-worktree-trigger]');
    await page.goto(route + '?' + new URLSearchParams({view:'tests',repository}));
    await page.locator('#test-runs-collection').waitFor({state:'attached'});
    await trigger.click();
    const group = page.locator('[data-worktree-group="' + repository + '"]');
    await group.locator(selector).waitFor();
    assert.equal(await page.locator('[data-worktree-repository]').count(), state.repositories.length);
    assert.equal(await group.locator('[data-pick-worktree="' + primary.worktree_id + '"] small').innerText(), 'Primary');
    const search = page.locator('[data-worktree-search]');
    await search.fill('sample-list-sort');
    await group.locator('[data-pick-worktree="' + primary.worktree_id + '"]').waitFor({state:'detached'});
    assert.match(await group.locator(selector).innerText(), /feature\/sample-list-sort/);
    const requested = () => page.waitForResponse(response => response.url().endsWith('/api/v3/test.list')
      && response.request().postDataJSON().worktree_id === tree);
    const verifySelected = async read => {
      const response = await read;
      assert.equal(response.status(), 200);
      assert.equal(response.request().postDataJSON().repository_id, repository);
      const result = await response.json();
      assert.ok(result.ok && result.data.runs.every(run => run.repository_id === repository && run.worktree_id === tree));
      await page.locator('#test-runs-collection').waitFor({state:'attached'});
      assert.match(await trigger.innerText(), /feature\/sample-list-sort/);
    };
    const selected = requested();
    await group.locator(selector).click();
    await verifySelected(selected);
    const reopened = requested();
    await page.reload();
    await verifySelected(reopened);
    await trigger.click();
    await group.locator(selector + '[aria-current="true"]').waitFor();
    await search.press('Escape');
    assert.ok(await trigger.evaluate(button => button === document.activeElement));
  },page);
  await check('Explorer renders real branches and copy relationships',async()=>{
    await page.goto(route); await branch().waitFor();
    await branch().click();
    assert.match(await page.locator('[data-project-title]').innerText(),/Orchard Lab/);
    assert.equal(await page.locator('.pe-tree-panel').count(),2);
    assert.ok(await page.locator('.pe-copy.linked').count()>=1);
    assert.match(await page.locator('[data-pe-inspector]').innerText(),/Sorting preserves samples/);
    assert.equal(await page.locator('.pe-copy').filter({hasText:'Primary'}).count()>=1,true);
    // Branch inventory is available before Git has inspected each checkout.
    // Unknown cleanliness during that interval must never be treated as clean.
    await page.locator('[data-pe-refresh]:enabled').waitFor({timeout:30000});
    const state=await call('project.status',{project_id:id});
    assert.equal(state.checkouts.find(c=>c.worktree_id===fixture.feature_worktree_id).dirty,false);
    assert.ok(state.checkouts.some(c=>c.dirty===true));
    // Every folder leaf represents an observed checkout or its declared
    // artifact location; deployment references must never invent paths.
    const copyIds=await page.locator('.pe-copy').evaluateAll(rows=>rows.map(row=>row.dataset.peCopy));
    assert.ok(copyIds.every(copyId=>state.checkouts.some(c=>c.worktree_id===copyId)));
    await page.locator('[data-project-list] a[aria-current=page]').waitFor();
  },page);
  await check('Projects connect host navigation to the existing Plan',async()=>{
    await selectFeature(page,'plan');
    await page.locator('.plan-context').waitFor();
    assert.match(await page.locator('[data-project-title]').innerText(),/Orchard Lab/);
    await assertProjectRoute(page,{project:id},'plan',{repository:fixture.repository_id});
    await page.locator('#nav-toggle').click();
    await page.locator('#nav a[data-view=health]').click();
    await page.locator('#nav-toggle').click();
    await page.locator('#nav a[data-view=projects]').click();
    await page.locator('main [data-choose-project]').filter({hasText:'Orchard Lab'}).click();
    await selectFeature(page,'copies');
    await branch().waitFor();await branch().click();
    assert.match(await page.locator('[data-project-title]').innerText(),/Orchard Lab/);
  },page);
  await check('Branch metadata editing persists and reloads',async()=>{
    await page.locator('[data-pe-edit]').click();
    await page.locator('[data-pe-editor] [name=intent]').fill('Keep every sample label while changing sort order');
    await page.locator('[data-pe-editor] [name=owner]').fill('Explorer operator');
    await page.locator('[data-pe-editor] [type=submit]').click();
    await page.locator('[data-pe-editor]').waitFor({state:'detached'});
    const result=await call('project.status',{project_id:id});
    const row=result.branches.find(b=>b.branch_name==='feature/sample-list-sort');
    assert.equal(row.intent,'Keep every sample label while changing sort order');
    assert.equal(row.owner,'Explorer operator');
    await page.reload(); await branch().waitFor();await branch().click();
    await page.getByText('Keep every sample label while changing sort order',{exact:true}).waitFor();
  },page);
  await check('Concurrent edits cannot silently overwrite intent',async()=>{
    const data=await call('project.status',{project_id:id});const b=data.branches.find(b=>b.branch_name==='feature/sample-list-sort');
    await call('project.branch.update',{project_id:id,branch_id:b.branch_id,expected_revision:b.revision,next_action:'Review the new sort order'});
    const denied=await request('project.branch.update',{project_id:id,branch_id:b.branch_id,expected_revision:b.revision,intent:'Stale draft'},'owner@example.test');
    assert.equal(denied.ok,false);assert.match(denied.error.code,/conflict/);
  });
  await check('Selecting a branch loads its complete stored description',async()=>{
    const data=await call('project.status',{project_id:id});const row=data.branches.find(b=>b.branch_name==='feature/sample-list-sort');
    const full='Preserve every sample and label when sorting by the date of collection. '.repeat(18)+' Complete intent ends here.';
    await call('project.branch.update',{project_id:id,branch_id:row.branch_id,expected_revision:row.revision,intent:full});
    try {
      const list=await call('project.branch.list',{project_id:id,limit:50});
      assert.equal(list.branches.find(b=>b.branch_id===row.branch_id).details_omitted,true);
      await page.reload();await branch().waitFor();await branch().click();
      await page.locator('[data-pe-inspector]').getByText(full,{exact:true}).waitFor();
    } finally {
      const current=await call('project.branch.get',{project_id:id,branch_id:row.branch_id});
      await call('project.branch.update',{project_id:id,branch_id:row.branch_id,expected_revision:current.revision,intent:row.intent});
      await page.reload();await branch().waitFor();await branch().click();
    }
  },page);
  await check('Commit disclosure comes from actual Git history',async()=>{
    if(await page.locator('[data-pe-cancel-edit]').isVisible()) await page.locator('[data-pe-cancel-edit]').click();
    await page.locator('[data-pe-show-commits]').check();
    await page.locator('.pe-commit').first().waitFor();
    assert.match(await page.locator('.pe-commits').innerText(),/Preserve labels when sorting samples/);
    await fs.writeFile(path.join(fixture.feature,'continued-work.txt'),'The selected branch continues after the first observation.\n');
    await execute('git',['-C',fixture.feature,'add','continued-work.txt']);
    await execute('git',['-C',fixture.feature,'-c','user.name=Explorer fixture','-c','user.email=fixture@example.test','commit','-qm','Continue the selected branch']);
    await execute('git',['-C',fixture.feature,'push','-q','origin','HEAD']);
  },page);
  await check('Refresh shows published heads during slow inspections and keeps successful results on a partial finish',async()=>{
    const refresh=page.locator('[data-pe-refresh]');
    await page.locator('[data-pe-refresh]:enabled').waitFor({timeout:30000});
    const head=(await execute('git',['-C',fixture.feature,'rev-parse','HEAD'])).stdout.trim().slice(0,8);
    const operation='**/api/v3/project.job.status';
    let jobId, starts=0, reads=0, suspended=false, release;
    const keys=new Set();
    const finish=new Promise(resolve=>{ release=resolve; });
    let publish;
    const publishReady=new Promise(resolve=>{publish=resolve;});
    const observe=request=>{
      if(request.url().endsWith('/project.refresh')) {
        starts++;
        keys.add(request.postDataJSON().idempotency_key);
      }
      if(request.url().endsWith('/project.status')) reads++;
    };
    // Use real Git, inventory and job reads. Delay only the last progress
    // notification so the active and partial browser states are deterministic.
    const pause=async route=>{
      const response=await route.fetch(), body=await response.json(), job=body.data;
      if(job?.job_id===jobId && ['succeeded','complete','completed'].includes(job.state)) {
        const progress={repositories_total:2,inventories_processed:2,checkouts_processed:4,inspection_retries:1,last_progress_at:job.finished_at};
        if(!suspended) {
          suspended=true;
          Object.assign(job,{state:'running',finished_at:null,error:null,refresh_progress:{...progress,phase:'retry',incomplete:false}});
        } else {
          await finish;
          Object.assign(job,{state:'partial',error:'Checkout inspection unavailable',refresh_progress:{...progress,phase:'complete',incomplete:true}});
        }
      }
      await route.fulfill({response,json:body});
    };
    const identify=async route=>{
      const response=await route.fetch(), body=await response.json();
      jobId=body.data.job_id;
      await publishReady;
      await route.fulfill({response,json:body});
    };
    page.on('request',observe);
    await page.route('**/api/v3/project.refresh',identify);
    await page.route(operation,pause);
    try {
      const waiting=page.waitForResponse(async response=>response.url().endsWith('/project.job.status') &&
        response.request().postDataJSON().job_id===jobId && (await response.json()).data.refresh_progress?.phase==='retry',{timeout:30000});
      await refresh.click();
      const pane=page.locator('.pe-local [role=tree]');
      const rows=pane.getByRole('treeitem');
      await rows.first().focus();
      await page.keyboard.press('End');
      const old=await pane.elementHandle();
      const focused=await rows.last().getAttribute('data-node');
      assert.equal(await page.evaluate(()=>document.activeElement?.dataset.node),focused);
      publish();
      await waiting;
      await branch().locator('.pe-node-sha').filter({hasText:head}).waitFor();
      // The new head replaces both trees while the last copy has focus.
      // Read the live tree and active row in one frame, never a detached pane.
      assert.equal(await old.evaluate(el=>el.isConnected),false);
      await old.dispose();
      const kept=await page.evaluate(()=>{
        const tree=document.querySelector('.pe-local [role=tree]');
        const node=document.activeElement;
        if(!tree.contains(node))return null;
        const row=node.getBoundingClientRect(),box=tree.getBoundingClientRect();
        return {key:node.dataset.node,tabstop:node.tabIndex,stops:tree.querySelectorAll('[role=treeitem][tabindex="0"]').length,
          visible:row.top>=box.top-1&&row.bottom<=box.bottom+1};
      });
      assert.deepEqual(kept,{key:focused,tabstop:0,stops:1,visible:true});
      await page.keyboard.press('Home');
      assert.equal(await page.evaluate(()=>document.activeElement?.dataset.node),await rows.first().getAttribute('data-node'));
      assert.equal(await refresh.getAttribute('aria-busy'),'true');
      assert.match(await page.locator('[data-pe-freshness]').innerText(),/Refreshing/);
      const during=reads;
      assert.ok(during>0 && during<=2,`unexpected inventory reads: ${during}`);
      release();
      await page.locator('[data-pe-refresh]:enabled').waitFor();
      await page.locator('[data-pe-error]').filter({hasText:'Checkout inspection unavailable'}).waitFor();
      assert.match(await page.locator('[data-pe-freshness]').innerText(),/Refresh incomplete/);
      assert.equal(await branch().locator('.pe-node-sha').innerText(),head);
      assert.equal(starts,1);
      assert.equal(reads,during+1);
      const retried=page.waitForRequest(request=>request.url().endsWith('/project.refresh'));
      await page.unroute(operation,pause);
      await page.locator('[data-pe-error] button').click();
      await retried;
      await page.locator('[data-pe-refresh]:enabled').waitFor({timeout:30000});
      assert.equal(starts,2);
      assert.equal(keys.size,2);
      assert.equal(await page.locator('[data-pe-error]').isVisible(),false);
      assert.doesNotMatch(await page.locator('[data-pe-freshness]').innerText(),/incomplete/i);
    } finally {
      publish();
      release();
      await page.locator('[data-pe-refresh]:enabled').waitFor({timeout:30000});
      await page.unroute(operation,pause);
      await page.unroute('**/api/v3/project.refresh',identify);
      page.off('request',observe);
    }
    await page.locator('.pe-commit').filter({hasText:'Continue the selected branch'}).waitFor({timeout:30000});
  },page);
  await check('A background refresh preserves the active branch and path search',async()=>{
    await page.locator('[data-pe-search] input').fill('sample-list');await page.locator('[data-pe-search] button').click();
    await branch().waitFor();
    await page.locator('[data-pe-refresh]:not([disabled])').waitFor();await page.locator('[data-pe-refresh]').click();
    await page.locator('[data-pe-refresh]:not([disabled])').waitFor({timeout:30000});
    assert.ok((await page.locator('[data-pe-branch]').allTextContents()).every(text=>text.includes('sample-list')));
    await page.locator('[data-pe-search] input').fill('');await page.locator('[data-pe-search] button').click();
    await page.locator('[data-pe-branch]').filter({hasText:'catalog-export'}).waitFor();
  },page);
  await check('Source and build space keeps missing values explicit',async()=>{
    await selectFeature(page,'storage');
    await page.locator('.pe-storage').waitFor();
    assert.match(await page.locator('.pe-storage').innerText(),/Not measured/);
    const data=await call('project.status',{project_id:id});
    assert.ok(data.storage.unmeasured_count>0);
  },page);
  await check('Phone storage keeps its caption readable and labels every amount',async()=>{
    try {
      await page.setViewportSize({width:390,height:664});
      for(const theme of ['light','dark']) {
        await page.evaluate(theme=>{document.documentElement.dataset.theme=theme;localStorage.setItem('dc2-theme',theme);},theme);
        // A refresh can replace the entire storage table as the phone
        // media query is applied. Measure a visible caption on a live frame.
        await page.locator('.pe-storage-table caption').waitFor({state:'visible'});
        const facts=await page.evaluate(()=>{
          const table=document.querySelector('.pe-storage-table');
          const caption=table.querySelector('caption'),style=getComputedStyle(caption);
          return {captionHeight:caption.getBoundingClientRect().height,lineHeight:parseFloat(style.lineHeight)||parseFloat(style.fontSize)*1.5,rows:[...table.querySelectorAll('tbody tr')].map(row=>row.innerText)};
        });
        assert.ok(facts.captionHeight>0&&facts.captionHeight<=facts.lineHeight*2+1&&facts.rows.length>0&&facts.rows.every(row=>/Source\s*(?:[\d.,]+\s*[KMGT]?i?B|Not measured)/.test(row)&&/Builds\s*(?:[\d.,]+\s*[KMGT]?i?B|Not measured)/.test(row)),JSON.stringify({theme,...facts}));
      }
    } finally {await page.setViewportSize({width:1440,height:900});}
  },page);
  await check('Project history records actual metadata changes',async()=>{
    await selectFeature(page,'history');
    await page.locator('.pe-history li').first().waitFor();
    const history=await call('project.history',{project_id:id,limit:50});assert.ok(history.events.length>0);
  },page);
  await check('Operators edit only authorized project metadata',async()=>{
    const data=await call('project.status',{project_id:id},'operator@example.test');
    const b=data.branches.find(b=>b.branch_name==='feature/sample-list-sort');
    const result=await call('project.branch.update',{project_id:id,branch_id:b.branch_id,expected_revision:b.revision,owner:'Operator'},'operator@example.test');
    assert.equal(result.owner,'Operator');
    const context=await browser.newContext({viewport:{width:1440,height:1024}});
    try {await context.addCookies([cookieFor('operator@example.test')]);const p=await context.newPage();await p.goto(route);await p.locator('[data-pe-branch]').first().waitFor();await p.locator('[data-pe-branch]').filter({hasText:'feature/sample-list-sort'}).click();assert.equal(await p.locator('[data-pe-edit]').isVisible(),true);assert.equal(await p.locator('[data-pe-copy-path]').count(),0);}finally{await context.close();}
  });
  await check('Viewer reads exclude absolute paths and mutations',async()=>{
    const data=await call('project.status',{project_id:id},'viewer@example.test');
    assert.equal(data.permissions.edit,false);
    assert.ok(data.checkouts.every(c=>!Object.hasOwn(c,'absolute_path')));
    assert.ok(data.roots.every(c=>!Object.hasOwn(c,'absolute_path')));
    const b=data.branches[0];const rejected=await request('project.branch.update',{project_id:id,branch_id:b.branch_id,expected_revision:b.revision,owner:'Not allowed'},'viewer@example.test');assert.equal(rejected.ok,false);
    const context=await browser.newContext({viewport:{width:390,height:844}});
    try {await context.addCookies([cookieFor('viewer@example.test')]);const p=await context.newPage();await p.goto(route);await p.locator('[data-pe-branch]').first().waitFor();await p.locator('[data-pe-branch]').first().click();assert.equal(await p.locator('[data-pe-edit]').count(),0);assert.equal(await p.locator('[data-pe-remove]').count(),0);}finally{await context.close();}
  });
  await check('Primary local edits remain protected from removal',async()=>{
    const data=await call('project.status',{project_id:id});const primary=data.checkouts.find(c=>c.role==='primary'&&c.absolute_path===fixture.primary);assert.ok(primary);
    // Leave the other repository on page one. Resolve this primary from
    // the real registry, then reject stale or unrelated lookup responses.
    const firstPage={...data,checkouts:data.checkouts.filter(row=>row.worktree_id!==primary.worktree_id)};
    const lookup=async read=>retainedPrimary(firstPage,primary.repository_id,read);
    const resolved=await lookup(async(operation,params)=>{
      assert.equal(operation,'project.checkout.get');
      assert.deepEqual(params,{project_id:id,worktree_id:primary.worktree_id});
      return call(operation,params);
    });
    assert.equal(resolved.worktree_id,primary.worktree_id);
    for(const invalid of [{worktree_id:'other'},{repository_id:'other'},{role:'worktree'},{exists:false},{can_remove:true}]) {
      await assert.rejects(lookup(async()=>({...resolved,...invalid})),assert.AssertionError);
    }
    const params={project_id:id,expected_project_revision:data.revision,targets:[{worktree_id:primary.worktree_id,expected_revision:primary.revision}],idempotency_key:'browser-primary-removal-review'};
    const result=await request('project.checkout.remove.plan',params,'operator@example.test');
    if (result.ok) {
      let review=result.data;
      const retry=await call('project.checkout.remove.plan',params,'operator@example.test');assert.equal(retry.job.job_id,review.job.job_id);
      const deadline=Date.now()+30000;
      while(['queued','running','cancelling'].includes(review.job.state)&&Date.now()<deadline){
        await call('event.wait',{cursor:null,filters:[{filter_id:'project-browser-review',categories:['other'],kinds:['storage.job.progress','storage.job.finished','storage.job.failed'],deadline_at:new Date(Date.now()+1000).toISOString()}]},'operator@example.test');
        review=await call('project.checkout.remove.plan.status',{project_id:id,job_id:review.job.job_id},'operator@example.test');
      }
      assert.ok(!['queued','running','cancelling'].includes(review.job.state),'Review job did not finish');
      if(review.plan){
        assert.equal(review.plan.ready,false);
        assert.ok([...review.plan.blockers,...review.plan.targets.flatMap(t=>t.blockers)].some(reason=>/primary|canonical|protected|linked_worktrees/.test(reason)),JSON.stringify(review.plan));
      }else{assert.equal(review.job.state,'failed');assert.match(review.job.error_code,/primary|canonical|clone_has_linked_worktrees/);}
    } else {
      assert.equal(result.error.code,'storage_blocked',JSON.stringify(result.error));
      assert.match(result.error.message,/primary|canonical|clone_has_linked_worktrees/);
    }
    assert.equal((await fs.readFile(path.join(fixture.primary,'unsaved-notes.txt'),'utf8')).includes('must survive'),true);
    await page.goto(route); await page.locator(`[data-pe-copy="${primary.worktree_id}"]`).waitFor();
    await page.locator(`[data-pe-copy="${primary.worktree_id}"]`).click();
    await page.locator('[data-pe-remove]').click();
    const dialog=page.locator('.pe-removal-dialog[data-removal-result]'); await dialog.waitFor();
    assert.match(await dialog.innerText(),/primary|canonical|protected|linked.worktrees/i);
    assert.equal(await dialog.locator('[data-start]:enabled').count(),0);
    await dialog.locator('footer [data-close]').click();
  });
  await check('Removal review preserves the document viewport at narrow breakpoints',async()=>{
    const data=await call('project.status',{project_id:id});const primary=data.checkouts.find(c=>c.role==='primary'&&c.absolute_path===fixture.primary);assert.ok(primary);
    try {
      for(const width of [430,760]) {
        await page.setViewportSize({width,height:1058});
        await page.goto(`${route}?checkout=${primary.worktree_id}`);const explorer=page.locator(`[data-project-explorer][data-pe-checkout="${primary.worktree_id}"]`);await explorer.waitFor();await explorer.locator(`[data-pe-copy="${primary.worktree_id}"].selected`).waitFor();await explorer.locator('[data-pe-inspector][aria-busy="false"]').waitFor();const remove=explorer.locator('[data-pe-remove]');await remove.waitFor();await page.evaluate(() => document.querySelector('[data-pe-inspector]')?.scrollIntoView({ block: 'center' }));
        const before=await page.evaluate(()=>({x:scrollX,y:scrollY}));
        await remove.click();
        const dialog=page.locator('.pe-removal-dialog[data-removal-result]');await dialog.waitFor({timeout:30000});
        const after=await page.evaluate(()=>({x:scrollX,y:scrollY}));
        assert.ok(Math.abs(after.x-before.x)<=8&&Math.abs(after.y-before.y)<=8,JSON.stringify({width,before,after}));
        await dialog.locator('footer [data-close]').click();
      }
    } finally { await page.setViewportSize({width:1440,height:900}); }
  },page);
  await check('Reloading a pending review restores exactly one dialog and one job',async()=>{
    const data=await call('project.status',{project_id:id});const primary=data.checkouts.find(c=>c.role==='primary'&&c.absolute_path===fixture.primary);
    let release;const held=new Promise(resolve=>{release=resolve;});
    const holdEvents=async route=>{
      const filters = route.request().postDataJSON().filters;
      if (filters.some(filter => filter.filter_id === 'project-removal-review')) await held;
      await route.continue().catch(()=>{});
    };
    await page.route('**/api/v3/event.wait',holdEvents);
    try {
      await page.goto(`${route}?checkout=${primary.worktree_id}`);const explorer=page.locator(`[data-project-explorer][data-pe-checkout="${primary.worktree_id}"]`);await explorer.waitFor();await explorer.locator(`[data-pe-copy="${primary.worktree_id}"].selected`).waitFor();await explorer.locator('[data-pe-inspector][aria-busy="false"]').waitFor();await explorer.locator('[data-pe-remove]').waitFor();await page.waitForFunction(() => !document.querySelector('[data-pe-remove]')?.disabled);
      const requested=page.waitForResponse(response=>response.url().endsWith('/api/v3/project.checkout.remove.plan'));
      await explorer.locator('[data-pe-remove]').click();const queued=await (await requested).json();assert.equal(queued.ok,true);
      await page.waitForFunction(jobId=>Object.keys(sessionStorage).some(key=>key.startsWith('dc2-project-review:')&&JSON.parse(sessionStorage.getItem(key)).job_id===jobId),queued.data.job.job_id);
      await page.reload();await page.locator('.pe-removal-dialog[open]').waitFor();
      assert.equal(await page.locator('.pe-removal-dialog').count(),1);release();
      await page.locator('.pe-removal-dialog[data-removal-result]').waitFor();
      assert.equal(await page.locator('.pe-removal-dialog [data-start]:enabled').count(),0);
      await page.locator('.pe-removal-dialog footer [data-close]').click();
      await page.locator('[data-pe-remove]').click();await page.locator('.pe-removal-dialog[data-removal-result]').waitFor();
      assert.equal(await page.locator('.pe-removal-dialog').count(),1);
      await page.locator('.pe-removal-dialog footer [data-close]').click();
    } finally {release();await page.unroute('**/api/v3/event.wait',holdEvents);}
  },page);
  if (fixture.native) {
    // Keep each real removal in its own session. An unfinished dialog must
    // stay in that case's evidence without intercepting later interactions.
    async function checkRemoval(name, identity, worktreeId, run) {
      const context=await browser.newContext({viewport:{width:1487,height:1058}});
      try {
        await context.addCookies([cookieFor(identity)]);
        const p=await context.newPage();
        p.setDefaultTimeout(30000);
        await check(name,async()=>{
          await p.goto(`${route}?checkout=${worktreeId}`);
          const review=p.waitForResponse(r=>r.url().endsWith('/api/v3/project.checkout.remove.plan'));
          await p.locator(`[data-project-explorer][data-pe-checkout="${worktreeId}"] [data-pe-remove]`).click();
          const reply=await(await review).json();
          assert.equal(reply.ok,true);
          await run(p,reply.data.job.job_id);
        },p);
      } finally {await context.close();}
    }
    await checkRemoval('Operator removes a remotely preserved temporary checkout and its exclusive build through Console',
      'operator@example.test',fixture.safe_worktree_id,async (p,reviewId)=>{
        const dialog=p.locator('.pe-removal-dialog[data-removal-result=ready]');
        await dialog.waitFor();
        const {exclusive,shared}=fixture.cleanup_outputs;
        const {plan}=await call('project.checkout.remove.plan.status',{project_id:id,job_id:reviewId},'operator@example.test');
        const target=plan.targets.find(t=>t.worktree_id===fixture.safe_worktree_id);
        assert.equal(target.artifacts.find(a=>a.artifact_id===exclusive.id).disposition,'remove');
        assert.equal(target.artifacts.find(a=>a.artifact_id===shared.id).disposition,'retain');
        assert.equal(target.retained_external_artifacts,1);
        assert.equal(target.retained_external_bytes,shared.bytes);
        assert.ok(target.estimated_reclaimable_bytes>=exclusive.bytes);
        assert.equal(plan.estimated_reclaimable_bytes,target.estimated_reclaimable_bytes);
        const size=bytes=>{
          assert.ok(Number.isSafeInteger(bytes) && bytes>=0);
          const units=['B','KiB','MiB','GiB','TiB'];
          let i=0;
          while(bytes>=1024 && i<units.length-1){bytes/=1024;i++;}
          return `${bytes.toLocaleString('en-US',{maximumFractionDigits:i?1:0})} ${units[i]}`;
        };
        const text=await dialog.innerText();
        assert.ok(text.includes(plan.effect) && text.includes(exclusive.id));
        assert.ok(text.includes(`Separate build outputs will remain: 1 (${size(shared.bytes)})`));
        assert.ok(text.includes(`Estimated space to reclaim: ${size(plan.estimated_reclaimable_bytes)}`));
        const started=p.waitForResponse(r=>r.url().endsWith('/api/v3/project.checkout.remove.start'));
        await p.locator('.pe-removal-dialog [data-start]').click();const reply=await(await started).json();assert.equal(reply.ok,true);
        await p.locator('[data-pe-job]').filter({hasText:'Removal verified'}).waitFor();
        await assert.rejects(fs.stat(fixture.safe),{code:'ENOENT'});
        const result=await call('project.checkout.remove.job',{project_id:id,job_id:reply.data.job.job_id},'operator@example.test');
        assert.equal(result.targets.find(t=>t.worktree_id===fixture.safe_worktree_id).fully_removed,true);
        assert.equal(result.plan_id,plan.plan_id);
        const receipts=result.job.receipts.filter(r=>r.artifact_id===exclusive.id);
        assert.equal(receipts.length,1);
        assert.equal(receipts[0].status,'removed');
        assert.ok(!result.job.receipts.some(r=>r.artifact_id===shared.id));
        assert.ok((await p.locator('[data-pe-job]').innerText()).includes(size(result.job.reclaimed_bytes)));
        await assert.rejects(fs.stat(exclusive.path),{code:'ENOENT'});
        assert.deepEqual(JSON.parse(await fs.readFile(path.join(shared.path,'check-report.json'),'utf8')),{output:'shared'});
        const row=await call('project.checkout.get',{project_id:id,worktree_id:fixture.safe_worktree_id},'operator@example.test');
        assert.equal(row.source_bytes,0);
        assert.equal(row.build_bytes,shared.bytes);
        assert.equal(row.local_bytes,shared.bytes);
        assert.deepEqual(row.artifact_ids,[shared.id]);
        assert.ok(await fs.stat(fixture.primary));
      });
    await checkRemoval('Dirty local data requires the explicit administrator approval shown in Console',
      'owner@example.test',fixture.dirty_worktree_id,async page=>{
      const dialog=page.locator('.pe-removal-dialog[data-removal-result=review]');await dialog.waitFor();
      assert.match(await dialog.innerText(),/Local data may be lost/);
      await page.locator('.pe-removal-dialog footer [data-close]').click();assert.ok(await fs.stat(fixture.dirty));
      await page.locator('[data-pe-remove]').click();await dialog.waitFor();
      const approved=page.waitForResponse(r=>r.url().endsWith('/api/v3/project.checkout.remove.approve'));
      const started=page.waitForResponse(r=>r.url().endsWith('/api/v3/project.checkout.remove.start'));
      await page.getByRole('button',{name:'Discard the listed data and remove',exact:true}).click();
      const approval=await(await approved).json(),job=await(await started).json();assert.equal(approval.ok,true);assert.equal(job.ok,true);
      await page.locator('[data-pe-job]').filter({hasText:'Removal verified'}).waitFor({timeout:30000});
      await assert.rejects(fs.stat(fixture.dirty),{code:'ENOENT'});
      const result=await call('project.checkout.remove.job',{project_id:id,job_id:job.data.job.job_id});
      assert.equal(result.targets.find(t=>t.worktree_id===fixture.dirty_worktree_id).fully_removed,true);
      assert.match(await fs.readFile(path.join(fixture.primary,'unsaved-notes.txt'),'utf8'),/must survive/);
    });
  }
  for (const theme of ['light','dark']) for(const width of [390,760,927,1050,1440,1487]) await check(`Project explorer ${theme} ${width}: visible tree and no horizontal page overflow`,async()=>{
    await page.setViewportSize({width,height:width===1487?1058:900});await page.emulateMedia({colorScheme:theme});
    await page.goto(`${route}?view=copies`);await branch().waitFor();await branch().click();
    await page.evaluate(theme=>{document.documentElement.dataset.theme=theme;localStorage.setItem('dc2-theme',theme);},theme);
    assert.ok(await page.locator('.pe-remote').isVisible());assert.ok(await page.locator('.pe-local').isVisible());
    if (width === 927) {
      const toggle = page.locator('[data-project-directory-toggle]');
      await toggle.click();
      await page.locator('[data-project-view="sketches"]').waitFor({state:'visible'});
      const splitWords = await page.locator('#project-directory').evaluate(directory => {
        const words = [];
        const walker = document.createTreeWalker(directory,NodeFilter.SHOW_TEXT);
        while (walker.nextNode()) {
          for (const match of walker.currentNode.textContent.matchAll(/\S+/g)) {
            const range = document.createRange();
            range.setStart(walker.currentNode,match.index);
            range.setEnd(walker.currentNode,match.index + match[0].length);
            if (range.getClientRects().length > 1) words.push(match[0]);
          }
        }
        return words;
      });
      assert.deepEqual(splitWords,[],'the compact project directory must keep each word intact');
      await toggle.click();
    }
    const size=await page.evaluate(()=>({width:innerWidth,scroll:document.documentElement.scrollWidth}));assert.ok(size.scroll<=size.width+1,JSON.stringify(size));
    await page.screenshot({path:path.join(out,`explorer-${theme}-${width}.png`),fullPage:true,mask:[page.locator('#who-email')]});
  },page);
  await check('Returning to a bare Copies bookmark retires the previous selection before loading',async()=>{
    await page.goto(route + '?view=copies');
    await assertProjectRoute(page,{project:id},'copies',{branch:null,checkout:null});
    await branch().click();
    const selected = await branch().getAttribute('data-pe-branch');
    await assertProjectRoute(page,{project:id},'copies',{branch:selected});
    await page.locator('[data-pe-refresh]:enabled').waitFor();
    const previous = await branch().elementHandle();
    const operation = '**/api/v3/project.status';
    let resume, notifyStarted;
    const hold = new Promise(resolve => { resume = resolve; });
    const started = new Promise(resolve => { notifyStarted = resolve; });
    const inFlight = [];
    const pauseStatus = route => {
      notifyStarted();
      const reading = hold.then(() => route.continue()).catch(error => {
        if (!/already handled|Request.*aborted/i.test(error.message)) throw error;
      });
      inFlight.push(reading);
      return reading;
    };
    await page.route(operation, pauseStatus);
    try {
      const reading = page.waitForRequest(request => request.url().endsWith('/project.status') && request.postDataJSON().project_id === id);
      await page.evaluate(hash => { location.hash = hash; },new URL(route).hash);
      await reading;
      await started;
      assert.ok(await previous.evaluate(node => !node.isConnected || Boolean(node.closest('[inert]'))), 'previous branch still accepts input while the bookmark loads');
    } finally {
      resume();
      await Promise.all(inFlight);
      await page.unroute(operation, pauseStatus);
      await previous.dispose();
    }
    await assertProjectRoute(page,{project:id},'copies',{branch:null,checkout:null});
    await branch().waitFor();
  },page);
  await check('Keyboard tree navigation keeps selection accessible',async()=>{
    await page.setViewportSize({width:1440,height:1024});
    await assertProjectRoute(page,{project:id},'copies',{branch:null,checkout:null});
    for(const selector of ['.pe-remote','.pe-local']) {
      const tree = page.locator(`${selector} [role=tree]`);
      const nodes = tree.getByRole('treeitem');
      const count = await nodes.count();
      assert.ok(count > 1, `expected navigable rows in ${selector}`);
      await nodes.first().focus();
      for(const [key, index] of [['ArrowDown',1],['End',count-1],['Home',0]]) {
        const expected = await nodes.nth(index).getAttribute('data-node');
        await page.keyboard.press(key);
        const bounds = await page.evaluate(selector => {
          const tree = document.querySelector(selector + ' [role=tree]');
          const node = document.activeElement;
          return tree?.contains(node) ? { focused:node.dataset.node, row:node.getBoundingClientRect().toJSON(), pane:tree.getBoundingClientRect().toJSON() } : null;
        },selector);
        assert.equal(bounds?.focused,expected,`${key} should focus ${expected}`);
        assert.ok(bounds.row.top>=bounds.pane.top-1&&bounds.row.bottom<=bounds.pane.bottom+1,JSON.stringify({selector,key,...bounds}));
      }
    }
  },page);
  await check('Phone editing reaches Save and Cancel without losing the entered metadata',async()=>{
    await page.setViewportSize({width:390,height:664});await page.goto(route);await assertProjectRoute(page,{project:id},'copies',{branch:null,checkout:null});await branch().click();
    await page.locator('[data-pe-inspector][aria-busy="false"]').waitFor();
    await page.locator('[data-pe-edit]').click();
    const owner=page.locator('[data-pe-editor] [name=owner]');await owner.fill('Phone editor verification');
    const save=page.locator('[data-pe-editor] [type=submit]');await save.focus();await save.click({trial:true});await save.click();
    await page.locator('[data-pe-editor]').waitFor({state:'detached'});
    await page.locator('[data-pe-inspector]').getByText('Phone editor verification',{exact:true}).waitFor();
    await page.locator('[data-pe-edit]').click();
    await owner.fill('Discard this phone draft');
    const cancel=page.locator('[data-pe-cancel-edit]');await cancel.focus();await cancel.click({trial:true});await cancel.click();
    await page.locator('[data-pe-editor]').waitFor({state:'detached'});
    await page.locator('[data-pe-inspector]').getByText('Phone editor verification',{exact:true}).waitFor();
    assert.equal(await page.locator('[data-pe-inspector]').getByText('Discard this phone draft',{exact:true}).count(),0);
  },page);
  await verifyAgentProfiles({page, base, call, check, fixture, temporary});
  await verifyProjectFormals({page,base,call,check,cookieFor,out,root,temporary,id});
}

async function verifyProjectFormals({page,base,call,check,cookieFor,out,root,temporary,id}) {
  const suites = [
    { name:'settings',binary:process.env.AGENT_SETTINGS_FORMAL_BINARY,build:agentSettingsFormalConfig },
    { name:'explorer',binary:process.env.PROJECT_EXPLORER_FORMAL_BINARY,build:explorerFormalConfig,projectId:id },
    { name:'navigation',binary:process.env.PROJECT_SHELL_FORMAL_BINARY,build:projectNavigationFormalConfig,projectId:atlas.project,repositoryId:atlas.repository },
  ];
  for (const suite of suites.filter(entry=>entry.binary && (!process.env.CONSOLE_VERIFY_AGENT_SETTINGS_ONLY || entry.name==='settings'))) await check(`Project ${suite.name} fresh formal light and dark coverage`,async()=>{
    const binary=suite.binary;const pw=process.env.CONSOLE_VERIFY_PLAYWRIGHT||'/opt/holyskills-validation-runtime';
    const status=await call('project.status',{project_id:id});const branchId=status.branches.find(b=>b.branch_name==='feature/sample-list-sort').branch_id;
    const index=await page.request.get(base);assert.equal(index.status(),200);
    assert.ok((await index.body()).equals(await fs.readFile(path.join(root,'console/index.html'))));
    const sourceBinding={expected:index.headers().etag,responseHeader:'etag',metaName:null};
    assert.ok(sourceBinding.expected,'Served Console must expose its source identity');
    const failures=[];
    for(const theme of ['light','dark']) {
      const config=suite.build({root,base,projectId:suite.projectId,repositoryId:suite.repositoryId,branchId,theme,playwrightModuleDir:path.join(pw,'node_modules'),cookie:`dc2_session=${cookieFor('owner@example.test').value}`,sourceBinding});
      const files=config.targets[0].reviewInputs.map(input=>input.path);
      const css=await fs.readFile(path.join(root,'console/project-explorer.css'),'utf8');
      for(const match of css.matchAll(/url\('\/(icons\/tabler\/[^']+)'\)/g))files.push(`console/${match[1]}`);
      const observed=[];
      for(const file of new Set(files)) {
        if(!(await fs.stat(path.join(root,file))).isFile())continue;
        const response=await page.request.get(new URL(file.slice('console/'.length),base).href),bytes=await response.body();
        assert.equal(response.status(),200,file);assert.ok(bytes.equals(await fs.readFile(path.join(root,file))),file);
        observed.push({path:file,sha256:createHash('sha256').update(bytes).digest('hex')});
      }
      await fs.writeFile(path.join(out,`served-ui-inputs-${suite.name}-${theme}.json`),JSON.stringify({sourceBinding,files:observed},null,2));
      const configFile=path.join(temporary,`projects-formal-${suite.name}-${theme}.json`);await fs.writeFile(configFile,JSON.stringify(config),{mode:0o600});
      const dir=path.join(out,suite.name==='explorer'?`formal-${theme}`:`formal-${suite.name}-${theme}`);await fs.mkdir(dir,{recursive:true});
      let result;try{result=await execute(binary,['formal-ui','verify','--config',configFile,'--json-out',path.join(dir,'report.json'),'--markdown-out',path.join(dir,'report.md'),'--screenshot-dir',path.join(dir,'screenshots')],{cwd:root,maxBuffer:1024*1024});}catch(error){await fs.writeFile(path.join(dir,'receipt.json'),error.stdout||'');await fs.writeFile(path.join(dir,'failure.log'),error.stderr||error.message);failures.push(theme);continue;}
      await fs.writeFile(path.join(dir,'receipt.json'),result.stdout);const receipt=JSON.parse(result.stdout);if(receipt.formal?.result!=='passed')failures.push(theme);
    }
    assert.deepEqual(failures,[],`Formal verification did not pass for: ${failures.join(', ')}`);
  },page);
}
