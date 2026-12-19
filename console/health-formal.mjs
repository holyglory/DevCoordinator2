// Formal journey configuration for the Health destination and its registered
// server table. The verifier owns the browser process and fixture isolation.
export function healthFormalConfig({ root, base, theme, playwrightModuleDir, cookie, sourceBinding, incidentId }) {
  const name = `health-${theme}`;
  const viewports = [
    { name:'small-phone', width:320, height:844, colorScheme:theme },
    { name:'phone', width:390, height:844, colorScheme:theme },
    { name:'compact-boundary', width:400, height:844, colorScheme:theme },
    { name:'after-compact-boundary', width:401, height:844, colorScheme:theme },
    { name:'before-inline-boundary', width:759, height:1024, colorScheme:theme },
    { name:'inline-boundary', width:760, height:1024, colorScheme:theme },
    { name:'intermediate', width:761, height:1024, colorScheme:theme },
    { name:'desktop', width:1440, height:1024, colorScheme:theme },
    // Option 1's approved visual target is captured at this exact viewport.
    { name:'wide-option-1', width:1487, height:1058, colorScheme:theme },
  ];
  const reviewInputs = [
    'console/health.js','console/health.css','console/servers.js','console/servers.css',
    'console/app.js','console/app.css','console/bootstrap.mjs','console/index.html',
    'console/design-system.css','console/locales/en/health.json','console/locales/en/servers.json',
  ].map(path => ({ path, kind:path.endsWith('.css') ? 'style' : 'ui-code' }));
  const geometry = (primary, heading, identifier = heading) => [
    { id:'content-width', kind:'primary-content-width', selector:primary, minWidth:280 },
    { id:'heading', kind:'readable-heading', selector:heading },
    { id:'identifier', kind:'readable-canonical-identifier', selector:identifier },
    { id:'word-wrapping', kind:'no-character-wrapping', selector:identifier },
    { id:'page-width', kind:'document-horizontal-overflow', selector:'html' },
    { id:'content-arrival', kind:'initial-viewport-placement', selector:primary },
    { id:'content-clipping', kind:'clipping', selector:primary },
  ];
  const target = {
    name, url:`${base}#/health`, theme, sourceBinding, reviewInputs,
    journeys:[
      { id:'health', name:'Inspect current health and registered servers', frequencyPercent:80, risk:'normal' },
      { id:'incident', name:'Understand and act on an escalation', frequencyPercent:20, risk:'normal' },
    ],
    primaryJourney:'health',
    regions:[
      { selector:'.health-servers', role:'primary-content', journey:'health' },
      { selector:'.hi-host', role:'supporting', journey:'health' },
      { selector:'.hi-incidents', role:'supporting' },
    ],
    geometryAssertions:geometry('.health-servers','.hi-heading h1','#health-server-heading'),
    waitFor:{ selector:'.health-dashboard:has(#hi-history svg) .health-servers[data-state="ready"] .health-server-row:first-child', renderFrames:2 },
    states:[{
      name:'expanded-incident',
      actions:[
        { action:'click', selector:'#hi-incidents-toggle' },
        { action:'click', selector:`[data-hi-select="${incidentId}"]` },
      ],
      primaryJourney:'incident', priorityOverrideReason:'The owner selected an incident',
      regions:[{ selector:'#hi-selected-detail', role:'primary-content', journey:'incident' }],
      continuation:{ kind:'in-page', anchor:'#hi-selected-detail .hi-answer h3', focusWithin:'#hi-selected-detail', maxScrollDelta:8 },
      waitFor:{ selector:'#hi-selected-detail .hi-answer', renderFrames:2 },
      geometryAssertions:geometry('#hi-selected-detail','#hi-selected-detail .hi-answer:first-of-type h3','.hi-inbox-row.selected .hi-row-copy strong'),
    }],
  };
  const fixtureDataShapes = [
    { id:`${name}-base`, revision:'health-fleet-v1', target:name, route:'/', state:'base',
      conditionalDom:['.hi-host','.health-servers[data-state="ready"]'],
      layoutEffect:'Local health history, persisted incidents, and directly registered servers populate the Health destination.' },
    { id:`${name}-expanded-incident`, revision:'health-fleet-v1', target:name, route:'/', state:'expanded-incident',
      conditionalDom:['#hi-selected-detail .hi-answer','.health-servers[data-state="ready"]'],
      layoutEffect:'The selected incident explanation stays beside the registered server table at desktop and below its row on phones.' },
  ];
  const requiredCoverage = fixtureDataShapes.flatMap(shape =>
    viewports.map(viewport => ({ target:name, state:shape.state, viewport:viewport.name, width:viewport.width })));
  return {
    repoRoot:root, playwrightModuleDir, ...(cookie ? { cookies:[cookie] } : {}),
    targets:[target], viewports, requiredCoverage, fixtureDataShapes,
    maxPageCount:viewports.length * 2,
    performance:{ ttfbMs:50, lcpMs:800, ttfbLocalOnly:true },
    screenshotMasks:[{ selector:'#who-email', reason:'Account identity is private' }],
  };
}
