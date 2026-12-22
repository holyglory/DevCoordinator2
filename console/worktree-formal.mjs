// Source-bound, isolated Console acceptance for the worktree menu. Each
// target uses ordinary authenticated reads through the real edge and client.
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const execute = promisify(execFile);
const root = fileURLToPath(new URL('../', import.meta.url)).replace(/\/$/, '');
const reviewInputs = [
  ...['index.html','bootstrap.mjs','app.js','workspace.js','navigation.js','project-shell.js','tests.js',
    'performance.js','usage-loading.js','i18n.mjs','theme.js','locales/manifest.json',
    ...['common','shell','projects','tests','performance','usage','deployments'].map(f=>'locales/en/'+f+'.json')].map(file => ({path:'console/'+file,kind:'ui-code'})),
  ...['app','workspace','project-explorer','tests','performance','i18n'].map(name=>({path:'console/'+name+'.css',kind:'style'})),
  {path:'console/design-system.css',kind:'tokens'},
  {path:'console/icons/tabler',kind:'asset'},
  {path:'console/fonts/InterVariable.woff2',kind:'asset'},
];
const menu = '[data-worktree-menu]:popover-open';
const input = '[data-worktree-search]';
const trigger = '[data-worktree-trigger]';
const open = {action:'click',selector:trigger};
const targets = [
  ['tests','.tests-workspace','.test-preview-provenance','Run and inspect tests on the selected checkout'],
  ['deployments','.deployments-dashboard','.deployment-record','Inspect deployments owned by the selected checkout'],
  ['usage','.usage-dashboard','[data-worktree-unavailable]','Check measurement availability for this worktree'],
  ['performance','main','[data-worktree-unavailable]','Check the scope of reported performance'],
];

export function worktreeConfig({base,repository,theme,playwrightModuleDir,cookie,sourceBinding}) {
  const viewports = [390,760,1280,1487].map(width=>({
    name:'w'+width,width,height:width===390?844:width===1487?1058:900,colorScheme:theme,
  }));
  const requiredCoverage = [], fixtureDataShapes = [];
  const pages = targets.map(([view,content,ready,journey])=>{
    const url = base+'#/projects/project-repo-one?'+new URLSearchParams({view,repository,tree:'w1'});
    const name = 'project-worktree-'+view+'-'+theme;
    const geometry = (selector,heading,identifier) => [
      {id:'width',kind:'primary-content-width',selector,minWidth:280},
      {id:'heading',kind:'readable-heading',selector:heading},
      {id:'selected',kind:'readable-canonical-identifier',selector:identifier},
      {id:'wrap',kind:'no-character-wrapping',selector:identifier},
      {id:'visible',kind:'initial-viewport-placement',selector},
      {id:'fits',kind:'clipping',selector:identifier},
      {id:'page',kind:'document-horizontal-overflow',selector:'html'},
    ];
    const expanded = (state,actions,selector,layoutEffect) => ({
      name:state,actions,waitFor:{selector,renderFrames:2,timeoutMs:10000},
      primaryJourney:'select',priorityOverrideReason:'The user opened the checkout selector to change the scope.',
      continuation:{kind:'in-page',anchor:input,focusWithin:menu,maxScrollDelta:8},
      regions:[{name:'Repository and worktree choices',selector:menu,role:'primary-content',journey:'select'}],
      geometryAssertions:geometry(menu,'[data-worktree-repository="'+repository+'"] strong','[data-worktree-caption]'),
      layoutEffect,
    });
    const details={action:'click',selector:'.test-detail summary'};
    const selected = '[data-pick-worktree="w1"][aria-current="true"]';
    const states = [expanded('choose',view==='tests'?[details,open]:[open],selected,
      'The first source is expanded with its primary and linked checkouts. The second source is collapsed.')];
    if (view === 'tests') {
      states.push(expanded('find',[open,{action:'fill',selector:input,value:'export'}],
        '[data-worktree-group]:has([data-pick-worktree="w3"]):not(:has([data-pick-worktree="w1"]))',
        'Filtered results keep only the matching branch under the expanded source.'));
      states.push(expanded('no-match',[open,{action:'fill',selector:input,value:'missing-checkout'}],
        '[data-worktree-group] [data-no-worktrees]', 'A zero-result search leaves the group and scope controls operable.'));
      states.push(expanded('expand-second',[open,{action:'click',selector:'[data-worktree-repository="r-atlas-web"]'}],
        '[data-pick-worktree="w4"]','Both registered sources are expanded with separate checkout choices.'));
    }
    for (const {name:state,waitFor,layoutEffect} of [{name:'base'},...states]) {
      for (const viewport of viewports) requiredCoverage.push({target:name,state,viewport:viewport.name,width:viewport.width});
      fixtureDataShapes.push({id:name+'-'+state,revision:'worktree-menu-v1',target:name,route:new URL(base).pathname,state,
        conditionalDom:[trigger,ready,...(waitFor?[menu,waitFor.selector]:[])],
        layoutEffect:layoutEffect || journey+' with a registered primary checkout selected.'});
    }
    return {
      name,url,theme,sourceBinding,reviewInputs,
      journeys:[{id:view,name:journey,frequencyPercent:75,risk:'normal',rationale:'Inspect only the selected worktree.'},
        {id:'select',name:'Choose a worktree',frequencyPercent:25,risk:'normal',rationale:'Change the worktree without leaving this feature.'}],
      primaryJourney:view,regions:[{name:'Selected checkout results',selector:content,role:'primary-content',journey:view},
        {name:'Selected repository and checkout',selector:trigger,role:'supporting'}],
      screenshotMasks:[{selector:'#who-email',reason:'The account identity is private.'}],
      waitFor:{selector:ready,renderFrames:2,timeoutMs:10000},
      geometryAssertions:geometry(content,'main h1','[data-worktree-caption]'),
      states:states.map(({layoutEffect,...state})=>state),
    };
  });
  return {repoRoot:root,playwrightModuleDir,cookies:[cookie],targets:pages,viewports,requiredCoverage,
    fixtureDataShapes,maxPageCount:requiredCoverage.length};
}

// Serve and compare actual UI bytes before starting a fresh formal plan.
export async function verifyWorktreeFormals({base,repository,cookie,temporary,out,binary,request}) {
  const index = await request.get(base);
  assert.equal(index.status(),200);
  assert.ok((await index.body()).equals(await fs.readFile(path.join(root,'console/index.html'))));
  const sourceBinding = {expected:index.headers().etag,responseHeader:'etag',metaName:null};
  assert.ok(sourceBinding.expected);
  const served = [];
  for (const {path:file} of reviewInputs) {
    const local = path.join(root,file);
    const files = (await fs.stat(local)).isDirectory() ? (await fs.readdir(local)).filter(f=>!f.endsWith('.md')).map(f=>file+'/'+f) : [file];
    for (const relative of files) {
      const response = await request.get(new URL(relative.slice('console/'.length),base).href);
      assert.equal(response.status(),200,relative);
      const bytes = await response.body();
      assert.ok(bytes.equals(await fs.readFile(path.join(root,relative))),relative);
      served.push({path:relative,sha256:createHash('sha256').update(bytes).digest('hex')});
    }
  }
  await fs.writeFile(path.join(out,'served-ui-inputs.json'),JSON.stringify({sourceBinding,served},null,2),{flag:'wx'});
  const results=[];
  for (const theme of ['light','dark']) {
    const config = worktreeConfig({base,repository,theme,cookie,sourceBinding,
      playwrightModuleDir:path.join(process.env.CONSOLE_VERIFY_PLAYWRIGHT,'node_modules')});
    const configFile=path.join(temporary,theme+'.json');
    await fs.writeFile(configFile,JSON.stringify(config),{flag:'wx',mode:0o600});
    const dir=path.join(out,'formal-'+theme);
    await fs.mkdir(dir,{mode:0o700});
    try {
      const result=await execute(binary,['formal-ui','verify','--config',configFile,
        '--json-out',path.join(dir,'report.json'),'--markdown-out',path.join(dir,'report.md'),
        '--screenshot-dir',path.join(dir,'screenshots')],{cwd:root,maxBuffer:2**20});
      await fs.writeFile(path.join(dir,'receipt.json'),result.stdout);
      results.push(JSON.parse(result.stdout).formal?.result);
    } catch (error) {
      await fs.writeFile(path.join(dir,'receipt.json'),error.stdout||'');
      await fs.writeFile(path.join(dir,'failure.log'),error.stderr||error.message);
      results.push('error');
    } finally {
      await fs.unlink(configFile);
    }
  }
  assert.deepEqual(results,['passed','passed']);
}
