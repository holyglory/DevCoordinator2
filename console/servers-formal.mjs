// The default journey is read-only on the shared Console. The fixture option
// requires verify.mjs's isolated daemon and supplies the selected Forge layout.
export function serversFormalConfig({ root, base, theme, playwrightModuleDir, cookie, sourceBinding, fixture = false }) {
  const name = `servers-${fixture ? 'fixture' : 'console'}-${theme}`;
  const viewports = [
    { name:'phone', device:'iPhone 13', colorScheme:theme },
    { name:'intermediate', width:900, height:1024, colorScheme:theme },
    { name:'desktop', width:1511, height:1041, colorScheme:theme },
    { name:'wide', width:1920, height:1080, colorScheme:theme },
  ];
  const code = [
    'index.html','bootstrap.mjs','app.js','navigation.js','project-shell.js','workspace.js',
    'servers.js','theme.js','i18n.mjs','i18n-core.mjs','locales/manifest.json',
    'locales/en/common.json','locales/en/shell.json','locales/en/servers.json',
  ];
  const reviewInputs = [
    ...code.map(file => ({ path:'console/' + file, kind:'ui-code' })),
    ...['app','workspace','i18n','servers'].map(file => ({ path:'console/' + file + '.css', kind:'style' })),
    { path:'console/design-system.css', kind:'tokens' },
    { path:'console/icons/tabler', kind:'asset' },
    { path:'console/fonts/InterVariable.woff2', kind:'asset' },
  ];
  const regions = (selector, title) => [{ name:title, selector, role:'primary-content', journey:'inspect' }];
  const geometry = (selector, heading, identifier) => [
    {id:'width', kind:'primary-content-width', selector, minWidth:275},
    {id:'heading', kind:'readable-heading', selector:heading},
    {id:'identifier', kind:'readable-canonical-identifier', selector:identifier},
    {id:'word-wrap', kind:'no-character-wrapping', selector:heading},
    {id:'document', kind:'document-horizontal-overflow', selector:'html'},
    {id:'placement', kind:'initial-viewport-placement', selector},
    {id:'clipping', kind:'clipping', selector:identifier},
  ];
  const waitFor = selector => ({ selector, renderFrames:2, timeoutMs:10000,
    errorSelector:'#main > .notice, .servers-notice:not([hidden]), .server-dialog [role=alert]:not([hidden])' });
  const click = selector => ({ action:'click', selector });
  const layout = '.servers-layout';
  const heading = '.servers-header h1';
  const ready = '.servers-layout[aria-busy="false"] [data-server="local"][aria-current="true"]';
  const detail = '#server-title';
  const target = {
    name, url:base + '#/servers', theme, sourceBinding, reviewInputs,
    journeys:[{id:'inspect', name:'Find a connected server, inspect its queue and check where work can run', frequencyPercent:100, risk:'high'}],
    primaryJourney:'inspect', regions:[...regions(layout, 'Connected servers and the selected server'),
      {name:'Server actions', selector:'.servers-header', role:'supporting'}],
    screenshotMasks:[
      { selector:'#who-email', reason:'The account identity is private.' },
      ...fixture ? [] : [
        { selector:'.server-row:not([data-server="local"]) strong', reason:'Configured server names are private.' },
        { selector:'.server-job > div', reason:'Local job titles and origins may identify private work.' },
        { selector:'.server-projects li', reason:'Project names are installation specific.' },
        { selector:'.server-devices', reason:'Device names are installation specific.' },
      ],
    ],
    waitFor:waitFor(ready), geometryAssertions:geometry(layout, heading, detail), states:[],
    breakpointProfile:{ name:'server-layout', breakpoints:[560,760,960,1100], height:1041, baseViewport:'desktop' },
  };
  const fixtureDataShapes = [];
  function shape(state, conditionalDom, layoutEffect) {
    fixtureDataShapes.push({ id:name + '-' + state, revision:'server-inspector-v1', target:name,
      route:new URL(base).pathname, state, conditionalDom, layoutEffect });
  }
  shape('base', [ready,'#server-queue','.server-metrics','#server-pause'],
    'This installation has an available local server with measured capacity and its own queue.');
  function state(id, actions, whenReady, anchors, description, dialog = false) {
    const selector = dialog ? '.server-dialog[open]' : layout;
    const label = dialog ? '#server-dialog-title' : heading;
    target.states.push({
      name:id, actions, waitFor:waitFor(whenReady), regions:regions(selector, description),
      geometryAssertions:geometry(selector, label, dialog ? label : detail),
      continuation:{kind:'in-page', anchor:anchors, focusWithin:selector, maxScrollDelta:8},
      ...(dialog ? {cleanup:{actions:[click('.server-dialog [data-cancel]')]}} : {}),
    });
    shape(id, [selector,whenReady,anchors], description);
  }
  const projects = '#server-projects';
  const selected = id => click(`[data-server="${id}"]`);
  state('projects', [...fixture ? [selected('Forge')] : [], click(projects)],
    '#server-projects[aria-selected="true"]', projects, 'The selected Coordinator shows project names without editing actions.');
  state('add', [click('#servers-add')], '.server-dialog input[name="target"]',
    '.server-dialog input[name="name"]', 'Add a direct connection using a name and SSH target.', true);
  if (fixture) {
    state('forge', [selected('Forge')], '.server-group[data-phase="waiting"] .server-job', detail,
      'Forge has two running jobs from different origins and a benchmark waiting for a quiet host.');
    state('worker', [selected('Atlas')], '.server-identity [data-status="paused"]', detail,
      'A paused Windows worker keeps its reserved work and named devices visible.');
    state('offline', [selected('Travel')], '.server-warning', detail,
      'The disconnected server shows the age of its last report.');
    state('tailscale', [click('#servers-browse')], '.server-devices-list [data-device]',
      '#server-dialog-title', 'Tailscale devices only appear on request.', true);
    state('review-device', [click('#servers-browse'),click('[data-device="0"]')], '.server-dialog [data-back]',
      '.server-dialog input[name="name"]', 'Review the suggested SSH target before adding a device.', true);
  }
  const requiredCoverage = fixtureDataShapes.flatMap(({state}) =>
    viewports.map(({name:viewport,width}) => ({target:name,state,viewport,width})));
  for (const width of target.breakpointProfile.breakpoints) for (const offset of [-1,0,1]) {
    const suffix = offset < 0 ? 'minus-1' : offset > 0 ? 'plus-1' : 'at';
    requiredCoverage.push({target:name,state:'base',viewport:`server-layout-${width}-${suffix}`,width:width + offset});
  }
  return {repoRoot:root, playwrightModuleDir, ...(cookie ? {cookies:[cookie]} : {}),
    targets:[target], viewports, requiredCoverage, fixtureDataShapes, maxPageCount:160};
}
