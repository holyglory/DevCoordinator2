import path from 'node:path';

function sampleHost(name, os, cores, { coordinator = false, paused = false, online = true } = {}) {
  const sampled = Math.floor(Date.now() / 1000) - (online ? 0 : 3600);
  return {
    name, online, paused, target:name === 'local' ? '' : name.toLowerCase() + '.example.test',
    last_seen:sampled, problem:null,
    health:{
      worker_id:name, version:1, os, arch:'x86_64', coordinator, accepting:!paused, sampled_at:sampled,
      metrics:{cores, cpu_percent:38.8, memory_mb:131072, available_mb:87382, disk_mb:2097152, free_mb:1258291},
      queue:[], devices:[], projects:coordinator ? ['Compiler','Web console'] : [],
    },
  };
}

export function serverInventory() {
  const local = sampleHost('local','Linux',12,{coordinator:true});
  const forge = sampleHost('Forge','Linux',16,{coordinator:true});
  const atlas = sampleHost('Atlas','Windows',8,{paused:true});
  const studio = sampleHost('Studio','macOS',10);
  const travel = sampleHost('Travel','Linux',4,{online:false});
  const job = (id, title, phase, local, minutes, cores, memory) => ({
    id, title, phase, local, origin:local ? 'Forge' : 'Remote project', project:'',
    since:Math.floor(Date.now() / 1000) - minutes * 60, reason:phase === 'waiting' ? 'quiet_host' : '',
    demand:{cores, memory_mb:memory * 1024, disk_mb:0, exclusive:[], quiet:phase === 'waiting'},
  });
  forge.health.queue = [
    job('build','Build · Release candidate','running',true,27,8,32),
    job('tests','Integration tests · web','running',false,11,4,16),
    job('bench','Benchmark · model-v3 (quiet host)','waiting',true,5,16,64),
  ];
  atlas.health.devices = ['Video adapter'];
  atlas.health.queue = [job('reserve','Rendering','reserved',true,3,2,8)];
  atlas.health.queue[0].demand.exclusive = [...atlas.health.devices];
  return {hosts:[local,forge,atlas,studio,travel]};
}

export function serverDevices() {
  return {devices:[
    {name:'Relay',os:'Linux',target:'relay.example.test',online:true},
    {name:'Portable',os:'macOS',target:'portable.example.test',online:false},
  ]};
}

// A dedicated Playwright page with all execution requests intercepted can
// exercise mutations on a shared preview without contacting a real worker.
export async function verifyServers({ page, baseUrl, check, theme, viewport, output }) {
  const record = (name, value) => check(`Servers ${theme} ${viewport.width} · ${name}`, !!value);
  const inventory = serverInventory();
  const calls = [];
  const writes = () => calls.filter(({operation}) => operation === 'execution.configure');
  const errors = [];
  page.on('pageerror', error => errors.push(error));
  let failList = false, failAdd = false, failBrowse = false;
  const handler = async route => {
    const operation = new URL(route.request().url()).pathname.split('/').pop();
    const params = route.request().postDataJSON();
    calls.push({operation,params});
    const respond = data => route.fulfill({ json:{ok:true,data} });
    const fail = code => route.fulfill({ status:400, json:{ok:false,error:{code,message:'Fixture operation unavailable'}} });
    if (operation === 'execution.list') return failList ? fail('unavailable') : respond(inventory);
    if (operation === 'execution.tailscale') return failBrowse ? fail('unavailable') : respond(serverDevices());
    if (operation !== 'execution.configure') return fail('operation_invalid');
    const {action,name,target,paused} = params;
    const host = inventory.hosts.find(host => host.name === name);
    if (action === 'add' && !host && target && !failAdd) {
      inventory.hosts.push({...sampleHost(name,'Linux',4),target});
    } else if (action === 'pause' && host && typeof paused === 'boolean') {
      host.paused = paused;
      if (host.online) host.health.accepting = !paused;
    } else if (action === 'remove' && host && name !== 'local') {
      inventory.hosts.splice(inventory.hosts.indexOf(host),1);
    } else return fail('params_invalid');
    return respond(inventory);
  };
  await page.route('**/api/v3/execution.*', handler);
  const el = selector => page.locator(selector);
  const row = name => el(`[data-server="${name}"]`);
  const select = async name => {
    await row(name).click();
    await el(`[data-server="${name}"][aria-current="true"]`).waitFor();
  };
  const cleanWidth = () => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);
  const dialog = el('.server-dialog[open]');
  const search = el('#servers-search');
  const nameInput = el('.server-dialog [name="name"]');
  const targetInput = el('.server-dialog [name="target"]');
  const submit = el('.server-dialog [type="submit"]');
  const pause = el('#server-pause');
  const snapshot = async state => {
    if (!output) return;
    await page.screenshot({path:path.join(output,`servers-${state}-${theme}-${viewport.width}.png`),
      fullPage:true,mask:[el('#who-email'),el('#workspace-root'),el('.server-dialog input')]});
  };
  try {
    await page.goto(baseUrl + '#/servers');
    await row('local').waitFor();
    record('menu and local destination', (await el('#nav-servers').getAttribute('aria-current')) === 'page'
      && !(await el('#server-remove').count()) && (await el('[data-server]').count()) === 5);
    record('discovery only on demand', calls.every(call => call.operation === 'execution.list'));
    record('status by host', await row('Atlas').getAttribute('data-status') === 'paused'
      && await row('Studio').getAttribute('data-status') === 'available' && await row('Travel').getAttribute('data-status') === 'offline');
    await select('Forge');
    await row('Forge').evaluate(node => node.blur());
    await page.evaluate(() => document.fonts.ready);
    await snapshot('forge');
    record('three measured resources', await el('.server-meter meter').count() === 3);
    record('used memory is total minus available', (await el('.server-metrics').innerText()).includes('42.7 GiB / 128.0 GiB (33.3%)'));
    record('jobs grouped by phase', await el('[data-phase=running] li').count() === 2 && await el('[data-phase=waiting] li').count() === 1);
    record('quiet wait reason', (await el('#server-panel').innerText()).includes('Requires a quiet host'));
    record('selected inspector fits the viewport', await cleanWidth());
    await el('#server-queue').evaluate(node => node.scrollIntoView({block:'center'}));
    const tabY = (await el('#server-queue').boundingBox()).y;
    await el('#server-queue').press('ArrowRight');
    await el('.server-projects').waitFor();
    record('switching to a shorter list keeps tabs steady', Math.abs(tabY - (await el('#server-projects').boundingBox()).y) <= 8);
    record('read-only projects retain tab focus', await el('.server-projects li').count() === 2
      && !await el('#server-panel :is(button,input,a)').count() && await el('#server-projects:focus').count());
    await el('#server-queue').click();
    await pause.click();
    await el('.server-identity [data-status=paused]').waitFor();
    record('pause leaves running jobs visible', await el('[data-phase=running] li').count() === 2
      && await el('[data-available=false]').count() && writes().at(-1)?.params.paused === true);
    await page.reload();
    await select('Forge');
    record('reload reflects server-side pause', await pause.innerText() === 'Resume new jobs');
    await pause.click();
    await el('[data-available=true]').waitFor();
    record('resume submits an explicit destination', writes().at(-1)?.params.name === 'Forge' && writes().at(-1)?.params.paused === false);
    await select('Atlas');
    record('worker resources and reservations', await el('[data-phase=reserved]').count()
      && (await el('.server-devices').innerText()).includes('Video adapter') && !await el('#server-projects').count());
    await select('Travel');
    record('offline report and independent local host', await el('.server-warning').count() && await row('local').isVisible()
      && await el('[data-available=false]').count());
    await pause.click();
    await el('.server-admission span').waitFor();
    record('unconfirmed pause remains pending', (await el('.server-admission').innerText()).includes('confirm')
      && await row('Travel').getAttribute('data-status') === 'offline');
    await search.fill('FoRg');
    record('filter selects a matching host', await el('[data-server]').count() === 1 && await el('#server-title').innerText() === 'Forge');
    await search.fill('no-such-server');
    record('no matching hosts', !await el('[data-server]').count() && await el('.server-inspector').isHidden());
    await search.fill('');
    await el('#servers-add').click();
    record('empty add dialog focuses first field', await nameInput.evaluate(node => node === document.activeElement));
    await page.keyboard.press('Escape');
    await dialog.waitFor({state:'hidden'});
    record('cancel restores action focus', await el('#servers-add:focus').count());
    await el('#servers-add').click();
    await nameInput.fill('Forge');
    await targetInput.fill('worker@builder.example.test');
    const prior = writes().length;
    await submit.click();
    record('duplicate name stays editable without a write', await dialog.locator('[role=alert]').isVisible() && writes().length === prior);
    await nameInput.fill('Builder');
    failAdd = true;
    await submit.click();
    await dialog.locator('[role=alert]:not([hidden])').waitFor();
    record('failed add preserves draft', await targetInput.inputValue() === 'worker@builder.example.test' && await submit.isEnabled());
    failAdd = false;
    await submit.click();
    await row('Builder').waitFor();
    record('manual connection selected', await row('Builder').getAttribute('aria-current') === 'true'
      && writes().at(-1)?.params.target === 'worker@builder.example.test');
    await el('#server-options').click();
    record('remove names the target', (await el('#server-remove').innerText()).includes('Builder'));
    await el('#server-remove').click();
    await row('Builder').waitFor({state:'detached'});
    record('remove affects only the named server', await el('[data-server]').count() === 5 && writes().at(-1)?.params.name === 'Builder');
    failBrowse = true;
    await el('#servers-browse').click();
    await dialog.locator('[data-retry]').waitFor();
    failBrowse = false;
    await dialog.locator('[data-retry]').click();
    await el('[data-device="0"]').click();
    record('discover then review without connecting', !await row('Relay').count() && await targetInput.inputValue() === 'relay.example.test');
    await dialog.locator('[data-back]').click();
    await el('[data-device="0"]').click();
    await submit.click();
    await row('Relay').waitFor();
    record('explicit device addition and unchanged target', await row('Relay').getAttribute('aria-current') === 'true'
      && writes().at(-1)?.params.target === 'relay.example.test' && await cleanWidth());
    failList = true;
    await page.reload();
    await el('#servers-retry').waitFor();
    failList = false;
    await el('#servers-retry').click();
    await row('Relay').waitFor();
    record('retry restores the inventory', !await el('.servers-notice:visible').count() && !await row('Builder').count());
    const before = calls.length;
    await page.route('**/api/v3/user.whoami', route => route.fulfill({json:{ok:true,data:{administrator:false,grants:{}}}}));
    await page.reload();
    await el('.servers-page .denied').waitFor();
    record('viewer cannot open the menu item, list hosts or configure them', await el('#nav-servers').getAttribute('hidden') !== null
      && !await el('#servers-add').count() && calls.length === before);
    record('no uncaught page errors', errors.length === 0);
  } finally {
    await page.unroute('**/api/v3/execution.*', handler);
  }
}
