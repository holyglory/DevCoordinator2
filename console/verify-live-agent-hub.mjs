// Exercise the installed Console with read-only operations. The isolated
// Agent hub journey exercises key rotation, replies and destructive controls.
import assert from 'node:assert/strict';
import path from 'node:path';
import { createRequire } from 'node:module';

export async function verifyLiveAgentHub({ root, out, base, request, check }) {
  const commit = process.env.CONSOLE_VERIFY_SOURCE_COMMIT;
  assert.match(commit || '', /^[a-f0-9]{40}$/);
  const read = async (operation, params = {}) => {
    const response = await request(`/api/v3/${operation}`, JSON.stringify(params));
    const reply = JSON.parse(response.body);
    assert.equal(response.status, 200, operation);
    assert.equal(reply.ok, true, operation);
    return reply.data;
  };
  const ping = await read('ping');
  check('The installed hub daemon reports the expected source', ping.source_commit === commit);

  const runtime = process.env.CONSOLE_VERIFY_PLAYWRIGHT || path.join(root, 'ci/playwright');
  const { chromium } = createRequire(path.join(runtime, 'package.json'))('playwright');
  const browser = await chromium.launch({ args: [`--host-resolver-rules=MAP ${base.hostname} 127.0.0.1`] });
  try {
    const page = await browser.newPage({ viewport: { width: 1487, height: 1058 }, colorScheme: 'light', locale: 'en-GB' });
    const errors = [];
    page.on('pageerror', error => errors.push(error.name));
    // Compare the rendered list, thread and receipts with the exact service
    // responses they came from. Busy rooms can change between two reads.
    const reads = new Map();
    page.on('response', response => {
      const operation = new URL(response.url()).pathname.slice('/api/v3/'.length);
      if (!['agent.hub.console.rooms', 'agent.hub.console.receive', 'agent.hub.settings.get'].includes(operation)) return;
      if (!reads.has(operation)) reads.set(operation, []);
      reads.get(operation).push(response);
    });
    const resultOf = async response => {
      assert.ok(response?.ok(), 'The browser completed the hub read');
      const reply = await response.json();
      assert.ok(reply.ok, 'The authority returned a hub result');
      return reply.data;
    };
    const response = await page.goto(base.href + '#/agent-hub');
    check('The Console page carries the running release identity', response?.headers()['x-ui-source-revision'] === `git:${commit}`);
    const action = name => page.locator(`[data-hub-action="${name}"]`);
    const ready = page.locator('.hub-panel[aria-busy="false"]');
    const selectTab = async step => {
      await page.locator(`.hub-step[data-hub-step="${step}"]`).click();
      await page.locator(`.hub-step[data-hub-step="${step}"][aria-current="page"]`).waitFor();
      await ready.waitFor();
    };
    const mask = [
      '#who-email', '#workspace-root', '[data-hub-secret]', '[data-hub-key-name]',
      '.hub-room strong', '.hub-preview-text', '.hub-room-heading h2', '.hub-avatar',
      '.hub-message-content header strong', '.hub-message-body', '.hub-files', '.hub-agents', '#hub-reply',
    ].map(selector => page.locator(selector));
    await ready.waitFor();
    check('Rooms opens first, with Agents and Hub keys in the same navigation',
      await page.locator('.hub-step[aria-current="page"]').getAttribute('data-hub-step') === 'rooms' &&
      (await page.locator('.hub-steps [data-hub-step]').evaluateAll(tabs => tabs.map(tab => tab.dataset.hubStep))).join() === 'rooms,connect,key');
    check('The Console opens the private space', await page.locator('#hub-space').getAttribute('aria-checked') === 'false');
    const rooms = [];
    const pages = reads.get('agent.hub.console.rooms');
    assert.ok(pages?.length, 'The room directory came from the authority');
    let next;
    for (const response of pages) {
      const params = response.request().postDataJSON();
      assert.ok((params.after ?? null) === (next ?? null) && params.space === 'private', 'The room cursor advances within one space');
      const listing = await resultOf(response);
      rooms.push(...listing.rooms);
      next = listing.next;
    }
    assert.ok(!next, 'The room directory includes its final page');
    check('All private rooms appear in the searchable list',
      await page.locator('#hub-room-search').isVisible() &&
      await page.locator('[data-hub-room]').count() === rooms.length);
    if (rooms.length) {
      const first = page.locator('[data-hub-room]').first();
      const selectedId = await first.getAttribute('data-hub-room');
      const room = rooms.find(row => row.room_id === selectedId);
      const newest = Math.max(...rooms.map(row => Date.parse(row.last_message_at) || 0));
      check('The most recent room opens with its own message preview',
        room && (Date.parse(room.last_message_at) || 0) === newest &&
        await first.getAttribute('aria-current') === 'true' &&
        (!room.last_message_preview || await first.locator('.hub-preview-text').textContent() === room.last_message_preview));
      await first.click();
      await ready.waitFor();
      await page.locator('#hub-reply').waitFor();
      const response = reads.get('agent.hub.console.receive')?.at(-1);
      const params = response?.request().postDataJSON();
      check('The latest page came from the selected room',
        params?.newest_first === true && !params.after && params.room_id === selectedId && params.space === 'private');
      const { deliveries } = await resultOf(response);
      const items = page.locator('[data-hub-message]');
      check('The selected room displays the newest page in chronological order',
        (await items.evaluateAll(rows => rows.map(row => row.dataset.hubMessage))).join() ===
        deliveries.map(row => row.message.message_id).reverse().join());
      for (const [index, { receipt_counts: counts }] of deliveries.entries()) {
        assert.ok(counts && counts.acknowledged <= counts.recipients, 'Valid recipient counts');
        const expected = await page.evaluate(counts => window.DevCoordinatorI18n.t(
          counts.recipients ? 'agent-hub.receipts' : 'agent-hub.noRecipients', counts), counts);
        check('A rendered message shows its recorded recipient acknowledgements',
          (await items.nth(deliveries.length-1-index).locator('[data-hub-receipt]').innerText()).includes(expected));
      }
      check('The reply composer is visible without scrolling',
        await page.locator('#hub-reply').evaluate(control => {
          const box = control.getBoundingClientRect();
          return !control.disabled && box.width > 0 && box.top >= 0 && box.bottom <= innerHeight;
        }));
    } else {
      await page.locator('.hub-room-list .hub-empty').waitFor();
      check('The installed empty room list is explicit', await page.locator('[data-hub-room]').count() === 0);
    }
    await page.screenshot({ path: path.join(out, 'rooms-wide.png'), mask });
    await selectTab('connect');
    check('Agent search is available', await page.locator('#hub-agent-search').isVisible());
    await action('connect-agent').click();
    await page.locator('#hub-client').selectOption('remote');
    check('Private remote onboarding uses this installation’s HTTPS endpoint',
      (await page.locator('dialog[open]').innerText()).includes(base.origin + '/.well-known/devcoordinator2/agent-hub'));
    await action('close-details').click();
    await selectTab('key');
    const settings = await resultOf(reads.get('agent.hub.settings.get')?.at(-1));
    const issued = Boolean(settings.current_key_created_at);
    const button = action('generate-key');
    await button.waitFor();
    const label = await page.evaluate(issued => window.DevCoordinatorI18n.t(issued ? 'agent-hub.rotateKey' : 'agent-hub.generateKey'), issued);
    check('The administrator sees the action for the stored key state',
      await button.isEnabled() && (await button.innerText()).trim() === label);
    check('Only an issued shared key has a visible name, rename and revoke controls',
      await action('rename-key').isVisible() === issued && await action('revoke-key').isVisible() === issued &&
      (issued ? await page.locator('[data-hub-key-name]').textContent() === settings.key_name : settings.key_name === null));
    check('Opening the details reveals no key material', await page.locator('[data-hub-secret], [data-hub-key-value]').count() === 0);
    await page.screenshot({ path: path.join(out, 'setup-wide.png'), mask });
    await page.setViewportSize({ width: 390, height: 844 });
    await button.waitFor();
    check('Phone setup fits the viewport', await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
    await page.screenshot({ path: path.join(out, 'setup-phone.png'), mask });
    check('The installed hub journey runs without browser exceptions', errors.length === 0);
  } finally {
    await browser.close();
  }
}

// This installed-service check is read-only. Switches, interrupted turns and
// Telegram replies are exercised against the isolated provider and transport.
export async function verifyLiveTelegramAgent({root, base, check, request}) {
  const read = async (operation, params = {}) => {
    const response = await request(`/api/v3/${operation}`, JSON.stringify(params));
    assert.equal(response.status, 200, operation);
    const envelope = JSON.parse(response.body);
    assert.equal(envelope.ok, true, operation);
    return envelope.data;
  };
  const expected = process.env.CONSOLE_VERIFY_SOURCE_COMMIT;
  const ping = await read('ping');
  check('The installed daemon matches the candidate', ping.source_commit === expected);
  const settings = await read('agent.runtime.settings.get');
  const bot = await read('telegram.list');
  check('The bot is configured and polling', bot.configured && bot.last_poll_at && !bot.last_error
    && Date.now() - Date.parse(bot.last_poll_at) < 120000);
  const users = await read('user.list');
  check('An administrator chat can issue instructions', bot.chats.some(chat => chat.chat_id > 0
    && (!settings.chat_allowlist.length || settings.chat_allowlist.includes(chat.chat_id))
    && users.users.some(user => user.administrator && user.email === chat.email)));
  const session = await read('agent.runtime.status.get');
  check('The selected agent is enabled with a non-root identity', settings.enabled && settings.execution_uid > 0
    && session.provider === settings.provider && session.status !== 'failed');
  const directory = await read('agent.hub.directory', {space:'private', after:'devcoordinator-telegram-', limit:10});
  check('The private relay is available for invitations', directory.agents.some(agent =>
    agent.handle === 'devcoordinator-telegram-agent' && agent.state === 'active' && agent.space === 'private'));
  const runtime = process.env.CONSOLE_VERIFY_PLAYWRIGHT || path.join(root, 'ci/playwright');
  const {chromium} = createRequire(path.join(runtime, 'package.json'))('playwright');
  const browser = await chromium.launch({args:[`--host-resolver-rules=MAP ${base.hostname} 127.0.0.1`]});
  try {
    const page = await browser.newPage({viewport:{width:1440,height:900},locale:'en-GB'});
    const errors = [];
    page.on('pageerror', error => errors.push(error.name));
    for (const width of [1440,390]) {
      await page.setViewportSize({width,height:900});
      // Reusing the same fragment URL does not fetch another document.
      const response = page.url() === 'about:blank'
        ? await page.goto(base.href + '#/admin?settings=agents')
        : await page.reload();
      check('The Console serves the installed release', response?.headers()['x-ui-source-revision'] === `git:${expected}`);
      await page.locator('.agent-role-table tbody tr').first().waitFor();
      check('The saved global provider is selected', await page.locator('#agent-harness').inputValue() === settings.provider);
      const telegram = page.locator('.agent-telegram');
      await telegram.locator('#telegram-model').waitFor();
      check('Telegram explains its role in the dedicated settings row',
        (await telegram.locator('#telegram-agent-heading').innerText()).includes('Telegram')
        && (await telegram.locator('.agent-telegram-intro .muted').innerText()).trim().length > 0);
      check('The saved Telegram model and its own Save button are visible',
        await telegram.locator('#telegram-model').inputValue() === (settings.model || '')
        && await telegram.locator('#telegram-save').isVisible()
        && await telegram.locator('#telegram-save').isDisabled());
      check('The work roles keep a separate Save button', await page.locator('#agent-save').isVisible());
      check('The page fits the viewport', await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    }
    const after = await read('agent.runtime.status.get');
    check('Reload preserves the conversation', !session.provider_session_id || session.provider_session_id === after.provider_session_id);
    check('The browser raised no exceptions', !errors.length);
  } finally { await browser.close(); }
}
