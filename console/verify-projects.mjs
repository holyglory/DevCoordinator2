// Extends the existing real edge/ControlPlane/PostgreSQL browser harness.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { createHash } from 'node:crypto';
import { explorerFormalConfig, projectNavigationFormalConfig } from './project-explorer-formal.mjs';
import { hasFreshGithubObservation, retainedPrimary } from './verify-live-projects.mjs';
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

export async function verifyProjects({page,browser,base,call,request,check,cookieFor,out,root,temporary}) {
  page.setDefaultTimeout(8000);
  const fixture=await call('fixture.projects.context');
  const id=fixture.project_id, route=`${base}#/projects/${encodeURIComponent(id)}`;
  await verifyProjectNavigation({page,browser,base,cookieFor,check});
  const branch=()=>page.locator('[data-pe-branch]').filter({hasText:'codex/clock-divider-drag'});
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
  await check('Explorer renders real branches and copy relationships',async()=>{
    await page.goto(route); await branch().waitFor();
    await branch().click();
    assert.match(await page.locator('[data-project-title]').innerText(),/HDL Ripper/);
    assert.equal(await page.locator('.pe-tree-panel').count(),2);
    assert.ok(await page.locator('.pe-copy.linked').count()>=1);
    assert.match(await page.locator('[data-pe-inspector]').innerText(),/Dragging preserves connections/);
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
    assert.match(await page.locator('[data-project-title]').innerText(),/HDL Ripper/);
    await assertProjectRoute(page,{project:id},'plan',{repository:fixture.repository_id});
    await page.locator('#nav-toggle').click();
    await page.locator('#nav a[data-view=health]').click();
    await page.locator('#nav-toggle').click();
    await page.locator('#nav a[data-view=projects]').click();
    await page.locator('main [data-choose-project]').filter({hasText:'HDL Ripper'}).click();
    await selectFeature(page,'copies');
    await branch().waitFor();await branch().click();
    assert.match(await page.locator('[data-project-title]').innerText(),/HDL Ripper/);
  },page);
  await check('Branch metadata editing persists and reloads',async()=>{
    await page.locator('[data-pe-edit]').click();
    await page.locator('[data-pe-editor] [name=intent]').fill('Keep every clock-divider connection while dragging');
    await page.locator('[data-pe-editor] [name=owner]').fill('Explorer operator');
    await page.locator('[data-pe-editor] [type=submit]').click();
    await page.locator('[data-pe-editor]').waitFor({state:'detached'});
    const result=await call('project.status',{project_id:id});
    const row=result.branches.find(b=>b.branch_name==='codex/clock-divider-drag');
    assert.equal(row.intent,'Keep every clock-divider connection while dragging');
    assert.equal(row.owner,'Explorer operator');
    await page.reload(); await branch().waitFor();await branch().click();
    await page.getByText('Keep every clock-divider connection while dragging',{exact:true}).waitFor();
  },page);
  await check('Concurrent edits cannot silently overwrite intent',async()=>{
    const data=await call('project.status',{project_id:id});const b=data.branches.find(b=>b.branch_name==='codex/clock-divider-drag');
    await call('project.branch.update',{project_id:id,branch_id:b.branch_id,expected_revision:b.revision,next_action:'Review the drag interaction'});
    const denied=await request('project.branch.update',{project_id:id,branch_id:b.branch_id,expected_revision:b.revision,intent:'Stale draft'},'owner@example.test');
    assert.equal(denied.ok,false);assert.match(denied.error.code,/conflict/);
  });
  await check('Selecting a branch loads its complete stored description',async()=>{
    const data=await call('project.status',{project_id:id});const row=data.branches.find(b=>b.branch_name==='codex/clock-divider-drag');
    const full='Preserve every attached connection and label while the clock divider moves. '.repeat(18)+' Complete intent ends here.';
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
    assert.match(await page.locator('.pe-commits').innerText(),/Preserve connections while dragging/);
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
      await route.fulfill({response,json:body});
    };
    page.on('request',observe);
    await page.route('**/api/v3/project.refresh',identify);
    await page.route(operation,pause);
    try {
      const waiting=page.waitForResponse(async response=>response.url().endsWith('/project.job.status') &&
        response.request().postDataJSON().job_id===jobId && (await response.json()).data.refresh_progress?.phase==='retry',{timeout:30000});
      await refresh.click();
      await waiting;
      await branch().locator('.pe-node-sha').filter({hasText:head}).waitFor();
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
      release();
      await page.locator('[data-pe-refresh]:enabled').waitFor({timeout:30000});
      await page.unroute(operation,pause);
      await page.unroute('**/api/v3/project.refresh',identify);
      page.off('request',observe);
    }
    await page.locator('.pe-commit').filter({hasText:'Continue the selected branch'}).waitFor({timeout:30000});
  },page);
  await check('A background refresh preserves the active branch and path search',async()=>{
    await page.locator('[data-pe-search] input').fill('clock-divider');await page.locator('[data-pe-search] button').click();
    await branch().waitFor();
    await page.locator('[data-pe-refresh]:not([disabled])').waitFor();await page.locator('[data-pe-refresh]').click();
    await page.locator('[data-pe-refresh]:not([disabled])').waitFor({timeout:30000});
    assert.ok((await page.locator('[data-pe-branch]').allTextContents()).every(text=>text.includes('clock-divider')));
    await page.locator('[data-pe-search] input').fill('');await page.locator('[data-pe-search] button').click();
    await page.locator('[data-pe-branch]').filter({hasText:'waveform-export'}).waitFor();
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
        const facts=await page.locator('.pe-storage-table').evaluate(table=>{
          const caption=table.querySelector('caption'),style=getComputedStyle(caption);
          return {captionHeight:caption.getBoundingClientRect().height,lineHeight:parseFloat(style.lineHeight)||parseFloat(style.fontSize)*1.5,rows:[...table.querySelectorAll('tbody tr')].map(row=>row.innerText)};
        });
        assert.ok(facts.captionHeight<=facts.lineHeight*2+1&&facts.rows.length>0&&facts.rows.every(row=>/Source\s*(?:[\d.,]+\s*[KMGT]?i?B|Not measured)/.test(row)&&/Builds\s*(?:[\d.,]+\s*[KMGT]?i?B|Not measured)/.test(row)),JSON.stringify({theme,...facts}));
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
    const b=data.branches.find(b=>b.branch_name==='codex/clock-divider-drag');
    const result=await call('project.branch.update',{project_id:id,branch_id:b.branch_id,expected_revision:b.revision,owner:'Operator'},'operator@example.test');
    assert.equal(result.owner,'Operator');
    const context=await browser.newContext({viewport:{width:1440,height:1024}});
    try {await context.addCookies([cookieFor('operator@example.test')]);const p=await context.newPage();await p.goto(route);await p.locator('[data-pe-branch]').first().waitFor();await p.locator('[data-pe-branch]').filter({hasText:'codex/clock-divider-drag'}).click();assert.equal(await p.locator('[data-pe-edit]').isVisible(),true);assert.equal(await p.locator('[data-pe-copy-path]').count(),0);}finally{await context.close();}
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
          await p.locator(`[data-project-explorer][data-pe-checkout="${worktreeId}"] [data-pe-remove]`).click();
          await run(p);
        },p);
      } finally {await context.close();}
    }
    await checkRemoval('Operator removes a remotely preserved temporary checkout through Console',
      'operator@example.test',fixture.safe_worktree_id,async p=>{
        await p.locator('.pe-removal-dialog[data-removal-result=ready]').waitFor();
        const started=p.waitForResponse(r=>r.url().endsWith('/api/v3/project.checkout.remove.start'));
        await p.locator('.pe-removal-dialog [data-start]').click();const reply=await(await started).json();assert.equal(reply.ok,true);
        await p.locator('[data-pe-job]').filter({hasText:'Removal verified'}).waitFor();
        await assert.rejects(fs.stat(fixture.safe),{code:'ENOENT'});
        const result=await call('project.checkout.remove.job',{project_id:id,job_id:reply.data.job.job_id},'operator@example.test');
        assert.equal(result.targets.find(t=>t.worktree_id===fixture.safe_worktree_id).fully_removed,true);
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
        const bounds = await tree.evaluate(tree => {
          const node = document.activeElement;
          return tree.contains(node) ? { focused:node.dataset.node, row:node.getBoundingClientRect().toJSON(), pane:tree.getBoundingClientRect().toJSON() } : null;
        });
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
  const suites = [
    { name:'explorer',binary:process.env.PROJECT_EXPLORER_FORMAL_BINARY,build:explorerFormalConfig,projectId:id },
    { name:'navigation',binary:process.env.PROJECT_SHELL_FORMAL_BINARY,build:projectNavigationFormalConfig,projectId:atlas.project,repositoryId:atlas.repository },
  ];
  for (const suite of suites.filter(entry=>entry.binary)) await check(`Project ${suite.name} fresh formal light and dark coverage`,async()=>{
    const binary=suite.binary;const pw=process.env.CONSOLE_VERIFY_PLAYWRIGHT||'/opt/holyskills-validation-runtime';
    const status=await call('project.status',{project_id:id});const branchId=status.branches.find(b=>b.branch_name==='codex/clock-divider-drag').branch_id;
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
      const dir=path.join(out,suite.name==='explorer'?`formal-${theme}`:`formal-navigation-${theme}`);await fs.mkdir(dir,{recursive:true});
      let result;try{result=await execute(binary,['formal-ui','verify','--config',configFile,'--json-out',path.join(dir,'report.json'),'--markdown-out',path.join(dir,'report.md'),'--screenshot-dir',path.join(dir,'screenshots')],{cwd:root,maxBuffer:1024*1024});}catch(error){await fs.writeFile(path.join(dir,'receipt.json'),error.stdout||'');await fs.writeFile(path.join(dir,'failure.log'),error.stderr||error.message);failures.push(theme);continue;}
      await fs.writeFile(path.join(dir,'receipt.json'),result.stdout);const receipt=JSON.parse(result.stdout);if(receipt.formal?.result!=='passed')failures.push(theme);
    }
    assert.deepEqual(failures,[],`Formal verification did not pass for: ${failures.join(', ')}`);
  },page);
}
