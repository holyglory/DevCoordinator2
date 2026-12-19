import assert from 'node:assert/strict';

// Only the isolated PostgreSQL Console fixture admits these capability reports.
// Neither the browser nor the fixture starts a provider or sends a Telegram message.
export async function verifyTelegramSettings({ page, base, call, request, check }) {
  const defaults = { model:'gpt-6.3-astra', effort:'max' };
  const alternate = { model:'fixture-small', effort:'high' };
  const codex = ['medium','high','xhigh','max'].map(effort => ({model:defaults.model,effort}));
  const catalog = (harness,pairs) => call('agent.capabilities.report', {
    harness, pairs, models:[...new Set(pairs.map(p=>p.model))], efforts:[...new Set(pairs.map(p=>p.effort))],
  },null);
  const runtime = () => call('agent.runtime.settings.get');
  const profile = () => call('agent.settings.get', {scope:'global',harness:'codex'});
  const model = page.locator('#telegram-model'), effort = page.locator('#telegram-effort');
  const save = page.locator('#telegram-save'), role = page.locator('[data-agent-role="testing"] [data-agent-action]');
  const values = select => select.locator('option:not(:disabled)').evaluateAll(options=>options.map(o=>o.value).filter(Boolean));
  const open = async () => {
    await page.goto('about:blank');
    await page.goto(base+'#/admin?settings=agents');
    await model.waitFor();
  };
  const submit = async (button,operation,ok=true) => {
    const [response] = await Promise.all([page.waitForResponse('**/api/v3/'+operation), button.click()]);
    const result = await response.json();
    assert.equal(result.ok,ok,result.error?.message);
    return response.request().postDataJSON();
  };
  const saveRoles = async () => {
    const input = await submit(page.locator('#agent-save'),'agent.settings.save');
    await page.waitForFunction(()=>document.activeElement?.id==='agent-save' && !document.activeElement.disabled);
    return input;
  };
  // Seed the isolated installation without configuring or invoking provider executables.
  const seedProvider = async provider => {
    const {revision,enabled,execution_uid,working_directory,chat_allowlist,event_filters} = await runtime();
    return call('agent.runtime.settings.save', {
      expected_revision:revision, provider, enabled, execution_uid, working_directory, chat_allowlist, event_filters,
    });
  };
  const reset = async () => {
    let active = await runtime();
    if (active.provider !== 'codex') active = await seedProvider('codex');
    if (active.model !== defaults.model || active.effort !== defaults.effort) {
      await call('agent.runtime.model.save',{provider:'codex',expected_revision:active.revision,...defaults});
    }
    await catalog('codex',[...codex,alternate]);
  };
  const rejectUnconfiguredSwitch = async provider => {
    await page.selectOption('#agent-harness',provider);
    await page.waitForFunction(value=>document.activeElement?.id==='agent-harness'
      && document.activeElement.value===value && !document.querySelector('.agent-settings-page').inert,provider);
    assert.equal(await model.count(),0,'An unsaved provider cannot edit the active provider');
    const before = await runtime();
    const input = await submit(page.locator('#agent-save'),'agent.settings.save',false);
    assert.equal(input.expected_runtime_revision,before.revision);
    assert.deepEqual(await runtime(),before);
  };
  const saveTelegram = async (value,provider='codex') => {
    const before = await runtime();
    const input = await submit(save,'agent.runtime.model.save');
    assert.deepEqual(input,{provider,expected_revision:before.revision,...value});
    const after = await runtime();
    assert.deepEqual(after,{...before,...value,revision:before.revision+1});
    await page.locator('#telegram-save:disabled').waitFor();
  };

  await check('Telegram defaults survive an empty catalog while role discovery is pending',async()=>{
    await open();
    assert.equal(await model.inputValue(),defaults.model);
    assert.equal(await effort.inputValue(),defaults.effort);
    assert.equal(await model.locator('option:checked').innerText(),'GPT-6.3 Astra');
    assert.equal(await effort.locator('option:checked').innerText(),'Max');
    assert.ok(await save.isDisabled());
    await catalog('codex',[...codex,alternate,{model:'fixture label',effort:'high'},
      {model:'invalid-pair',effort:'very high'}]);
    await model.locator('option[value="fixture-small"]').waitFor({state:'attached'});
    assert.deepEqual(await values(model),[defaults.model,alternate.model]);
    assert.ok(await save.isDisabled());
  },page);

  await catalog('codex',[...codex,alternate]);
  const initial = await profile();
  const rules = initial.roles.filter(r=>!r.retired).map(({role_id},i)=>({
    role_id, action:i<3?'skip_if_model_matches':'always_spawn', model:defaults.model,
    effort:['ui_design','ui_implementation','testing','verification'].includes(role_id)?'xhigh'
      :role_id==='ui_audit'?'high':role_id==='debugging'?'medium':'max',
  }));
  const writeRoles = async () => call('agent.settings.save',{
    scope:'global',harness:'codex',expected_revision:(await profile()).revision,rules,
  });
  await writeRoles();
  await check('Separate Telegram and work role saves preserve the other draft across reloads',async()=>{
    await open();
    const before = await profile();
    await role.selectOption('never_spawn');
    await model.selectOption(alternate.model);
    assert.deepEqual(await values(effort),['high']);
    assert.equal(await effort.inputValue(),'');
    assert.ok(await save.isDisabled());
    await effort.selectOption('high');
    await saveTelegram(alternate);
    assert.equal(await role.inputValue(),'never_spawn');
    assert.equal((await profile()).revision,before.revision);
    await model.selectOption(defaults.model);
    await effort.selectOption(defaults.effort);
    const roleSave = await saveRoles();
    assert.ok(!('expected_runtime_revision' in roleSave));
    assert.equal((await profile()).rules.find(r=>r.role_id==='testing').action,'never_spawn');
    assert.equal((await runtime()).model,alternate.model);
    assert.equal(await model.inputValue(),defaults.model);
    assert.equal(await effort.inputValue(),defaults.effort);
    assert.ok(await save.isEnabled());
    await saveTelegram(defaults);
    await page.reload();
    assert.equal(await model.inputValue(),defaults.model);
    assert.equal(await effort.inputValue(),defaults.effort);
    assert.equal(await role.inputValue(),'never_spawn');
  },page);
  await check('An old Telegram editor cannot overwrite another administrator or lose its draft',async()=>{
    await reset();
    await open();
    await effort.selectOption('medium');
    const before = await runtime();
    await call('agent.runtime.model.save',{provider:'codex',expected_revision:before.revision,...alternate});
    await submit(save,'agent.runtime.model.save',false);
    await page.locator('#toasts .toast.bad').waitFor();
    assert.equal(await effort.inputValue(),'medium');
    assert.equal((await runtime()).model,alternate.model);
    await catalog('codex',codex);
    await page.reload();
    assert.equal(await model.inputValue(),alternate.model);
    assert.ok(await model.evaluate(control=>control.selectedOptions[0].disabled));
    assert.match(await model.locator('option:checked').innerText(),/Stale/);
    assert.ok(await save.isDisabled());
    await model.selectOption(defaults.model);
    await effort.selectOption(defaults.effort);
    await saveTelegram(defaults);
  },page);
  await check('Claude supports command defaults and exact pairs, Antigravity uses a single model',async()=>{
    await reset();
    const claude = {model:'fixture-claude',effort:'high'};
    await catalog('claude',[claude]);
    await catalog('antigravity',[{model:'fixture-agi-high',effort:'high'}]);
    await open();
    await rejectUnconfiguredSwitch('claude');
    await seedProvider('claude');
    await open();
    assert.equal(await model.inputValue(),'');
    assert.ok(await effort.isDisabled());
    await model.selectOption(claude.model);
    await effort.selectOption(claude.effort);
    await saveTelegram(claude,'claude');
    await page.reload();
    assert.equal(await model.inputValue(),claude.model);
    await model.selectOption('');
    await saveTelegram({model:null,effort:null},'claude');
    await seedProvider('antigravity');
    await open();
    assert.equal(await effort.count(),0);
    await model.selectOption('fixture-agi-high');
    await saveTelegram({model:'fixture-agi-high',effort:null},'antigravity');
    await seedProvider('codex');
    await open();
    assert.equal(await model.inputValue(),defaults.model);
  },page);
  await check('Telegram controls stay global, admin-only, and preserve a draft on resize and locale change',async()=>{
    await reset();
    await open();
    const before = await runtime();
    assert.equal(before.provider,'codex');
    const denied = await request('agent.runtime.model.save',{provider:'codex',expected_revision:before.revision,
      model:defaults.model,effort:'medium'},'viewer@example.test');
    assert.equal(denied.error?.code,'permission_denied');
    await effort.selectOption('high');
    await page.evaluate(()=>window.DevCoordinatorI18n.setLocale('de'));
    assert.equal(await page.locator('#telegram-agent-heading').innerText(),'Telegram-Agent');
    for (const width of [320,390,620,621,960,961,1200,1201,1487]) {
      await page.setViewportSize({width,height:1058});
      assert.equal(await effort.inputValue(),'high');
      assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth <= innerWidth+1),String(width));
    }
    await page.evaluate(()=>window.DevCoordinatorI18n.setLocale('en'));
    await page.locator('[data-agent-scope="repository"]').click();
    await page.locator('#agent-repository').waitFor();
    assert.equal(await save.count(),0);
    assert.deepEqual(await runtime(),before);
  },page);
  await reset();
  await writeRoles();
}
