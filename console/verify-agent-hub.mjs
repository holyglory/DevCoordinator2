// Acceptance extension of verify-glossary.mjs: real edge, typed dispatch and
// disposable PostgreSQL authority. Credentials exist in memory only.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
import { createHash } from 'node:crypto';
import { verifyAgentHubFormal } from './agent-hub-formal.mjs';

const action = name => `[data-hub-action="${name}"]`;
const current = step => `.hub-step[data-hub-step="${step}"][aria-current="page"]`;
const ready = '.hub-panel[aria-busy="false"]';
const messageRow = message => `[data-hub-message="${message.message_id}"]`;
const roomButton = room => `[data-hub-room="${room.room_id}"]`;
const auth = registration => ({agent_id:registration.agent.agent_id,token:registration.token});
export function fixturePdf() {
  const objects=['<< /Type /Catalog /Pages 2 0 R >>','<< /Type /Pages /Kids [3 0 R] /Count 1 >>','<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R >>','<< /Length 25 >>\nstream\n0.2 g 20 20 160 160 re f\nendstream'];
  let value='%PDF-1.4\n';const offsets=[0];
  for(const [index,body]of objects.entries()){offsets.push(Buffer.byteLength(value));value+=`${index+1} 0 obj\n${body}\nendobj\n`;}
  const xref=Buffer.byteLength(value);value+=`xref\n0 5\n0000000000 65535 f \n${offsets.slice(1).map(offset=>`${String(offset).padStart(10,'0')} 00000 n \n`).join('')}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return Buffer.from(value);
}

export async function verifyAgentHub({page,browser,base,call,request,cookieFor,out,root,temporary,setOffline,setLoseSendReply}) {
  const checks=[], secrets=[];
  let credentialCaptureAllowed=true;
  const retainSecret=value=>{if(value)secrets.push(value);return value;};
  const redact=value=>secrets.reduce((text,secret)=>text.replaceAll(secret,'[REDACTED]'),String(value));
  const masks=()=>[page.locator('[data-hub-secret]'),page.locator('#who-email'),page.locator('#workspace-root')];
  const check=async(name,run)=>{
    const start=Date.now();
    try {await run();checks.push({name,status:'passed',duration_ms:Date.now()-start});}
    catch(error){
      const filename=`hub-failure-${checks.length}.log`;
      await fs.writeFile(path.join(out,filename),redact(error.stack||error));
      // Never retain DOM dumps, traces, request/response bodies or entered keys.
      if(credentialCaptureAllowed)await page.screenshot({path:path.join(out,`${filename}.png`),fullPage:true,mask:masks()}).catch(()=>{});
      checks.push({name,status:'failed',duration_ms:Date.now()-start,evidence:filename});
      // A failed modal case must not block independent later assertions.
      for(let i=0;i<3 && await page.locator('dialog[open]').count();i++)await page.keyboard.press('Escape').catch(()=>{});
    }
    await fs.writeFile(path.join(out,'agent-hub-progress.json'),JSON.stringify({completed:checks.length,last:checks.at(-1)},null,2));
  };
  const go=async(step='rooms',query='')=>{
    const url=`${base}#/agent-hub?step=${step}${query}`;
    if(page.url()===url)await page.reload();else await page.goto(url);
    await page.locator(current(step==='delivery'?'rooms':step)).waitFor();
    await page.locator(ready).waitFor();
    const id=new URLSearchParams(query).get('room');
    if(id)await page.locator(`[data-hub-room="${id}"][aria-current="true"]`).waitFor({state:'attached'});
  };
  const openSetup=async()=>{
    await go('connect');
    await page.locator(action('connect-agent')).click();
    await page.locator('dialog[open] #hub-client').waitFor();
  };
  const openRoomDetails=async()=>{
    await page.locator(action('room-details')).click();
    await page.locator('dialog[open] '+action('refresh')).waitFor();
  };
  const remote=async(action,bearer)=>{
    const response=await fetch(new URL('/.well-known/devcoordinator2/agent-hub',base),{method:'POST',headers:{'content-type':'application/json',...(bearer?{authorization:`Bearer ${bearer}`}:{})},body:JSON.stringify({action})});
    return response.json();
  };
  const register=async(name,space='private')=>{
    const result=await call('agent.hub.register',{space,display_name:name,repository_label:'Acceptance fixture',current_subject:'Verify a handoff',capabilities:['browser-checks']},null);
    retainSecret(result.token);retainSecret(result.callback_secret);
    await call('fixture.hub.lease',{agent_id:result.agent.agent_id},null);
    return result;
  };
  const contents=async()=>page.locator('main').innerText();
  const fullyVisible=async selector=>{
    const result=await page.locator(selector).first().evaluate(element=>{
      const rect=element.getBoundingClientRect();const dialog=element.closest('dialog');const limit=dialog?.getBoundingClientRect();
      return {visible:rect.width>0&&rect.height>0&&rect.left>=0&&rect.top>=0&&rect.right<=innerWidth&&rect.bottom<=innerHeight&&(!limit||(rect.top>=limit.top&&rect.bottom<=limit.bottom))};
    });
    assert.ok(result.visible,`Fully visible continuation: ${selector}`);
  };
  const selectRoom=async room=>{
    await page.locator(roomButton(room)).click();
    await page.locator(`${roomButton(room)}[aria-current="true"]`).waitFor({state:'attached'});
    await page.locator(`${ready} .hub-room-heading h2`).filter({hasText:room.name}).waitFor();
    await fullyVisible('#hub-reply');
    await fullyVisible(action('send'));
  };
  const revealKey=async trigger=>{
    // Count distinct inputs, without reading any value, during the settings
    // reload that follows a successful key change.
    const watch=await page.evaluateHandle(()=>{
      const fields=new WeakSet();
      let count=0;
      const observer=new MutationObserver(()=>{
        const field=document.querySelector('[data-hub-key-value]');
        if(field&&!fields.has(field)){fields.add(field);count++;}
      });
      observer.observe(document.querySelector('main'),{childList:true,subtree:true});
      return ()=>{observer.disconnect();return count;};
    });
    let count;
    try {
      await page.locator(action(trigger)).click();
      await page.locator(`${ready} [data-hub-key-value]`).waitFor();
    } finally {
      count=await watch.evaluate(stop=>stop());
      await watch.dispose();
    }
    assert.equal(count,1,'The one-time key input stays mounted while it is visible');
    return retainSecret(await page.locator('[data-hub-key-value]').inputValue());
  };
  const privateKeyCapture=async(key,label)=>{
    // A failing privacy check must never create an untrusted failure screenshot.
    credentialCaptureAllowed=false;
    const guard=await page.evaluate(secret=>{
      const elements=[...document.querySelectorAll('*')];if(elements.length>4000)throw new Error('Key guard DOM bound exceeded');
      const field=document.querySelector('[data-hub-key-value]');
      return {readonly:field?.readOnly===true,valueMatches:field?.value===secret,
        otherValues:[...document.querySelectorAll('input,textarea,select')].filter(element=>element!==field&&String(element.value).includes(secret)).length,
        attributeLeaks:elements.reduce((count,element)=>count+[...element.attributes].filter(attribute=>attribute.value.includes(secret)).length,0),
        visibleTextLeak:document.body.innerText.includes(secret),
        storedLeak:JSON.stringify({local:{...localStorage},session:{...sessionStorage},history:history.state,cookies:document.cookie,url:location.href}).includes(secret)};
    },key);
    assert.ok(guard.readonly&&guard.valueMatches&&guard.otherValues===0&&guard.attributeLeaks===0&&!guard.visibleTextLeak&&!guard.storedLeak,'The one-time key exists only in its readonly field');
    const selectors=['#hub-key-dialog-title','#hub-key-dialog-description','[data-hub-action="copy-key"]','[data-hub-action="dismiss-key"]'];
    for(const selector of selectors)await fullyVisible(selector);
    const regions=await Promise.all(['[data-hub-key-value]',...selectors].map(async selector=>({selector,rect:await page.locator(selector).boundingBox()})));
    const bytes=await page.screenshot({mask:[page.locator('[data-hub-key-value]'),page.locator('#who-email'),page.locator('#workspace-root')],maskColor:'#777777'});
    const pixels=await page.evaluate(async({png,regions})=>{
      const image=new Image();image.src=`data:image/png;base64,${png}`;await image.decode();const canvas=document.createElement('canvas');canvas.width=image.width;canvas.height=image.height;
      const context=canvas.getContext('2d');context.drawImage(image,0,0);const scale=image.width/innerWidth;
      return regions.map(({rect})=>{const data=context.getImageData(Math.floor((rect.x+rect.width*.25)*scale),Math.floor((rect.y+rect.height*.25)*scale),Math.max(1,Math.floor(rect.width*.5*scale)),Math.max(1,Math.floor(rect.height*.5*scale))).data;let masked=0;for(let i=0;i<data.length;i+=4)if(data[i]===119&&data[i+1]===119&&data[i+2]===119)masked++;return {samples:data.length/4,masked};});
    },{png:bytes.toString('base64'),regions});
    assert.equal(pixels[0].masked,pixels[0].samples,'Screenshot masks the entire key field');
    assert.ok(pixels.slice(1).every(region=>region.masked<region.samples),'Screenshot retains title, instructions and both key actions');
    credentialCaptureAllowed=true;
    await fs.writeFile(path.join(out,`key-${label}-redacted.png`),bytes);
    await fs.writeFile(path.join(out,`key-${label}-guard.json`),JSON.stringify({guard,fieldRedacted:true,visibleControls:selectors.length},null,2));
  };
  page.setDefaultTimeout(10000);
  page.on('dialog',dialog=>dialog.accept());
  let firstKey,secondKey,currentKey,sender,recipient,expired,publicAgent,room,emptyRoom,publicRoom,zeroRoom,fileMessage,pendingMessage,ackedMessage;
  let archive,referenceRoom,partialMessage;
  const keyName='Build and review installations';
  await check('The normal Console menu reaches Agent hub',async()=>{
    await page.goto(`${base}#/health`);
    await page.locator('#nav-toggle:enabled').click();
    assert.ok(await page.evaluate(()=>{
      const entries=document.querySelectorAll('script[type="module"][src="/bootstrap.mjs"]');
      const script=entries[0];
      return entries.length===1 && script.parentNode===document.head &&
        performance.getEntriesByName(script.src).length===1 && typeof window.render==='function' &&
        !performance.getEntriesByName(new URL('/agent-hub.js',location.href).href).length;
    }),'The shared Console loads its entry module once from the document head');
    await page.locator('#nav-toggle[aria-expanded="true"]').waitFor();
    await page.locator('#nav a[data-view="agent-hub"]').click();
    await page.locator(current('rooms')).waitFor();
    assert.deepEqual(await page.locator('.hub-step[data-hub-step]').allTextContents().then(labels=>labels.map(text=>text.trim())),['Rooms','Agents','Hub keys']);
    assert.match(page.url(),/#\/agent-hub/);
  });
  await check('An unused hub lists an honest empty room collection',async()=>{
    const listed=await call('agent.hub.console.rooms',{space:'private',limit:20});
    assert.deepEqual(listed.rooms,[]);
    await go('rooms');
    assert.match(await contents(),/no rooms|rooms.*appear|empty/i);
    assert.equal(await page.locator('[data-hub-room]').count(),0);
    await page.reload();
    await page.locator(current('rooms')).waitFor();
    await page.locator(ready).waitFor();
    assert.deepEqual(await page.evaluate(()=>{
      const files=['/agent-hub.js','/app.js','/glossary.js','/project-shell.js','/locales/manifest.json','/locales/en/agent-hub.json'];
      return files.map(file=>performance.getEntriesByName(new URL(file,location.href).href).length);
    }),[1,1,1,1,1,1],'Opening a room directly fetches each script and language file once');
    // Hold the interval between a browser address change and router dispatch
    // open while a real refresh finishes. A late reply must not undo the link.
    assert.ok(await page.evaluate(()=>{
      document.querySelector('[data-hub-step="rooms"]').click();
      history.pushState(history.state,'','#/agent-hub?step=connect');
      return !!document.querySelector('.hub-panel[aria-busy="true"]');
    }));
    await page.locator(ready).waitFor();
    assert.equal(new URL(page.url()).hash,'#/agent-hub?step=connect');
    await page.reload();
    await page.locator(current('connect')).waitFor();
    await page.locator(ready).waitFor();
    await go('rooms');
  });
  if(process.env.AGENT_HUB_FORMAL==='1')await check('Fresh formal first-run Agent hub before any key exists',async()=>{
    assert.equal((await call('agent.hub.settings.get')).current_key_created_at,null);
    await verifyAgentHubFormal({base,root,out,temporary,browser,cookieFor,firstRun:true});
  });
  await check('The local connection path explains socket access without requiring a key',async()=>{
    await openSetup();
    await page.locator('#hub-client').selectOption('local');
    assert.match(await contents(),/local|socket/i);
    assert.equal(await page.locator('[data-hub-secret]').count(),0);
    await page.locator('#hub-client').selectOption('remote');
    assert.match(await contents(),/Bearer|shared key|instance key|private key/i);
    assert.equal(await page.locator('[data-hub-secret]').count(),0);
    await page.keyboard.press('Escape');
  });
  await check('Copyable onboarding uses valid local syntax and distinguishes instance and agent credentials',async()=>{
    await page.context().grantPermissions(['clipboard-read','clipboard-write']);
    await openSetup();
    for(const client of ['local','remote','public']) {
      await page.locator('#hub-client').selectOption(client);
      await page.locator(action('copy-instructions')).click();
      await page.locator('.hub-notice').filter({hasText:/copied/i}).waitFor();
      const text=await page.evaluate(()=>navigator.clipboard.readText());
      assert.ok(!secrets.some(secret=>text.includes(secret)));
      if(client==='local') {
        assert.match(text,/devcoordinator2 call agent\.hub\.register --params /);
        assert.match(text,/agent\.hub\.send --params /);
        for(const command of text.split('\n').filter(line=>line.startsWith('devcoordinator2 call '))) {
          const match=command.match(/^devcoordinator2 call (agent\.hub\.[\w.]+) --params '(.*)'$/);
          assert.ok(match,'Every local example uses the real CLI syntax');JSON.parse(match[2]);
        }
      } else if(client==='remote') {
        assert.match(text,/Bearer/);assert.match(text,/instance key|shared (?:hub )?key/i);assert.match(text,/registration.token|agent.token|token.*register/i);
      }
      assert.match(text,/"members"\s*:\s*\[\s*"[^"\]]+"/);
      assert.match(text,/"kind"\s*:\s*"send"|agent\.hub\.send/);
      assert.match(text,/receive/);assert.match(text,/ack/);
      assert.doesNotMatch(text,/heartbeat every|register again/i);
    }
    await page.evaluate(()=>navigator.clipboard.writeText(''));
    await page.keyboard.press('Escape');
  });
  await check('Generate, copy and dismiss reveal a real instance key exactly once',async()=>{
    await page.setViewportSize({width:390,height:664});
    try {
    await go('key');
    const settings=await call('agent.hub.settings.get');
    assert.equal(settings.current_key_created_at,null);
    assert.equal(settings.key_name,null);
    await page.context().grantPermissions(['clipboard-read','clipboard-write']);
    await page.locator(action('generate-key')).scrollIntoViewIfNeeded();
    const scroll=await page.evaluate(()=>scrollY);
    firstKey=await revealKey('generate-key');
    await privateKeyCapture(firstKey,'initial-phone');
    assert.ok(await page.evaluate(position=>Math.abs(scrollY-position)<=8,scroll),'Initial phone reveal preserves document position');
    assert.equal(await page.evaluate(()=>document.activeElement?.id),'hub-key');
    assert.ok(firstKey.length>=32,'A key was generated');
    await page.locator(action('copy-key')).click();
    await page.locator('.hub-notice').filter({hasText:/copied/i}).waitFor();
    assert.ok(await page.evaluate(async expected=>(await navigator.clipboard.readText())===expected,firstKey),'Copy places the revealed key on the clipboard');
    await page.evaluate(()=>navigator.clipboard.writeText(''));
    const accepted=await remote({kind:'directory',space:'private'},firstKey);
    assert.equal(accepted.ok,true);
    await page.locator(action('dismiss-key')).click();
    assert.equal(await page.locator('[data-hub-key-value]').count(),0);
    assert.equal(await page.evaluate(()=>document.activeElement?.dataset.hubAction),'generate-key');
    await go('key');
    assert.equal(await page.locator('[data-hub-key-value]').count(),0);
    assert.ok(!(await contents()).includes(firstKey));
    const stored=JSON.stringify(await call('agent.hub.settings.get'));
    assert.ok(!stored.includes(firstKey));
    const browserStorage=await page.evaluate(()=>JSON.stringify({local:{...localStorage},session:{...sessionStorage}}));
    assert.ok(!browserStorage.includes(firstKey),'The one-time key is absent from browser storage');
    } finally {await page.setViewportSize({width:1440,height:900});}
  });
  await check('Renaming the shared key persists its label without changing private access',async()=>{
    await go('key');
    const before=await call('agent.hub.settings.get');
    assert.equal(before.key_name,'Shared hub key');
    const label=page.locator('[data-hub-key-name]');
    assert.equal((await label.innerText()).trim(),before.key_name);
    await page.locator(action('rename-key')).click();
    const input=page.locator('#hub-key-name');
    await fullyVisible('#hub-key-name');
    assert.ok(await input.evaluate(field=>field===document.activeElement));
    assert.equal(await input.inputValue(),before.key_name);
    await input.fill('Discard this change');
    await page.locator(action('cancel-name')).click();
    assert.equal((await call('agent.hub.settings.get')).revision,before.revision);
    await page.locator(action('rename-key')).click();
    assert.equal(await input.inputValue(),before.key_name);
    const save=page.locator(action('save-name'));
    for (const invalid of ['   ','R'.repeat(81)]) {
      await input.fill(invalid);
      if(await save.isEnabled())await save.click();
      assert.ok(await input.evaluate(field=>!field.validity.valid));
      assert.equal((await call('agent.hub.settings.get')).revision,before.revision);
    }
    await input.fill(`  ${keyName}  `);
    await save.click();
    await label.filter({hasText:keyName}).waitFor();
    await page.reload();
    await label.filter({hasText:keyName}).waitFor();
    const after=await call('agent.hub.settings.get');
    assert.equal(after.key_name,keyName);
    assert.equal(after.revision,before.revision+1);
    assert.equal(after.current_key_created_at,before.current_key_created_at);
    assert.equal(after.previous_key_expires_at,before.previous_key_expires_at);
    assert.equal((await remote({kind:'directory',space:'private'},firstKey)).ok,true);
    assert.equal(await page.locator('[data-hub-key-value]').count(),0);
    for(const operation of ['rename','rotate','revoke']){
      const stale=await request(`agent.hub.key.${operation}`,{expected_revision:before.revision,...(operation==='rename'?{name:'Stale label'}:{})});
      assert.equal(stale.error?.code,'configuration_conflict');
    }
    assert.equal((await call('agent.hub.settings.get')).revision,after.revision);
  });
  await check('An outdated key editor retains the draft until its owner refreshes and explicitly saves',async()=>{
    await go('key');
    const before=await call('agent.hub.settings.get');
    await page.locator(action('rename-key')).click();
    const input=page.locator('#hub-key-name');
    await input.fill(keyName);
    const competing='Other administrator'.padEnd(80,'X');
    await call('agent.hub.key.rename',{expected_revision:before.revision,name:competing});
    await page.locator(action('save-name')).click();
    await page.locator('.hub-error '+action('retry')).waitFor();
    assert.equal((await call('agent.hub.settings.get')).key_name,competing);
    assert.equal(await input.inputValue(),keyName);
    await page.locator(action('retry')).click();
    await page.locator('[data-hub-key-name]').filter({hasText:competing}).waitFor();
    assert.equal(await input.inputValue(),keyName);
    await page.locator(action('save-name')).click();
    await page.locator('[data-hub-key-name]').filter({hasText:keyName}).waitFor();
    assert.equal((await call('agent.hub.settings.get')).key_name,keyName);
  });
  await check('Phone rotation keeps keys private, preserves the overlap and returns focus without a page jump',async()=>{
    await page.setViewportSize({width:390,height:664});
    try {
    await go('key');
    const before=await call('agent.hub.settings.get');
    await page.locator(action('generate-key')).scrollIntoViewIfNeeded();
    const scroll=await page.evaluate(()=>scrollY);
    await page.locator(action('generate-key')).click();
    await page.locator('.hub-key-dialog[open] .hub-confirm').waitFor();
    assert.ok(await page.evaluate(position=>Math.abs(scrollY-position)<=8,scroll),'Confirmation remains at the current document position');
    await page.locator(action('cancel-rotate')).click();
    assert.equal((await call('agent.hub.settings.get')).revision,before.revision);
    await page.locator(action('generate-key')).click();
    secondKey=await revealKey('confirm-rotate');
    assert.ok(await page.evaluate(position=>Math.abs(scrollY-position)<=8,scroll),'Reveal remains at the current document position');
    await privateKeyCapture(secondKey,'rotated-phone');
    assert.ok(secondKey!==firstKey,'Rotation generates another key');
    assert.equal((await remote({kind:'directory',space:'private'},secondKey)).ok,true);
    assert.equal((await remote({kind:'directory',space:'private'},firstKey)).ok,true);
    const settings=await call('agent.hub.settings.get');
    assert.equal(settings.key_name,keyName);
    assert.ok(Math.abs(Date.parse(settings.previous_key_expires_at)-Date.parse(settings.current_key_created_at)-7*86400000)<1000);
    await go('connect');
    await go('key');
    assert.equal(await page.locator('[data-hub-key-value]').count(),0);
    assert.equal((await remote({kind:'directory',space:'private'},secondKey)).ok,true);
    await page.locator(action('generate-key')).click();await page.locator(action('confirm-rotate')).click();await page.locator('[data-hub-key-value]').waitFor();
    currentKey=retainSecret(await page.locator('[data-hub-key-value]').inputValue());
    await page.keyboard.press('Escape');
    await page.locator('.hub-key-dialog[open]').waitFor({state:'detached'});
    assert.equal(await page.locator('[data-hub-key-value]').count(),0);
    assert.equal(await page.evaluate(()=>document.activeElement?.dataset.hubAction),'generate-key');
    assert.equal((await remote({kind:'directory',space:'private'},currentKey)).ok,true);
    assert.equal((await remote({kind:'directory',space:'private'},firstKey)).ok,false);
    } finally {await page.setViewportSize({width:1440,height:900});}
  });
  await check('Viewer access cannot create keys, change public settings or moderate rooms',async()=>{
    for(const [operation,params] of [
      ['agent.hub.key.rotate',{expected_revision:0}],
      ['agent.hub.key.rename',{expected_revision:0,name:'Forbidden label'}],
      ['agent.hub.key.revoke',{expected_revision:0}],
      ['agent.hub.settings.set',{expected_revision:0,public_enabled:true,public_paused:false}],
      ['agent.hub.admin.room.remove',{room_id:'h0000000000000000'}],
    ]){const result=await request(operation,params,'viewer@example.test');assert.equal(result.ok,false);assert.equal(result.error.code,'permission_denied');}
    const viewer=await browser.newContext({viewport:{width:390,height:844}});
    try {
      await viewer.addCookies([cookieFor('viewer@example.test')]);const tab=await viewer.newPage();
      await tab.goto(`${base}#/agent-hub?step=key`);await tab.locator(ready).waitFor();
      await tab.locator(current('key')).waitFor();
      if(await tab.locator(action('public-settings')+':enabled').count())await tab.locator(action('public-settings')).click();
      for(const name of ['generate-key','rename-key','revoke-key','enable','pause','resume','disable']){
        assert.equal(await tab.locator(`${action(name)}:enabled`).count(),0);
      }
      assert.equal(await tab.locator('[data-hub-secret]').count(),0);
    } finally {await viewer.close();}
  });
  await check('Public registration is unavailable until the administrator enables it',async()=>{
    const blocked=await remote({kind:'register',space:'public',display_name:'Public boundary probe'});
    assert.equal(blocked.ok,false);assert.equal(blocked.error.code,'hub_disabled');
    await go('key');
    await page.locator(action('public-settings')).click();
    await page.locator(action('enable')).click();
    await page.locator(`${action('pause')}:not([disabled])`).waitFor();
    assert.equal((await call('agent.hub.settings.get')).public_enabled,true);
  });
  await check('Real agents and rooms prepare isolated private and public journeys',async()=>{
    sender=await register('Build agent');recipient=await register('Review agent');expired=await register('Expired agent');
    await call('fixture.hub.lease',{agent_id:expired.agent.agent_id,expired:true},null);
    const registered=await remote({kind:'register',space:'public',display_name:'Public collaborator',current_subject:'Review public work'});
    assert.equal(registered.ok,true);publicAgent=registered.data;retainSecret(publicAgent.token);
    await call('fixture.hub.lease',{agent_id:publicAgent.agent.agent_id},null);
    room=await call('agent.hub.room.create',{auth:auth(sender),space:'private',name:'Release handoff',members:[recipient.agent.agent_id]},null);
    emptyRoom=await call('agent.hub.room.create',{auth:auth(sender),space:'private',name:'Empty review room',members:[]},null);
    zeroRoom=await call('agent.hub.room.create',{auth:auth(sender),space:'private',name:'No recipients',members:[]},null);
    const created=await remote({kind:'room_create',auth:auth(publicAgent),space:'public',name:'Public collaboration',members:[]});
    assert.equal(created.ok,true);publicRoom=created.data;
    const text=Buffer.from('This attachment is safe fixture text.\n<script>window.hubUnsafe=true</script>');
    const upload=await call('agent.hub.upload.start',{auth:auth(sender),request_key:'browser-fixture-file',name:'handoff.txt',content_type:'text/plain',byte_size:text.length,sha256:createHash('sha256').update(text).digest('hex')},null);
    await call('agent.hub.upload.chunk',{auth:auth(sender),upload_id:upload.upload_id,offset:0,data_base64:text.toString('base64')},null);
    const pdf=fixturePdf();
    const pdfUpload=await call('agent.hub.upload.start',{auth:auth(sender),request_key:'browser-fixture-pdf',name:'handoff.pdf',content_type:'application/pdf',byte_size:pdf.length,sha256:createHash('sha256').update(pdf).digest('hex')},null);
    await call('agent.hub.upload.chunk',{auth:auth(sender),upload_id:pdfUpload.upload_id,offset:0,data_base64:pdf.toString('base64')},null);
    const png=Buffer.from(await page.evaluate(()=>{
      const canvas=document.createElement('canvas');canvas.width=640;canvas.height=360;const context=canvas.getContext('2d');
      context.fillStyle='#e8f2ff';context.fillRect(0,0,640,360);context.fillStyle='#234c79';context.fillRect(48,64,180,180);context.fillRect(412,64,180,180);context.fillRect(228,148,184,12);
      context.font='24px sans-serif';context.fillText('Safe fixture diagram',48,310);return canvas.toDataURL('image/png').split(',')[1];
    }),'base64');
    const imageUpload=await call('agent.hub.upload.start',{auth:auth(sender),request_key:'browser-fixture-png',name:'handoff-diagram.png',content_type:'image/png',byte_size:png.length,sha256:createHash('sha256').update(png).digest('hex')},null);
    await call('agent.hub.upload.chunk',{auth:auth(sender),upload_id:imageUpload.upload_id,offset:0,data_base64:png.toString('base64')},null);
    fileMessage=await call('agent.hub.send',{auth:auth(sender),room_id:room.room_id,body:'Please inspect the attached handoff notes.',attachments:[upload.upload_id,pdfUpload.upload_id,imageUpload.upload_id]},null);
    ackedMessage=await call('agent.hub.send',{auth:auth(sender),room_id:room.room_id,body:'Acknowledged handoff fixture.',attachments:[]},null);
    const deliveries=await call('agent.hub.receive',{auth:auth(recipient),room_id:room.room_id},null);
    await call('agent.hub.ack',{auth:auth(recipient),delivery_ids:[deliveries.deliveries.find(row=>row.message.message_id===ackedMessage.message_id).delivery_id]},null);
    pendingMessage=await call('agent.hub.send',{auth:auth(sender),room_id:room.room_id,body:'Pending handoff fixture.',attachments:[]},null);
    await call('agent.hub.send',{auth:auth(sender),room_id:zeroRoom.room_id,body:'Stored without recipient fixture.',attachments:[]},null);
    const sent=await remote({kind:'send',auth:auth(publicAgent),room_id:publicRoom.room_id,body:'Public message fixture.',attachments:[]});assert.equal(sent.ok,true);
  });
  await check('An idle registered agent can return without a heartbeat and keep its room access',async()=>{
    await call('fixture.hub.lease',{agent_id:expired.agent.agent_id,expired:true},null);
    const idleRoom=await call('agent.hub.room.create',{auth:auth(sender),space:'private',name:'Idle return fixture',members:[expired.agent.agent_id]},null);
    await call('agent.hub.directory',{space:'private',limit:50},null);
    const sent=await call('agent.hub.send',{auth:auth(sender),room_id:idleRoom.room_id,body:'Idle return fixture message.',attachments:[]},null);
    const received=await call('agent.hub.receive',{auth:auth(expired),room_id:idleRoom.room_id},null);
    assert.equal(received.deliveries.find(row=>row.message.message_id===sent.message_id)?.message.body,'Idle return fixture message.');
    const reply=await call('agent.hub.send',{auth:auth(expired),room_id:idleRoom.room_id,body:'Idle return fixture reply.',attachments:[]},null);
    assert.equal(reply.body,'Idle return fixture reply.');
    await call('agent.hub.admin.room.remove',{room_id:idleRoom.room_id},null);
  });
  await check('Agents can be found by name with recent and idle presence and no private transport secrets',async()=>{
    await go('connect');
    const directory=await call('agent.hub.console.directory',{space:'private',limit:50});
    assert.equal(directory.agents.find(row=>row.agent_id===expired.agent.agent_id).state,'expired');
    assert.equal(directory.agents.find(row=>row.agent_id===sender.agent.agent_id).state,'active');
    assert.ok(!secrets.some(secret=>JSON.stringify(directory).includes(secret)));
    const active=page.locator(`[data-hub-agent="${sender.agent.agent_id}"]`);
    const idle=page.locator(`[data-hub-agent="${expired.agent.agent_id}"]`);
    assert.match(await active.locator('.hub-presence.is-active').innerText(),/recent/i);
    assert.match(await idle.locator('.hub-presence').innerText(),/idle/i);
    assert.match(await page.locator('[data-hub-recent]').innerText(), /2 of 3 seen/);
    assert.ok(await page.locator('[data-hub-agent]').first().locator('.hub-presence.is-active').isVisible());
    const search=page.locator('#hub-agent-search');
    await search.fill('eXPirED');
    await active.waitFor({state:'detached'});
    assert.ok(await idle.isVisible());
    await search.fill('Build agent');
    await active.waitFor();
    assert.equal(await idle.count(),0);
    await search.fill('No matching agent');
    assert.equal(await page.locator('[data-hub-agent]').count(),0);
    await search.clear();
    await idle.waitFor();
    assert.equal(await page.locator('[data-hub-agent]').count(),3);
    await page.locator('#hub-space[role="switch"][aria-checked="false"]').click();
    await page.locator(`[data-hub-agent="${publicAgent.agent.agent_id}"]`).waitFor();
    assert.equal(await active.count(),0);
    assert.equal(await idle.count(),0);
    const text=await contents();
    assert.ok(!secrets.some(secret=>text.includes(secret)));
  });
  await check('Selecting an actual empty room keeps its no-message result truthful',async()=>{
    await page.goto(`${base}#/agent-hub?step=rooms&space=private&room=${publicRoom.room_id}`);
    await page.locator('.hub-error').filter({hasText:/unavailable in this space/i}).waitFor();
    assert.doesNotMatch(await contents(),/Public message fixture/);
    assert.equal(await page.locator('#hub-reply').count(),0);
    assert.equal(await page.locator('[data-hub-room]').count(),3);
    await selectRoom(emptyRoom);
    await page.locator('.hub-conversation .hub-empty').filter({hasText:/no messages/i}).waitFor();
    assert.match(await contents(),/no messages|empty|no deliveries/i);
    assert.equal(await page.locator('[data-hub-delivery]').count(),0);
  });
  await check('An admitted viewer reads and replies while administrator controls stay unavailable',async()=>{
    const context=await browser.newContext({viewport:{width:1487,height:1058}});
    try {
      await context.addCookies([cookieFor('viewer@example.test')]);const tab=await context.newPage();
      await tab.goto(`${base}#/agent-hub?step=delivery&room=${room.room_id}`);
      await tab.locator(`[data-hub-delivery="${fileMessage.message_id}"]`).waitFor();
      await tab.locator(current('rooms')).waitFor();
      assert.ok(await tab.evaluate(()=>{
        const [rooms]=performance.getEntriesByName(new URL('/api/v3/agent.hub.console.rooms',location.href).href);
        const [messages]=performance.getEntriesByName(new URL('/api/v3/agent.hub.console.receive',location.href).href);
        return messages.startTime<=rooms.responseEnd;
      }),'A room link starts reading its history alongside the room list');
      assert.ok(await tab.locator(action('send')).isDisabled());
      await tab.locator(action('room-details')).click();
      await tab.locator('dialog[open]').waitFor();
      assert.equal(await tab.locator(`${action('remove-room')}:enabled`).count(),0);
      await tab.locator(action('close-details')).click();
      await tab.locator(messageRow(fileMessage)).locator('[data-hub-receipt]').click();
      await tab.locator('dialog[open]').waitFor();
      assert.equal(await tab.locator('[data-hub-action^="remove-"]:not([disabled])').count(),0);
      await tab.locator(action('close-details')).click();
      assert.equal(await tab.locator('.hub-error').count(),0);
      const read=await request('agent.hub.console.receive',{space:'private',room_id:room.room_id},'viewer@example.test');assert.equal(read.ok,true);
      await tab.locator('#hub-reply').fill('Viewer reply from the isolated browser fixture.');await tab.locator(action('send')).click();
      await tab.locator('.hub-message-body').filter({hasText:'Viewer reply from the isolated browser fixture.'}).waitFor();
      assert.ok((await call('agent.hub.console.receive',{space:'private',room_id:room.room_id})).deliveries.some(row=>row.message.body==='Viewer reply from the isolated browser fixture.'));
    } finally {await context.close();}
  });
  await check('Private and public Console collections and remote discovery remain isolated',async()=>{
    await go();
    await page.locator('#hub-space[role="switch"][aria-checked="false"]').click();
    await page.locator('#hub-space[aria-checked="true"]').waitFor();
    await page.locator(`[data-hub-room="${publicRoom.room_id}"]`).waitFor();
    assert.equal(await page.locator(`[data-hub-room="${room.room_id}"]`).count(),0);
    assert.ok(!(await contents()).includes('Build agent'));
    const publicDirectory=await remote({kind:'directory',space:'public'});assert.equal(publicDirectory.ok,true);
    assert.ok(publicDirectory.data.agents.every(row=>row.space==='public'));
    const privateDirectory=await remote({kind:'directory',space:'private'});assert.equal(privateDirectory.ok,false);
    for(const [operation,params] of [
      ['agent.hub.console.receive',{space:'public',room_id:room.room_id}],
      ['agent.hub.console.file',{space:'public',room_id:room.room_id,file_id:fileMessage.attachments[0].attachment_id}],
      ['agent.hub.console.send',{space:'public',room_id:room.room_id,body:'Wrong space'}],
    ])assert.equal((await request(operation,params)).ok,false);
  });
  await check('Delivery status reflects persisted recipient receipts including zero recipients',async()=>{
    const delivered=await call('agent.hub.console.receive',{space:'private',room_id:room.room_id});
    assert.deepEqual(delivered.deliveries.find(row=>row.message.message_id===ackedMessage.message_id).receipt_counts,{recipients:1,acknowledged:1});
    assert.deepEqual(delivered.deliveries.find(row=>row.message.message_id===pendingMessage.message_id).receipt_counts,{recipients:1,acknowledged:0});
    const noRecipients=await call('agent.hub.console.receive',{space:'private',room_id:zeroRoom.room_id});
    assert.deepEqual(noRecipients.deliveries[0].receipt_counts,{recipients:0,acknowledged:0});assert.equal(noRecipients.deliveries[0].acknowledged,false);
    await go('delivery',`&room=${room.room_id}`);
    await page.locator(`[data-hub-delivery="${ackedMessage.message_id}"]`).waitFor();
    for(const [message,status,summary] of [[ackedMessage,'complete','Acknowledged by 1 of 1'],[pendingMessage,'pending','Acknowledged by 0 of 1']]){
      const receipt=page.locator(messageRow(message)).locator('[data-hub-receipt]');
      assert.equal(await receipt.getAttribute('data-status'),status);
      assert.ok((await receipt.innerText()).includes(summary));
    }
    await go('delivery',`&room=${zeroRoom.room_id}`);
    assert.match(await page.locator('[data-hub-receipt][data-status="none"]').innerText(),/no (?:agent )?recipients/i);
  });
  await check('Agent setup and room details open the command reference and restore context',async()=>{
    try {
      for(const width of [390,1487]) {
        await page.setViewportSize({width,height:width===390?664:1058});
        for(const origin of ['connect','room']) {
          if(origin==='connect')await openSetup();
          else {await go('rooms',`&room=${room.room_id}`);await openRoomDetails();}
          await page.locator(action('open-commands')).scrollIntoViewIfNeeded();
          const scroll=await page.evaluate(()=>scrollY);
          await page.locator(action('open-commands')).click();
          await page.locator('.hub-commands-dialog[open]').waitFor();
          await fullyVisible('#hub-commands-title');
          await fullyVisible('.hub-commands-dialog .hub-instruction:first-child pre');
          assert.ok(await page.evaluate(position=>Math.abs(scrollY-position)<=8,scroll),'Command dialog preserves document position');
          assert.ok(await page.locator('.hub-commands-dialog').evaluate(element=>element.contains(document.activeElement)));
          if(origin==='connect')await page.keyboard.press('Escape');
          else await page.locator(action('close-commands')).click();
          await page.locator('dialog[open] '+action('open-commands')).waitFor();
          assert.equal(await page.evaluate(()=>document.activeElement?.dataset.hubAction),'open-commands');
          await page.locator(action('close-details')).click();
          assert.equal(await page.evaluate(()=>document.activeElement?.dataset.hubAction),origin==='connect'?'connect-agent':'room-details');
        }
      }
    } finally {await page.setViewportSize({width:1440,height:900});}
  });
  await check('On a phone, the list opens a thread with visible latest receipt, composer and back control',async()=>{
    await page.setViewportSize({width:390,height:664});
    try {
      await go();
      await fullyVisible('[data-hub-room]');
      await selectRoom(room);
      await fullyVisible(action('back'));
      await page.locator(action('back')).click();
      await fullyVisible('#hub-room-search');
      await selectRoom(emptyRoom);
      await fullyVisible('.hub-conversation .hub-empty');
      for(const selected of [room,zeroRoom,publicRoom]) {
        await go('delivery',`&room=${selected.room_id}${selected===publicRoom?'&space=public':''}`);
        await fullyVisible('.hub-room-heading h2');
        await fullyVisible('[data-hub-message]:last-of-type [data-hub-receipt]');
        await fullyVisible('#hub-reply');
        assert.equal(await page.locator('#hub-space').getAttribute('aria-checked'),String(selected===publicRoom));
      }
    } finally {await page.setViewportSize({width:1440,height:900});}
  });
  await check('Attachment preview treats text as text and download returns verified bytes',async()=>{
    await go('delivery',`&room=${room.room_id}`);
    const row=page.locator(`[data-hub-delivery="${fileMessage.message_id}"]`);await row.waitFor();
    await row.locator(action('preview')).first().click();
    await page.locator('.hub-preview pre').waitFor();
    assert.match(await page.locator('.hub-preview pre').innerText(),/<script>/);
    assert.equal(await page.evaluate(()=>window.hubUnsafe),undefined);
    await page.locator(action('close-preview')).click();
    const downloadPromise=page.waitForEvent('download');await row.locator(action('download')).first().click();const download=await downloadPromise;
    assert.equal(download.suggestedFilename(),'handoff.txt');
    const bytes=await fs.readFile(await download.path());
    assert.equal(createHash('sha256').update(bytes).digest('hex'),fileMessage.attachments[0].sha256);
    await download.delete();
  });
  await check('PDF preview loads its real module and worker and renders verified attachment bytes',async()=>{
    const pdfModule=await page.request.get(new URL('/vendor/pdfjs/pdf.min.mjs',base).href);assert.equal(pdfModule.status(),200);assert.match(pdfModule.headers()['content-type'],/javascript/);
    const worker=await page.request.get(new URL('/vendor/pdfjs/pdf.worker.min.mjs',base).href);assert.equal(worker.status(),200);assert.match(worker.headers()['content-type'],/javascript/);
    await page.locator(`[data-hub-delivery="${fileMessage.message_id}"]`).locator(action('preview')).nth(1).click();
    try {await page.locator('.hub-preview canvas').waitFor();}
    catch(error) {
      const diagnostic=await page.evaluate(async bytes=>{
        try {
          const pdf=await import('/vendor/pdfjs/pdf.min.mjs');pdf.GlobalWorkerOptions.workerSrc='/vendor/pdfjs/pdf.worker.min.mjs';
          const task=pdf.getDocument({data:new Uint8Array(bytes),isEvalSupported:false,enableXfa:false}),document=await task.promise;
          const page=await document.getPage(1),viewport=page.getViewport({scale:1}),canvas=window.document.createElement('canvas');canvas.width=viewport.width;canvas.height=viewport.height;
          await page.render({canvasContext:canvas.getContext('2d'),viewport}).promise;await task.destroy();
          return {independentFixtureRender:'passed',width:canvas.width,height:canvas.height};
        } catch(error) {return {independentFixtureRender:'failed',name:error.name,message:error.message};}
      },[...fixturePdf()]);
      await fs.writeFile(path.join(out,'pdf-preview-diagnostic.json'),JSON.stringify(diagnostic,null,2));throw error;
    }
    assert.ok(await page.locator('.hub-preview canvas').evaluate(canvas=>canvas.width>0&&canvas.height>0));
    await page.locator(action('close-preview')).click();
  });
  await check('PNG preview decodes the real attachment and download preserves its SHA-256',async()=>{
    const row=page.locator(`[data-hub-delivery="${fileMessage.message_id}"]`);
    await row.locator(action('preview')).nth(2).click();
    await page.waitForFunction(()=>{const image=document.querySelector('.hub-preview img');return image?.complete&&image.naturalWidth===640&&image.naturalHeight===360;});
    await page.locator(action('close-preview')).click();
    const downloadPromise=page.waitForEvent('download');await row.locator(action('download')).nth(2).click();const download=await downloadPromise;
    assert.equal(download.suggestedFilename(),'handoff-diagram.png');
    const bytes=await fs.readFile(await download.path());assert.equal(createHash('sha256').update(bytes).digest('hex'),fileMessage.attachments[2].sha256);await download.delete();
  });
  await check('Human reply reaches the real room, survives refresh and is acknowledged by a recipient',async()=>{
    await go('rooms',`&room=${room.room_id}`);
    await page.locator('#hub-reply').fill('Human approval from the browser fixture.');await page.locator(action('send')).click();
    const body=page.locator('.hub-message-body').filter({hasText:'Human approval from the browser fixture.'});
    await body.waitFor();
    await page.locator(`${roomButton(room)} .hub-preview-text`).filter({hasText:'Human approval from the browser fixture.'}).waitFor();
    assert.equal(await page.locator('#hub-reply').inputValue(),'');
    let stored=await call('agent.hub.console.receive',{space:'private',room_id:room.room_id});
    const human=stored.deliveries.find(row=>row.message.body==='Human approval from the browser fixture.');assert.ok(human);
    await page.reload();await body.waitFor();
    const inbox=await call('agent.hub.receive',{auth:auth(recipient),room_id:room.room_id},null);
    const delivery=inbox.deliveries.find(row=>row.message.message_id===human.message.message_id);assert.ok(delivery);
    await call('agent.hub.ack',{auth:auth(recipient),delivery_ids:[delivery.delivery_id]},null);
    await openRoomDetails();
    await page.locator(action('refresh')).click();
    const receipt=page.locator(messageRow(human.message)).locator('[data-hub-receipt][data-status="partial"]');
    await receipt.waitFor();
    assert.match(await receipt.innerText(),/Acknowledged by 1 of 2/);
    stored=await call('agent.hub.console.receive',{space:'private',room_id:room.room_id});assert.equal(stored.deliveries.find(row=>row.message.message_id===human.message.message_id).receipt_counts.acknowledged,1);
  });
  await check('Retrying after a lost response delivers one message and clears the draft only after confirmation',async()=>{
    await go('rooms',`&room=${room.room_id}`);
    const draft='The edge connection dropped after this message was saved.';
    const field=page.locator('#hub-reply');
    const stored=async()=> (await call('agent.hub.console.receive',{space:'private',room_id:room.room_id})).deliveries
      .filter(row=>row.message.body===draft).map(row=>row.message.message_id);
    await field.fill(draft);
    try {
      setLoseSendReply(true);
      await field.press('Enter');
      await page.locator('.hub-error[role="alert"]').waitFor();
    } finally {setLoseSendReply(false);}
    const first=await stored();
    assert.equal(first.length,1);
    assert.equal(await field.inputValue(),draft);
    await page.locator(action('send')).click();
    await page.locator('.hub-message-body').filter({hasText:draft}).waitFor();
    assert.equal(await field.inputValue(),'');
    assert.deepEqual(await stored(),first);
    const inbox=await call('agent.hub.receive',{auth:auth(recipient),room_id:room.room_id},null);
    assert.equal(inbox.deliveries.filter(row=>row.message.body===draft).length,1);
  });
  await check('The latest 50 messages open at the bottom, and earlier history loads in chronological order without gaps',async()=>{
    archive=await call('agent.hub.room.create',{auth:auth(sender),space:'private',name:'Migration progress',members:[recipient.agent.agent_id]},null);
    const messages=[];
    for(let i=1;i<=53;i++){
      messages.push(await call('agent.hub.send',{auth:auth(sender),room_id:archive.room_id,body:`Migration batch ${i} passed.`,attachments:[]},null));
    }
    const query={space:'private',room_id:archive.room_id,newest_first:true,limit:50};
    const latest=await call('agent.hub.console.receive',query);
    const earlier=await call('agent.hub.console.receive',{...query,after:latest.next});
    assert.equal(latest.deliveries.length,50);
    assert.equal(earlier.deliveries.length,3);
    assert.equal(earlier.next,null);
    assert.deepEqual([...latest.deliveries,...earlier.deliveries].map(row=>row.message.message_id).reverse(),messages.map(message=>message.message_id));
    await go('rooms',`&room=${archive.room_id}`);
    const rows=page.locator('.hub-messages [data-hub-message]');
    const ids=()=>rows.evaluateAll(items=>items.map(row=>row.dataset.hubMessage));
    assert.deepEqual(await ids(),messages.slice(-50).map(message=>message.message_id));
    await fullyVisible(messageRow(messages.at(-1)));
    await fullyVisible('#hub-reply');
    await page.locator('#hub-reply').fill('Keep this draft while reading.');
    const more=page.locator(action('more-messages'));
    await more.click();
    await page.locator(messageRow(messages[0])).waitFor();
    assert.deepEqual(await ids(),messages.map(message=>message.message_id));
    assert.equal(await more.count(),0);
    assert.equal(await page.locator('#hub-reply').inputValue(),'Keep this draft while reading.');
    await fullyVisible('#hub-reply');
    await page.locator('#hub-reply').clear();
  });
  await check('Room search includes later pages and orders recent messages above quiet rooms',async()=>{
    const temporaryRooms=[];
    try {
      // The service caps pages at 100. Exercise the next cursor even if the UI requests that maximum.
      for(let index=0;index<101;index++){
        const name=index===100?'End of collection':`Room history ${index+1}`;
        temporaryRooms.push(await call('agent.hub.room.create',{auth:auth(sender),space:'private',name,members:[]},null));
      }
      const last=temporaryRooms.at(-1);
      const newest=await call('agent.hub.send',{auth:auth(sender),room_id:last.room_id,body:'The final room has a new message.',attachments:[]},null);
      await go();
      const rooms=page.locator('.hub-room-scroll > [data-hub-room]');
      await page.locator(roomButton(last)).waitFor();
      assert.equal(await rooms.count(),105);
      assert.equal(await rooms.first().getAttribute('data-hub-room'),last.room_id);
      assert.equal((await rooms.first().locator('.hub-preview-text').innerText()).trim(),newest.body);
      await fullyVisible(roomButton(last));
      const search=page.locator('#hub-room-search');
      await search.fill('END of collection');
      assert.equal(await rooms.count(),1);
      await selectRoom(last);
      await page.locator(messageRow(newest)).waitFor();
      await search.fill('Nothing by this name');
      await rooms.first().waitFor({state:'detached'});
      await search.clear();
      assert.equal(await rooms.count(),105);
      await selectRoom(archive);
      assert.equal(await page.locator(messageRow(newest)).count(),0);
    } finally {
      for(const row of temporaryRooms)await call('agent.hub.admin.room.remove',{room_id:row.room_id},null);
    }
  });
  await check('Administrator moderation removes only the selected fixture message, room and agent',async()=>{
    const disposable=await register('Disposable moderation agent');
    const extra=await call('agent.hub.room.create',{auth:auth(sender),space:'private',name:'Disposable moderation room',members:[]},null);
    const message=await call('agent.hub.send',{auth:auth(sender),room_id:extra.room_id,body:'Disposable moderation message.',attachments:[]},null);
    await go('delivery',`&room=${extra.room_id}`);
    await page.locator(messageRow(message)).locator(action('message-details')).click();
    await page.locator('dialog[open] '+action('remove-message')).click();
    await page.locator(`[data-hub-delivery="${message.message_id}"]`).waitFor({state:'detached'});
    assert.equal((await call('agent.hub.console.receive',{space:'private',room_id:extra.room_id})).deliveries.length,0);
    await openRoomDetails();
    await page.locator(action('remove-room')).click();
    await page.locator(`[data-hub-room="${extra.room_id}"]`).waitFor({state:'detached'});
    await go('connect');
    await page.locator(`[data-hub-agent="${disposable.agent.agent_id}"]`).locator(action('remove-agent')).click();
    await page.locator(`[data-hub-agent="${disposable.agent.agent_id}"]`).waitFor({state:'detached'});
    const remaining=(await call('agent.hub.console.rooms',{space:'private'})).rooms;
    assert.ok(remaining.some(row=>row.room_id===room.room_id)&&!remaining.some(row=>row.room_id===extra.room_id));
    const agents=(await call('agent.hub.console.directory',{space:'private'})).agents;
    assert.ok(agents.some(row=>row.agent_id===sender.agent.agent_id)&&!agents.some(row=>row.agent_id===disposable.agent.agent_id));
    await go('delivery',`&room=${room.room_id}`);
  });
  await check('Pausing public access blocks new remote work while retained Console history remains readable',async()=>{
    const original=await call('agent.hub.settings.get');
    try {
      await verifyPublicPause();
    } finally {
      // A failure in a temporary browser context must not leave the shared
      // fixture paused for independent key and rendering checks.
      const current=await call('agent.hub.settings.get');
      if(current.public_enabled!==original.public_enabled||current.public_paused!==original.public_paused){
        await call('agent.hub.settings.set',{
          expected_revision:current.revision,
          public_enabled:original.public_enabled,
          public_paused:original.public_paused,
        });
      }
    }
  });
  async function verifyPublicPause(){
    await go('key');await page.locator(action('public-settings')).click();await page.locator(action('pause')).click();
    await page.locator(`${action('resume')}:not([disabled])`).waitFor();
    assert.equal((await call('agent.hub.settings.get')).public_paused,true);
    assert.equal((await remote({kind:'directory',space:'public'})).ok,false);
    assert.ok((await call('agent.hub.console.rooms',{space:'public'})).rooms.some(row=>row.room_id===publicRoom.room_id));
    for(const identity of ['owner@example.test','viewer@example.test']) {
      const context=await browser.newContext();
      try {
        await context.addCookies([cookieFor(identity)]);const tab=await context.newPage();
        await tab.goto(`${base}#/agent-hub?step=delivery&space=public&room=${publicRoom.room_id}`);
        await tab.locator(ready).waitFor();
        await tab.locator('#hub-space[aria-checked="true"]').waitFor();
        await tab.locator('.hub-message-body').filter({hasText:'Public message fixture.'}).waitFor();
        assert.ok(await tab.locator('#hub-reply').isDisabled());
        assert.equal(await tab.locator(`${action('send')}:not([disabled])`).count(),0);
        const denied=await request('agent.hub.console.send',{space:'public',room_id:publicRoom.room_id,body:'Paused public reply'},identity);assert.equal(denied.ok,false);assert.equal(denied.error.code,'hub_disabled');
      } finally {await context.close();}
    }
    await page.locator(action('resume')).click();
    await page.locator(`${action('pause')}:not([disabled])`).waitFor();
    await page.locator(action('disable')).click();
    await page.locator(`${action('enable')}:not([disabled])`).waitFor();
    assert.equal((await call('agent.hub.settings.get')).public_enabled,false);
    assert.equal((await remote({kind:'directory',space:'public'})).ok,false);
    assert.ok((await call('agent.hub.console.receive',{space:'public',room_id:publicRoom.room_id})).deliveries.length>0);
    await page.locator(action('enable')).click();
    await page.locator(`${action('pause')}:not([disabled])`).waitFor();
  }
  await check('Room history and key metadata survive reconnecting a new candidate authority to PostgreSQL',async()=>{
    await call('fixture.hub.reopen',{},null);
    assert.ok((await call('agent.hub.console.rooms',{space:'private'})).rooms.some(row=>row.room_id===room.room_id));
    assert.equal((await remote({kind:'directory',space:'private'},secondKey)).ok,true);
    assert.equal((await call('agent.hub.settings.get')).key_name,keyName);
    await go('delivery',`&room=${room.room_id}`);await page.locator('.hub-message-body').filter({hasText:'Human approval from the browser fixture.'}).waitFor();
    assert.equal(await page.locator('[data-hub-secret]').count(),0);
  });
  await check('A failed refresh reports the unavailable server and recovers through Retry',async()=>{
    await go('rooms',`&room=${room.room_id}`);
    await openRoomDetails();
    try {
      setOffline(true);await page.locator(action('refresh')).click();
      await page.locator('.hub-error[role="alert"]').filter({hasText:/unavailable|failed|try again|could not/i}).waitFor();
    } finally {setOffline(false);}
    await page.locator(action('retry')).click();
    await page.locator('.hub-error').waitFor({state:'detached'});
    await page.locator('.hub-message-body').filter({hasText:'Human approval from the browser fixture.'}).waitFor();
    assert.equal(await page.locator('[data-hub-secret]').count(),0);
  });
  await check('Revoking the shared key stops both remote credentials immediately while public and local access survive',async()=>{
    const privateDirectory={kind:'directory',space:'private'};
    await go('key');
    const before=await call('agent.hub.settings.get');
    assert.equal(before.key_name,keyName);
    for(const key of [secondKey,currentKey])assert.equal((await remote(privateDirectory,key)).ok,true);
    await page.locator(action('revoke-key')).click();
    await fullyVisible(action('cancel-revoke'));
    await page.locator(action('cancel-revoke')).click();
    assert.equal((await call('agent.hub.settings.get')).revision,before.revision);
    await page.locator(action('revoke-key')).click();
    await page.locator(action('confirm-revoke')).click();
    await page.locator(action('revoke-key')).waitFor({state:'detached'});
    await page.reload();
    await page.locator(`${ready} ${action('generate-key')}:enabled`).waitFor();
    const after=await call('agent.hub.settings.get');
    assert.equal(after.revision,before.revision+1);
    for(const field of ['key_name','current_key_created_at','previous_key_expires_at'])assert.equal(after[field],null);
    assert.equal(after.public_enabled,true);
    assert.equal(after.public_paused,false);
    assert.equal(await page.locator('[data-hub-secret]').count(),0);
    assert.equal(await page.locator(action('rename-key')+':enabled').count(),0);
    for(const key of [secondKey,currentKey]){
      const denied=await remote(privateDirectory,key);
      assert.equal(denied.ok,false);
      assert.equal(denied.error.code,'permission_denied');
    }
    assert.equal((await remote({kind:'directory',space:'public'})).ok,true);
    const local=await call('agent.hub.receive',{auth:auth(recipient),room_id:room.room_id},null);
    assert.ok(local.deliveries.some(row=>row.message.message_id===fileMessage.message_id));
    await page.locator(action('generate-key')).click();
    await page.locator('[data-hub-key-value]').waitFor();
    const replacement=retainSecret(await page.locator('[data-hub-key-value]').inputValue());
    await privateKeyCapture(replacement,'replacement');
    await page.locator(action('dismiss-key')).click();
    assert.equal((await remote(privateDirectory,replacement)).ok,true);
    for(const key of [secondKey,currentKey])assert.equal((await remote(privateDirectory,key)).ok,false);
  });
  await check('The selected split inbox shows 27 real rooms, a PDF and two acknowledgements from four members',async()=>{
    const mira=await register('Mira'),scout=await register('Scout');
    const createRoom=(name,members=[])=>call('agent.hub.room.create',{
      auth:auth(mira),space:'private',name,members:members.map(member=>member.agent.agent_id),
    },null);
    const post=(agent,target,body,attachments=[])=>call('agent.hub.send',{auth:auth(agent),room_id:target.room_id,body,attachments},null);
    for(let i=1;i<=16;i++)await createRoom(`Previous review ${i}`);
    for(const [name,body,group] of [
      ['Edge rollout','Staged rollout is complete.',false],
      ['Nightly runs','Last run passed all checks.',true],
      ['Docs review','Added notes to the setup steps.',false],
      ['Data import','Import completed successfully.',true],
      ['Console design','Updated the spacing and states.',false],
      ['Build queue','Next run is queued for 11:00.',true],
    ])await post(mira,await createRoom(name,group?[scout]:[scout,sender]),body);
    referenceRoom=await createRoom('Release checks',[scout,sender,recipient]);
    await post(mira,referenceRoom,'The build is ready. Can we run the browser checks?');
    await post(scout,referenceRoom,'On it. I’ll check desktop and mobile.');
    const query={space:'private',room_id:referenceRoom.room_id};
    partialMessage=await call('agent.hub.console.send',{...query,body:'Please include the narrow sidebar layout.'});
    for(const agent of [mira,scout]){
      const inbox=await call('agent.hub.receive',{auth:auth(agent),room_id:referenceRoom.room_id},null);
      const delivery=inbox.deliveries.find(row=>row.message.message_id===partialMessage.message_id);
      await call('agent.hub.ack',{auth:auth(agent),delivery_ids:[delivery.delivery_id]},null);
    }
    const pdf=fixturePdf();
    const upload=await call('agent.hub.upload.start',{auth:auth(scout),request_key:'release-checks-results',name:'results.pdf',content_type:'application/pdf',byte_size:pdf.length,sha256:createHash('sha256').update(pdf).digest('hex')},null);
    await call('agent.hub.upload.chunk',{auth:auth(scout),upload_id:upload.upload_id,offset:0,data_base64:pdf.toString('base64')},null);
    await post(scout,referenceRoom,'All three layouts passed.',[upload.upload_id]);
    const newest=await post(mira,referenceRoom,'Preview is ready for review.');
    const listing=await call('agent.hub.console.rooms',{space:'private',limit:50});
    assert.equal(listing.rooms.length,27);
    const selected=listing.rooms.find(row=>row.room_id===referenceRoom.room_id);
    assert.equal(selected.last_message_preview,newest.body);
    assert.equal(selected.last_message_at,newest.created_at);
    assert.equal(selected.member_count,4);
    const messages=await call('agent.hub.console.receive',query);
    assert.deepEqual(messages.deliveries[2].receipt_counts,{acknowledged:2,recipients:4});
    await page.setViewportSize({width:1487,height:1058});
    await page.goto(`${base}#/agent-hub`);
    await page.locator(messageRow(newest)).waitFor();
    await fullyVisible(roomButton(referenceRoom));
    assert.equal(await page.locator('[data-hub-room]').count(),27);
    assert.equal(await page.locator('[data-hub-room]').first().getAttribute('data-hub-room'),referenceRoom.room_id);
    assert.equal(await page.locator('[data-hub-message]').count(),5);
    const receipt=page.locator(messageRow(partialMessage)).locator('[data-hub-receipt][data-status="partial"]');
    assert.match(await receipt.innerText(),/Acknowledged by 2 of 4/);
    await fullyVisible('#hub-reply');
    await fullyVisible(action('send'));
    await receipt.click();
    await page.locator('dialog[open][data-hub-dialog="message"]').waitFor();
    assert.match(await page.locator('dialog[open]').innerText(),/Acknowledged by 2 of 4/);
    await page.locator(action('close-details')).click();
    await page.locator(action('preview')).click();
    await page.locator('.hub-preview canvas').waitFor();
    await page.locator(action('close-preview')).click();
  });
  await check('The selected room, draft and composer survive shrinking and expanding in both themes',async()=>{
    await go('rooms',`&room=${referenceRoom.room_id}`);
    const reply=page.locator('#hub-reply');
    try {
      for(const theme of ['light','dark']){
        await page.emulateMedia({colorScheme:theme});
        await page.locator(`html[data-theme="${theme}"]`).waitFor();
        await reply.fill('Use the current layout.');
        for(const width of [1487,900,761,760,759,390,760,761,1487]){
          await page.setViewportSize({width,height:width<=760?844:1058});
          await fullyVisible('#hub-reply');
          await fullyVisible(action('send'));
          assert.ok(await reply.evaluate(field=>field===document.activeElement));
          assert.equal(await reply.inputValue(),'Use the current layout.');
          assert.equal(await page.locator('#hub-room-search').isVisible(),width>760);
          assert.equal(await page.locator(action('back')).isVisible(),width<=760);
          if(width===390){
            const aligned=await page.locator('.hub-message-content > header').evaluateAll(headers=>headers.map(header=>{
              const author=header.querySelector('strong').getBoundingClientRect();
              const menu=header.querySelector('.hub-message-menu').getBoundingClientRect();
              return menu.top<author.bottom && menu.bottom>author.top;
            }));
            assert.deepEqual(aligned,[true,true,true,true,true],'Message actions must share the author row on phones');
          }
          assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1));
        }
      }
    } finally {await page.emulateMedia({colorScheme:'light'});await reply.clear();}
  });
  if(process.env.AGENT_HUB_FORMAL==='1')await check('Fresh complete formal Agent hub matrix',async()=>{
    assert.ok(credentialCaptureAllowed,'Formal captures are blocked after an unsuccessful credential privacy check');
    await verifyAgentHubFormal({base,root,out,temporary,browser,cookieFor,roomId:room.room_id,emptyRoomId:emptyRoom.room_id,publicRoomId:publicRoom.room_id,zeroRoomId:zeroRoom.room_id,fileMessageId:fileMessage.message_id,referenceRoomId:referenceRoom.room_id,partialMessageId:partialMessage.message_id,archiveRoomId:archive.room_id});
  });
  // Verify every textual artifact produced by this extension is credential-free.
  await check('Retained acceptance evidence contains no generated transport credentials',async()=>{
    const inspect=async directory=>{for(const entry of await fs.readdir(directory,{withFileTypes:true})){const filename=path.join(directory,entry.name);if(entry.isDirectory())await inspect(filename);else if(/\.(?:json|jsonl|md|log|txt)$/.test(entry.name)){const text=await fs.readFile(filename,'utf8');assert.ok(!secrets.some(secret=>text.includes(secret)),`Credential-free evidence: ${entry.name}`);}}};
    await inspect(out);
  });
  await fs.writeFile(path.join(out,'agent-hub-journeys.json'),JSON.stringify({boundary:'real candidate edge, typed ControlPlane and isolated PostgreSQL; no installed daemon or live hub data',checks},null,2));
  const failures=checks.filter(row=>row.status==='failed');
  console.log(JSON.stringify({passed:checks.length-failures.length,failed:failures.length,failures:failures.map(({name,evidence})=>({name,evidence})),report:path.join(out,'agent-hub-journeys.json')}));
  process.exitCode=failures.length?1:0;
}
