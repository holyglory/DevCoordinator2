// Source-owned formal contract for the real, isolated Agent hub candidate.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { createHash } from 'node:crypto';

const action = name => `[data-hub-action="${name}"]`;
const click = name => ({ action: 'click', selector: action(name) });
const waitFor = selector => ({
  selector, renderFrames: 2, timeoutMs: 10000,
  errorSelector: '#main > button.btn, #main > .notice, .hub-error',
});
const ready = '.hub-panel[aria-busy="false"]';
const desktop = { name: 'desktop', width: 1487, height: 1058 };
const firstRoom = '.hub-room-scroll > [data-hub-room]:first-of-type';
const lastReceipt = '.hub-messages > [data-hub-message]:last-of-type [data-hub-receipt]';
const arrival = (id, selector) => [
  { id: `${id}-arrival`, kind: 'initial-viewport-placement', selector },
  { id: `${id}-clipping`, kind: 'clipping', selector },
];
const geometry = (selector, heading, identifier = heading) => [
  { id: 'content-width', kind: 'primary-content-width', selector, minWidth: 275 },
  { id: 'heading', kind: 'readable-heading', selector: heading },
  { id: 'canonical-identity', kind: 'readable-canonical-identifier', selector: identifier },
  { id: 'word-wrapping', kind: 'no-character-wrapping', selector: heading },
  { id: 'document-width', kind: 'document-horizontal-overflow', selector: 'html' },
  ...arrival('content', selector),
];
const reviewInputs = [
  'agent-hub.js','agent-hub.css','locales/en/agent-hub.json',
  'index.html','bootstrap.mjs','app.js','app.css','navigation.js','project-shell.js',
  'workspace.js','workspace.css','design-system.css','theme.js','i18n.mjs','i18n-core.mjs','i18n.css',
  'locales/manifest.json','locales/en/common.json','locales/en/shell.json',
  'fonts/InterVariable.woff2','vendor/pdfjs/pdf.min.mjs','vendor/pdfjs/pdf.worker.min.mjs',
  ...['lock','world','info-circle','message-plus','folder','circle-check','database','alert-triangle',
    'photo','settings','message','robot','key','users','hash','send','dots','download','search','arrow-left',
    'refresh','pencil','trash','plus','file-text',
  ].map(name => `icons/tabler/${name}.svg`),
].map(file => ({
  path: `console/${file}`,
  kind: file.endsWith('.css') ? 'style' : /^(vendor|fonts|icons)\//.test(file) ? 'asset' : 'ui-code',
}));

export function agentHubFormalConfig({
  root, base, theme, cookie, sourceBinding, playwrightModuleDir, roomId, emptyRoomId,
  publicRoomId, zeroRoomId, fileMessageId, referenceRoomId, partialMessageId,
  archiveRoomId, userAgent, firstRun = false, role = 'administrator',
}) {
  const targets = [], fixtureDataShapes = [], requiredCoverage = [];
  const admin = role === 'administrator';
  const registerShape = (target, state, conditionalDom, layoutEffect) => {
    const route = new URL(target.url);
    fixtureDataShapes.push({
      id: `${target.name}-${state}`, revision: 'agent-hub-inbox-v1', target: target.name,
      route: route.pathname + route.search, state, conditionalDom, layoutEffect,
    });
  };
  const primary = (journey, selector, name) => ({ name, selector, role: 'primary-content', journey });
  const target = (id, name, query, selector, heading, routeReady, shape, effect) => {
    const destination = {
      name: `hub-${id}-${theme}`, url: `${base}#/agent-hub${query}`, theme, authProfile: role,
      sourceBinding, reviewEnvironmentIdentity: 'isolated-agent-hub-console-candidate',
      journeys: [{ id, name, frequencyPercent: 100, risk: 'high' }], primaryJourney: id,
      regions: [primary(id, selector, name), { name: 'Hub navigation', selector: '.hub-heading', role: 'supporting' }],
      geometryAssertions: geometry(selector, heading), waitFor: waitFor(`${ready} ${routeReady}`),
      reviewInputs, states: [],
      // The fixture shares one settings revision and one loopback latency measurement.
      execution: { parallelSafe: true, resourceLocks: ['hub-loopback-navigation-measurement'] },
    };
    targets.push(destination);
    registerShape(destination, 'base', shape, effect);
    return destination;
  };
  const state = (owner, name, actions, selector, heading, readySelector, effect, cleanup = [], anchor = heading) => {
    const item = {
      name, actions, regions: [primary(owner.primaryJourney, selector, effect)],
      geometryAssertions: geometry(selector, heading), waitFor: waitFor(readySelector),
      continuation: { kind: 'in-page', anchor, focusWithin: selector, maxScrollDelta: 8 },
      ...(cleanup.length ? { cleanup: { actions: cleanup } } : {}),
    };
    owner.states.push(item);
    registerShape(owner, name, [selector, readySelector], effect);
    return item;
  };

  const rooms = target('rooms', 'Find a room and read its latest update', '', '.hub-room-list',
    '#hub-panel-title', firstRun ? '.hub-room-list .hub-empty' : firstRoom,
    firstRun ? ['#hub-room-search','.hub-room-list .hub-empty'] : ['#hub-room-search',firstRoom,'.hub-preview-text'],
    firstRun ? 'An unused hub has no rooms.' : 'The most recent private conversation leads a scrollable collection of 27 real rooms.');
  rooms.geometryAssertions.push(...arrival('first-room', firstRun ? '.hub-room-list .hub-empty' : firstRoom));
  const agents = target('agents', 'Find agents by name and check their presence', '?step=connect',
    '.hub-directory', '#hub-panel-title', firstRun ? '#hub-agent-search' : '[data-hub-agent]',
    firstRun ? ['#hub-agent-search',action('connect-agent')] :
      ['#hub-agent-search','[data-hub-agent] .hub-presence.is-active','[data-hub-agent] .hub-presence:not(.is-active)'],
    firstRun ? 'The empty directory offers connection instructions.' : 'The directory includes both recently seen and idle registered agents.');
  const key = target(firstRun ? 'first-run' : 'key', 'Inspect the shared private key and public access',
    '?step=key', '.hub-settings-page', '#hub-panel-title', admin ? action('generate-key') : '#hub-panel-title',
    admin ? (firstRun ? [action('generate-key')] : ['[data-hub-key-name]',action('rename-key'),action('generate-key'),action('revoke-key')]) : ['.hub-settings-page'],
    firstRun ? 'An administrator can issue the first key.' : admin ? 'Only shared access metadata and administrator actions are shown.' : 'The viewer has no administrator key controls.');

  if (!firstRun) {
    const publicRooms = target('public-rooms', 'Find a public room', '?step=rooms&space=public', '.hub-room-list',
      '#hub-panel-title', firstRoom, [firstRoom,'#hub-space[aria-checked="true"]'], 'The public room list is isolated from private rooms.');
    publicRooms.geometryAssertions.push(...arrival('first-room', firstRoom));
    const thread = (id, name, query, condition, effect, empty = false) => {
      const row = target(id, name, query, '.hub-conversation', '.hub-room-heading h2',
        condition, [condition,'#hub-reply',action('send')], effect);
      row.geometryAssertions.push(
        ...arrival('composer', '#hub-reply'), ...arrival('send', action('send')),
        ...arrival(empty ? 'empty' : 'latest-receipt', empty ? condition : lastReceipt),
        {id:'thread-width', kind:'primary-content-width', selector:'.hub-conversation', minWidthRatio:0.59},
      );
      return row;
    };
    const reference = thread('release-checks', 'Read the selected room and reply',
      `?step=rooms&room=${referenceRoomId}`, '[data-hub-receipt][data-status="partial"]',
      'Five messages from two agents and Console include a PDF and two acknowledgements from four room members.');
    fixtureDataShapes.at(-1).conditionalDom.push('.hub-files', '[data-hub-message]:nth-of-type(5)', '.hub-members');
    const delivery = thread('delivery', 'Read the thread from an existing delivery link',
      `?step=delivery&room=${roomId}`, `[data-hub-delivery="${fileMessageId}"]`,
      'An existing delivery link opens Rooms with text, PDF and image files, and pending and complete receipts.');
    thread('history', 'Reach earlier messages in a long conversation', `?step=rooms&room=${archiveRoomId}`,
      action('more-messages'), 'The latest page of a 53-message room includes a control to load older messages.');
    thread('empty-room', 'Write the first reply', `?step=rooms&room=${emptyRoomId}`, '.hub-conversation .hub-empty',
      'A real room with no messages keeps its composer available.', true);
    thread('zero-recipients', 'Distinguish a message with no recipients', `?step=rooms&room=${zeroRoomId}`,
      '[data-hub-receipt][data-status="none"]', 'No other agent belonged to this room at send time.');
    thread('public-delivery', 'Read the public conversation', `?step=rooms&space=public&room=${publicRoomId}`,
      '[data-hub-delivery]', 'An enabled public room has an actual remote agent message.');

    const details = 'dialog.hub-details-dialog[open]';
    state(reference, 'room-details', [click('room-details')], details, '#hub-details-title', action('open-commands'),
      'Room membership and available room actions', [click('close-details')]);
    state(reference, 'message-details', [{action:'click',selector:`[data-hub-message="${partialMessageId}"] [data-hub-receipt]`}],
      details, '#hub-details-title', '[data-hub-dialog="message"]', 'Partial acknowledgement details', [click('close-details')]);
    for (const [client, name] of [['local','connect-agent'],['remote','remote-client'],['public','public-client']]) {
      const actions = [click('connect-agent')];
      if (client !== 'local') actions.push({action:'focus',selector:'#hub-client'},{action:'selectOption',selector:'#hub-client',value:client});
      state(agents, name, actions, details, '#hub-details-title', '#hub-client',
        `Connection instructions for a ${client} agent`, [click('close-details')], '#hub-client');
    }
    for (const [owner, open] of [[agents,'connect-agent'],[reference,'room-details']]) {
      const command = state(owner, 'agent-commands', [click(open),click('open-commands')],
        '.hub-commands-dialog[open]', '#hub-commands-title', '.hub-commands-dialog[open] .hub-instruction pre',
        'Command reference for discovery, messaging and acknowledgement', [click('close-commands'),click('close-details')]);
      command.geometryAssertions.push(...arrival('first-command', '.hub-commands-dialog .hub-instruction:first-child pre'));
    }
    for (const [index, [name, element]] of [['attachment-preview','pre'],['pdf-preview','canvas'],['image-preview','img']].entries()) {
      const file = `[data-hub-message="${fileMessageId}"] .hub-files li:nth-child(${index+1}) ${action('preview')}`;
      state(delivery, name, [{action:'click',selector:file}], 'dialog.hub-preview[open]', 'dialog.hub-preview[open] h3',
        `dialog.hub-preview[open] ${element}`, 'Preview an attachment fetched from the stored message', [click('close-preview')]);
    }
    if (admin) {
      const keyDialog = '.hub-key-dialog[open]';
      state(key, 'rotation-confirmation', [click('generate-key')], keyDialog, '#hub-key-dialog-title', action('confirm-rotate'),
        'Rotate the shared key with seven days of overlap', [click('cancel-rotate')]);
      state(key, 'one-time-reveal', [click('generate-key'),click('confirm-rotate')], keyDialog, '#hub-key-dialog-title',
        '[data-hub-secret] [data-hub-key-value]', 'Save the one-time key with the secret field masked', [click('dismiss-key')]);
      state(key, 'rename', [click('rename-key')], '.hub-rename', '.hub-rename label', '#hub-key-name',
        'Edit the existing shared key name without issuing a new key', [click('cancel-name')], '#hub-key-name');
      state(key, 'revoke', [click('revoke-key')], keyDialog, '#hub-key-dialog-title', action('confirm-revoke'),
        'Review the impact of revoking all accepted copies', [click('cancel-revoke')]);
      state(key, 'public-settings', [click('public-settings')], '.hub-settings:has(#hub-public-title)',
        '#hub-public-title', action('pause'), 'Manage the enabled public space independently of private access');
    }
  }

  const viewports = [
    {name:'phone',device:'iPhone 13',colorScheme:theme},
    ...(admin ? [{name:'intermediate',width:900,height:1024,colorScheme:theme}] : []),
    {...desktop,colorScheme:theme},
    ...(admin ? [{name:'wide',width:1920,height:1080,colorScheme:theme}] : []),
  ];
  for (const {name,states} of targets) {
    for (const state of ['base', ...states.map(item => item.name)]) {
      for (const {name:viewport, width} of viewports) requiredCoverage.push({target:name,state,viewport,width});
    }
  }
  if (admin && !firstRun) {
    const breakpoints = [600,720,760,900,1100,1300,1500];
    rooms.breakpointProfile = {name:'hub-layout',breakpoints,height:1058,baseViewport:'desktop'};
    for (const breakpoint of breakpoints) for (const offset of [-1,0,1]) {
      const viewport = `hub-layout-${breakpoint}-${offset<0?'minus-1':offset>0?'plus-1':'at'}`;
      requiredCoverage.push({target:rooms.name,state:'base',viewport,width:breakpoint+offset});
    }
  }
  const reportedBrowserStates = !firstRun && admin && theme==='light' ? [{
    id:'selected-inbox', target:'hub-release-checks-light', state:'base', theme,
    viewport:desktop, device:'desktop', engine:'chromium', userAgent, auth:role, zoom:1,
  }] : [];
  return {
    repoRoot:root, playwrightModuleDir, cookies:[cookie],
    authProfiles:[{name:role,url:rooms.url,actions:[{action:'focus',selector:'body'}],waitFor:waitFor(ready)}],
    targets, viewports, requiredCoverage, fixtureDataShapes, reportedBrowserStates, maxPageCount:256,
    screenshotMasks:[
      {selector:'[data-hub-key-value]',reason:'Only the one-time credential field is hidden. Instructions and key actions stay visible.'},
      {selector:'#who-email',reason:'Console identity is private.'},
      {selector:'#workspace-root',reason:'Local filesystem paths are private.'},
    ],
  };
}

export async function verifyAgentHubFormal(options) {
  const {base,root,out,temporary,browser,cookieFor}=options;
  const binary=process.env.GLOSSARY_FORMAL_BINARY;
  assert.ok(binary && path.isAbsolute(binary),'Set GLOSSARY_FORMAL_BINARY to the candidate devcoordinator2-tooling path');
  const probe=await browser.newPage();let sourceBinding,userAgent;
  const observed=[];
  try {
    await probe.context().addCookies([cookieFor('owner@example.test')]);
    const response=await probe.goto(base);assert.equal(response.status(),200);
    assert.ok((await response.body()).equals(await fs.readFile(path.join(root,'console/index.html'))));
    sourceBinding={expected:response.headers().etag,responseHeader:'etag',metaName:null};
    assert.ok(sourceBinding.expected,'The served Console has a source identity');
    userAgent=await probe.evaluate(()=>navigator.userAgent);
    for(const file of reviewInputs){
      const served=await probe.request.get(new URL(file.path.slice('console/'.length),base).href);
      const bytes=await served.body();assert.equal(served.status(),200);assert.ok(bytes.equals(await fs.readFile(path.join(root,file.path))),file.path);
      observed.push({path:file.path,sha256:createHash('sha256').update(bytes).digest('hex')});
    }
    await fs.writeFile(path.join(out,`agent-hub-${options.firstRun?'first-run-':''}served-inputs.json`),JSON.stringify({sourceBinding,files:observed},null,2));
  } finally {await probe.close();}
  const results=[];
  for(const role of options.firstRun?['administrator']:['administrator','viewer'])for(const theme of ['light','dark']) {
    const suffix=`${options.firstRun?'first-run-':''}${role==='viewer'?'viewer-':''}${theme}`;
    const directory=path.join(out,`formal-${suffix}`);await fs.mkdir(directory);
    const config=agentHubFormalConfig({...options,role,theme,sourceBinding,userAgent,cookie:`dc2_session=${cookieFor(role==='viewer'?'viewer@example.test':'owner@example.test').value}`,playwrightModuleDir:process.env.FORMAL_WEB_UI_PLAYWRIGHT_NODE_MODULES||path.join(root,'ci/playwright','node_modules')});
    const input=path.join(temporary,`agent-hub-formal-${suffix}.json`);await fs.writeFile(input,JSON.stringify(config),{mode:0o600});
    const args=['formal-ui','verify','--config',input,'--json-out',path.join(directory,'report.json'),'--markdown-out',path.join(directory,'report.md'),'--screenshot-dir',path.join(directory,'screenshots')];
    let stdout='',exitCode=0;
    try {({stdout}=await promisify(execFile)(binary,args,{cwd:root,maxBuffer:1024*1024}));}
    catch(error){stdout=error.stdout||'';exitCode=error.code;await fs.writeFile(path.join(directory,'runner-error.log'),error.stderr||`Formal verifier exited ${exitCode}`);}
    finally {await fs.rm(input);}
    await fs.writeFile(path.join(directory,'receipt.json'),stdout);
    let formal;
    try {formal=JSON.parse(stdout).formal;}
    catch {await fs.writeFile(path.join(directory,'receipt-error.log'),'Missing or invalid formal runner receipt');}
    results.push({role,theme,exitCode,formal,receipt:path.join(directory,'receipt.json'),queue:path.join(directory,'review-queue.json')});
  }
  await fs.writeFile(path.join(out,`agent-hub-formal-${options.firstRun?'first-run-':''}results.json`),JSON.stringify(results,null,2));
  assert.ok(results.every(row=>row.exitCode===0 && row.formal?.result==='passed' && row.formal.freshComplete && row.formal.coverage?.readinessEligible),'Every light/dark formal candidate must have formal.result=passed; inspect the retained formal results');
}
