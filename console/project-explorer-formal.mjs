// Source-owned contract for the complete explorer's browser verification.
// Auth cookies are supplied only in memory by the isolated acceptance harness.
export function explorerFormalConfig({root,base,projectId,branchId,theme,playwrightModuleDir,cookie,sourceBinding}) {
  const views={copies:'.pe-trees',branches:'.pe-trees',overview:'.pe-overview',storage:'.pe-storage',history:'.pe-history'};
  const geometry=(primary,heading='[data-project-title]',identifier='.pe-branch.selected .pe-node-name')=>[
    {id:'content-width',kind:'primary-content-width',selector:primary,minWidth:290},
    {id:'heading',kind:'readable-heading',selector:heading},
    {id:'identity',kind:'readable-canonical-identifier',selector:identifier},
    {id:'word-wrap',kind:'no-character-wrapping',selector:heading},
    {id:'document-width',kind:'document-horizontal-overflow',selector:'html'},
    {id:'primary-visible',kind:'initial-viewport-placement',selector:primary},
    {id:'primary-clipping',kind:'clipping',selector:primary},
  ];
  const targets=Object.entries(views).map(([view,selector])=>({
    name:`project-${view}-${theme}`,url:`${base}#/projects/${encodeURIComponent(projectId)}?view=${view}&branch=${encodeURIComponent(branchId)}`,theme,authProfile:'administrator',sourceBinding,
    journeys:[{id:'explore',name:'Understand project branches, copies, lifecycle and space',frequencyPercent:85,risk:'normal',rationale:'Most visits inspect current project work.'},{id:'edit',name:'Edit branch intent and outcome',frequencyPercent:10,risk:'normal',rationale:'Operators maintain branch meaning.'},{id:'remove',name:'Review local removal and data loss',frequencyPercent:5,risk:'high',rationale:'Removal must describe exact effects before execution.'}],
    primaryJourney:'explore',regions:[{name:'Project content',selector,role:'primary-content',journey:'explore'},{name:'Project navigation',selector:'[data-project-title]',role:'supporting'}],
    reviewInputs:[{path:'console/project-explorer.js',kind:'ui-code'},{path:'console/project-explorer.css',kind:'style'},{path:'console/app.js',kind:'ui-code'},{path:'console/app.css',kind:'style'},{path:'console/bootstrap.mjs',kind:'ui-code'},{path:'console/workspace.js',kind:'ui-code'},{path:'console/navigation.js',kind:'ui-code'},{path:'console/project-shell.js',kind:'ui-code'},{path:'console/workspace.css',kind:'style'},{path:'console/index.html',kind:'ui-code'},{path:'console/design-system.css',kind:'tokens'},{path:'console/theme.js',kind:'ui-code'},{path:'console/i18n.mjs',kind:'ui-code'},{path:'console/i18n.css',kind:'style'},{path:'console/locales/en/projects.json',kind:'ui-code'},{path:'console/icons/tabler',kind:'asset'}],
    waitFor:{selector,renderFrames:2,timeoutMs:8000},
    geometryAssertions:geometry(selector,'[data-project-title]',view==='copies'||view==='branches'?'.pe-branch.selected .pe-node-name':'[data-project-title]'),
    screenshotMasks:[{selector:'#who-email',reason:'Signed-in account is private.'}],
    states:[],
  }));
  const copies=targets[0];
  copies.breakpointProfile={name:'explorer',breakpoints:[430,760,1050,1200,1800],height:1058,baseViewport:'desktop'};
  copies.states=[
    {name:'commits',actions:[{action:'check',selector:'[data-pe-show-commits]'}],waitFor:{selector:'.pe-commit',renderFrames:2,timeoutMs:10000},continuation:{kind:'in-page',anchor:'[data-pe-show-commits]',focusWithin:'[data-pe-toolbar]',maxScrollDelta:8}},
    {name:'edit',actions:[{action:'click',selector:'[data-pe-edit]'}],primaryJourney:'edit',priorityOverrideReason:'Operator opened the selected item editor.',regions:[{name:'Metadata editor',selector:'.pe-metadata-dialog',role:'primary-content',journey:'edit'}],waitFor:{selector:'[data-pe-editor] textarea:not([readonly])',renderFrames:2},geometryAssertions:geometry('.pe-metadata-dialog','[data-pe-editor] h2','[data-pe-editor] header > span'),continuation:{kind:'in-page',anchor:'[data-pe-editor] h2',focusWithin:'[data-pe-editor]',maxScrollDelta:8},cleanup:{actions:[{action:'click',selector:'[data-pe-cancel-edit]'}]}},
    {name:'remove',actions:[{action:'click',selector:'[data-pe-remove]'}],primaryJourney:'remove',priorityOverrideReason:'Operator opened removal review, including the exact plan or observed protection reason.',regions:[{name:'Removal review',selector:'.pe-removal-dialog',role:'primary-content',journey:'remove'}],waitFor:{selector:'.pe-removal-dialog[open][data-removal-result]',renderFrames:2},geometryAssertions:geometry('.pe-removal-dialog','#pe-removal-title','.pe-removal-targets > li > strong'),continuation:{kind:'in-page',anchor:'#pe-removal-title',focusWithin:'.pe-removal-dialog',maxScrollDelta:8},cleanup:{actions:[{action:'click',selector:'.pe-removal-dialog footer [data-close]'}]}}
  ];
  const viewports=[{name:'phone',device:'iPhone 13',colorScheme:theme},{name:'intermediate',width:900,height:1024,colorScheme:theme},{name:'desktop',width:1487,height:1058,colorScheme:theme},{name:'wide',width:1920,height:1080,colorScheme:theme}];
  const requiredCoverage=targets.flatMap(target=>['base',...target.states.map(s=>s.name)].flatMap(state=>viewports.map(viewport=>({target:target.name,state,viewport:viewport.name}))));
  const fixtureDataShapes=targets.flatMap(target=>['base',...target.states.map(s=>s.name)].map(state=>({id:`${target.name}-${state}`,revision:'project-explorer-v1',target:target.name,route:'/',state,conditionalDom:state==='edit'?['.pe-metadata-dialog']:state==='remove'?['.pe-removal-dialog']:state==='commits'?['.pe-commit']:[target.regions[0].selector],layoutEffect:'Real project API data includes two repositories, observed branches, dirty primary and linked feature checkout. Optional commit and exact removal/editor states use their actual handlers.'})));
  return {repoRoot:root,playwrightModuleDir,cookies:[cookie],authProfiles:[{name:'administrator',url:targets[0].url,actions:[{action:'focus',selector:'[data-pe-search] input'}],waitFor:{selector:'[data-pe-inspector]',renderFrames:2,timeoutMs:8000}}],targets,viewports,requiredCoverage,fixtureDataShapes,maxPageCount:128};
}

// The same selected Sketches state can be checked against a fixture project or
// a real project with an empty collection on the shared Console preview.
export function projectNavigationFormalConfig({root,base,projectId,repositoryId,theme,playwrightModuleDir,cookie,sourceBinding}) {
  const url = `${base}#/projects/${encodeURIComponent(projectId)}?${new URLSearchParams({view:'sketches',repository:repositoryId})}`;
  const name = `project-sketches-${theme}`;
  const viewports = [390,760,1050,1440,1487].map(width => ({
    name:`w${width}`,width,height:width===390?844:width===1487?1058:900,colorScheme:theme,
  }));
  const inputs = ['index.html','bootstrap.mjs','app.js','workspace.js','navigation.js','project-shell.js','sketches.js','i18n.mjs','locales/en/shell.json','locales/en/sketches.json'];
  const target = {
    name,url,theme,sourceBinding,
    journeys:[{id:'project-sketches',name:'Open Sketches for the selected project',frequencyPercent:100,risk:'normal',rationale:'The project identity and its Sketches collection must agree.'}],
    primaryJourney:'project-sketches',
    regions:[{name:'Sketches collection',selector:'.mockup-gallery',role:'primary-content',journey:'project-sketches'},
      {name:'Selected project',selector:'[data-project-title]',role:'supporting'}],
    reviewInputs:[...inputs.map(file => ({path:`console/${file}`,kind:'ui-code'})),
      ...['app.css','workspace.css','project-explorer.css','sketches.css','i18n.css'].map(file => ({path:`console/${file}`,kind:'style'})),
      {path:'console/design-system.css',kind:'tokens'},{path:'console/theme.js',kind:'ui-code'},{path:'console/icons/tabler',kind:'asset'}],
    screenshotMasks:[{selector:'#who-email',reason:'The account identity is private.'}],
    waitFor:{selector:'[data-collection] .notice',renderFrames:2,timeoutMs:10000},
    geometryAssertions:[{id:'project-title',kind:'readable-canonical-identifier',selector:'[data-project-title]'},
      {id:'heading',kind:'readable-heading',selector:'.mockup-gallery h1'},
      {id:'project-word-wrap',kind:'no-character-wrapping',selector:'[data-project-title]'},
      {id:'collection-arrives',kind:'initial-viewport-placement',selector:'.mockup-gallery'},
      {id:'gallery-width',kind:'primary-content-width',selector:'.mockup-gallery',minWidth:280},
      {id:'search-clipping',kind:'clipping',selector:'.mockup-search'},
      {id:'document-width',kind:'document-horizontal-overflow',selector:'html'}],
    states:[{name:'search-filters',actions:[{action:'click',selector:'[data-search] summary'}],
      waitFor:{selector:'.mockup-filters',renderFrames:2},
      continuation:{kind:'in-page',anchor:'.mockup-filters input',focusWithin:'.mockup-filters',maxScrollDelta:8}}],
  };
  const states=['base','search-filters'];
  return {repoRoot:root,playwrightModuleDir,...(cookie?{cookies:[cookie]}:{}),targets:[target],viewports,
    requiredCoverage:states.flatMap(state=>viewports.map(({name:viewport,width})=>({target:name,state,viewport,width}))),
    fixtureDataShapes:states.map(state=>({id:`${name}-${state}`,revision:'project-shell-v1',target:name,route:new URL(base).pathname,state,
      conditionalDom:['[data-project-view="sketches"][aria-current="page"]','[data-collection] .notice',...(state==='search-filters'?['.mockup-filters']:[])],
      layoutEffect:'One selected project and its genuinely empty Sketches collection exercise the selected navigation layout.'})),
    maxPageCount:states.length*viewports.length};
}

// The same isolated edge, real profile database and administrator session as
// the project journey. The CLI-backed runner first saves a supported pair.
export function agentSettingsFormalConfig({root,base,theme,playwrightModuleDir,cookie,sourceBinding}) {
  const name = `agent-settings-${theme}`;
  const viewports = [320,390,619,620,621,899,900,901,959,960,961,1050,1199,1200,1201,1440,1487].map(width => ({
    name:`w${width}`,width,height:width===1487?1058:width<620?844:930,colorScheme:theme,
  }));
  viewports.push({name:'approved',width:1440,height:1024,colorScheme:theme});
  const files = ['index.html','bootstrap.mjs','app.js','navigation.js','project-shell.js','workspace.js',
    'theme.js','i18n.mjs','i18n-core.mjs','locales/manifest.json','locales/en/common.json','locales/en/shell.json'];
  const matrix = '.agent-role-table';
  const ready = '.agent-settings-page:has(.agent-capability .agent-status.ok) [data-agent-role="backend_implementation"] [data-agent-model]:enabled';
  const telegram = '.agent-telegram:has(#telegram-model option:checked):has(#telegram-effort option:checked):has(#telegram-save)';
  const scope = {name:'Selected scope and harness',selector:'.agent-settings-controls',role:'supporting'};
  const roles = {name:'Work role configuration',selector:'.agent-matrix',role:'primary-content',journey:'profile'};
  const target = {
    name,url:base+'#/admin?settings=agents',theme,sourceBinding,
    journeys:[
      {id:'telegram',name:'Choose the Telegram agent model and reasoning for this installation',frequencyPercent:50,risk:'high'},
      {id:'profile',name:'Review supported model and effort choices for each role',frequencyPercent:50,risk:'high'},
    ],
    primaryJourney:'telegram',
    regions:[{name:'Telegram agent',selector:telegram,role:'primary-content',journey:'telegram'},
      scope,{...roles,role:'supporting'}],
    reviewInputs:[...files.map(file => ({path:`console/${file}`,kind:'ui-code'})),
      ...['app.css','workspace.css','i18n.css'].map(file => ({path:`console/${file}`,kind:'style'})),
      {path:'console/design-system.css',kind:'tokens'},{path:'console/icons/tabler',kind:'asset'},
      {path:'console/fonts/InterVariable.woff2',kind:'asset'},{path:'console/locales/en/admin.json',kind:'ui-code'}],
    screenshotMasks:[{selector:'#who-email',reason:'The administrator identity is private.'}],
    waitFor:{selector:ready,renderFrames:2,timeoutMs:10000},
    geometryAssertions:[
      {id:'settings-title',kind:'readable-heading',selector:'.agent-settings-heading h1'},
      {id:'settings-word-wrap',kind:'no-character-wrapping',selector:'.agent-settings-heading h1'},
      {id:'role-word-wrap',kind:'no-character-wrapping',selector:`${matrix} [data-agent-role="backend_implementation"] strong`},
      {id:'role-id',kind:'readable-canonical-identifier',selector:`${matrix} [data-agent-role="backend_implementation"] small`},
      {id:'roles-width',kind:'primary-content-width',selector:'.agent-matrix',minWidth:260},
      {id:'settings-arrive',kind:'initial-viewport-placement',selector:'.agent-settings-controls'},
      {id:'harness-clipping',kind:'clipping',selector:'#agent-harness'},
      {id:'document-width',kind:'document-horizontal-overflow',selector:'html'},
    ],
    states:[{name:'repository', actions:[{action:'click',selector:'[data-agent-scope="repository"]'}],
      primaryJourney:'profile',priorityOverrideReason:'Repository overrides only edit work roles.',
      regions:[roles,scope],
      waitFor:{selector:'.agent-settings-page:has(#agent-repository option:checked) .agent-capability .agent-status.ok',renderFrames:2,timeoutMs:10000},
      continuation:{kind:'in-page',anchor:'#agent-repository',focusWithin:'#agent-repository',maxScrollDelta:8}}],
  };
  target.states[0].geometryAssertions = [...target.geometryAssertions];
  target.geometryAssertions.push(
    {id:'telegram-title',kind:'readable-heading',selector:'#telegram-agent-heading'},
    {id:'telegram-arrives',kind:'initial-viewport-placement',selector:telegram},
    {id:'telegram-width',kind:'primary-content-width',selector:telegram,minWidth:260},
    ...['model','effort','save'].map(id=>({id:'telegram-'+id,kind:'clipping',selector:'#telegram-'+id})),
  );
  const states=['base','repository'];
  return {repoRoot:root,playwrightModuleDir,cookies:[cookie],targets:[target],viewports,
    requiredCoverage:states.flatMap(state=>viewports.map(({name:viewport,width})=>({target:name,state,viewport,width}))),
    fixtureDataShapes:states.map(state=>({id:`${name}-${state}`,revision:'agent-settings-v2',target:name,route:new URL(base).pathname,state,
      conditionalDom:[ready, `${matrix} [data-agent-role="small_corrections"]`,'#agent-save',state==='repository'?'#agent-repository':telegram],
      layoutEffect:state==='repository' ? 'Repository overrides show inherited role settings without installation-wide Telegram controls.'
        : 'A separate Telegram model, reasoning effort and Save row precedes all thirteen work roles in the active Codex profile.'})),
    maxPageCount:states.length*viewports.length};
}
