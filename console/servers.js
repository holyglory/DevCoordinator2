import { i18n } from './i18n.mjs';

const t = (id, args) => i18n.t('servers.' + id, args);
const title = host => host.name === 'local' ? t('local') : host.name;
const icon = name => `<span class="ti ti-${name}" aria-hidden="true"></span>`;
const platforms = new Map([['linux','Linux'], ['windows','Windows'], ['macos','macOS']]);
const osName = os => platforms.get(os) || os;
const reasons = new Set([
  'quiet_host','quiet_period','paused','exclusive_measurement','sustained_cpu','memory','disk','resource','cores',
  'capacity','pressure','coordinator_busy','coordinator_unavailable','device_unavailable',
]);

function status(host) {
  if (!host.online) return 'offline';
  if (!host.health) return 'online';
  if (host.paused === host.health.accepting) return 'pending';
  if (host.paused) return 'paused';
  return host.health.coordinator ? 'online' : 'available';
}

function size(mib, scale = mib, precise = false, includeUnit = true) {
  const unit = scale >= 1024 ** 2 ? 2 : scale >= 1024 ? 1 : 0;
  const digits = precise ? unit : 0;
  return i18n.number(mib / 1024 ** unit, { minimumFractionDigits: digits, maximumFractionDigits: precise ? digits : 2 })
    + (includeUnit ? ' ' + ['MiB', 'GiB', 'TiB'][unit] : '');
}

function elapsed(since, until = Date.now() / 1000) {
  const seconds = Math.max(0, Math.floor(until - since));
  const [unit, divisor] = seconds >= 86400 ? ['day',86400] : seconds >= 3600 ? ['hour',3600]
    : seconds >= 60 ? ['minute',60] : ['second',1];
  return { unit, count: Math.floor(seconds / divisor) };
}

function duration(since) {
  const { unit, count } = elapsed(since);
  return i18n.number(count, { style:'unit', unit, unitDisplay:'narrow' });
}

// Keep only Health's comparison fields, never connection details, project names
// or job contents. The authority marks old reports offline but retains them.
export function serverReading(host) {
  const { health, name, online } = host;
  const lastSeen = host.last_seen || health?.sampled_at;
  const reading = {
    name, os: osName(health?.os),
    lastSeen: Number.isSafeInteger(lastSeen) && lastSeen > 0 ? lastSeen : null,
    // A local Coordinator can still sample itself while its worker is paused.
    status: online && (!health || name !== 'local' && host.problem) ? 'unavailable' : status(host),
  };
  if (!online || reading.status === 'unavailable') return reading;
  const metrics = health.metrics || {};
  const valid = (value, total) => Number.isSafeInteger(total) && total > 0
    && Number.isSafeInteger(value) && value >= 0 && value <= total;
  const { cores, cpu_percent, available_mb, memory_mb, free_mb, disk_mb } = metrics;
  if (Number.isSafeInteger(cores) && cores > 0) reading.cores = cores;
  if (Number.isFinite(cpu_percent) && cpu_percent >= 0 && cpu_percent <= 100) reading.cpu = cpu_percent;
  if (valid(available_mb, memory_mb)) {
    reading.used = memory_mb - available_mb;
    reading.total = memory_mb;
  }
  if (valid(free_mb, disk_mb)) reading.free = free_mb;
  if (Array.isArray(health.queue) && health.queue.every(job => ['running', 'waiting', 'reserved'].includes(job?.phase))) {
    reading.running = health.queue.filter(job => job.phase === 'running').length;
    reading.waiting = health.queue.filter(job => job.phase === 'waiting').length;
  }
  return reading;
}

export function serverMemory(used, total) {
  return size(used, total, false, false) + ' / ' + size(total);
}

export function serverLastSeen(since) {
  const { count, unit } = elapsed(since);
  return i18n.relative(-count, unit);
}

export { size as serverSize };

function demands(demand) {
  return [
    demand.cores && t('cores', { count: demand.cores }),
    demand.memory_mb && size(demand.memory_mb),
    demand.disk_mb && t('diskDemand', { size:size(demand.disk_mb) }),
    ...demand.exclusive,
  ].filter(Boolean).join(' · ');
}

export async function mountServers(root, { api, esc, administrator, signal }) {
  const h = (id, args) => esc(t(id, args));
  const markup = id => i18n.markup('servers.' + id);
  const retry = i18n.markup('common.retry_942087');
  const heading = `<h1>${i18n.markup('common.destination_servers')}</h1>`;
  if (!administrator) {
    root.innerHTML = heading + `<p class="notice denied">${markup('denied')}</p>`;
    return;
  }
  root.innerHTML = `<header class="servers-header">
    <div><p>${markup('operations')}</p>${heading}</div>
    <div class="servers-actions">
      <button type="button" class="btn" id="servers-browse" aria-label="${h('browse')}" title="${h('browse')}">${icon('world')}<span>${markup('browse')}</span></button>
      <button type="button" class="btn btn-primary" id="servers-add" aria-label="${h('add')}" title="${h('add')}">${icon('plus')}<span>${markup('add')}</span></button>
    </div>
  </header>
  <p class="servers-intro">${markup('intro')}</p>
  <div class="servers-notice" role="alert" hidden></div>
  <div class="servers-layout" aria-busy="true">
    <section class="server-directory" aria-labelledby="servers-connected">
      <div class="server-filter">
        <h2 id="servers-connected">${markup('connected')}</h2>
        <label>${icon('search')}<input id="servers-search" type="search" autocomplete="off" placeholder="${h('search')}" aria-label="${h('search')}"></label>
      </div>
      <div class="server-list"><p class="servers-empty" role="status">${i18n.markup('shell.loading_ba3bbb')}</p></div>
    </section>
    <section class="server-inspector" aria-labelledby="server-title" hidden></section>
  </div>
  <dialog class="server-dialog" aria-labelledby="server-dialog-title"></dialog>`;

  const find = selector => root.querySelector(selector);
  const layout = find('.servers-layout');
  const list = find('.server-list');
  const inspector = find('.server-inspector');
  const alert = find('.servers-notice');
  const search = find('#servers-search');
  const dialog = find('.server-dialog');
  const browse = find('#servers-browse');
  const add = find('#servers-add');
  let hosts = [], selected = 'local', tab = 'queue', active;
  let refreshing = false, saving = false, stale = false, timer, readRevision = 0;
  const current = () => !signal.aborted && layout.isConnected;
  const findHost = name => hosts.find(host => host.name === name);

  function row(host) {
    const state = stale ? 'unavailable' : status(host);
    const cores = host.health?.metrics.cores;
    const summary = [osName(host.health?.os), cores && t('cores', { count:cores })].filter(Boolean).join(' · ');
    return `<button type="button" class="server-row" data-server="${esc(host.name)}" data-status="${state}" aria-current="${host === active}">
      <strong>${esc(title(host))}</strong><span class="server-status">${h(state)}</span>
      ${summary ? `<small>${esc(summary)}</small>` : ''}
    </button>`;
  }

  function metrics(m) {
    function meter(key, value, total, text) {
      const known = total > 0 && value >= 0 && value <= total;
      const percent = known && i18n.percent(value / total, { minimumFractionDigits:1 });
      return `<div class="server-meter">
        <strong>${h(key)}</strong>
        <span>${known ? esc(`${text} (${percent})`) : h('unavailable')}</span>
        ${known ? `<meter aria-label="${h(key)}" min="0" max="${total}" value="${value}">${esc(percent)}</meter>` : ''}
      </div>`;
    }
    const used = m.memory_mb - m.available_mb;
    const fraction = m.cpu_percent / 100;
    const cpu = i18n.number(m.cores * fraction, { maximumFractionDigits:1 }) + ' / ' + t('cores',{ count:m.cores });
    return `<div class="server-metrics">
      ${meter('cpu', fraction, m.cores ? 1 : 0, cpu)}
      ${meter('memory', used, m.memory_mb, size(used,m.memory_mb,true) + ' / ' + size(m.memory_mb,m.memory_mb,true))}
      ${meter('disk', m.free_mb, m.disk_mb, size(m.free_mb,m.disk_mb,true) + ' / ' + size(m.disk_mb,m.disk_mb,true))}
    </div>`;
  }

  function jobRow(job, live) {
    const sourceHost = hosts.find(host => host.health?.worker_id === job.origin);
    const origin = job.local ? t('localOrigin') : sourceHost ? title(sourceHost) : t('remoteOrigin');
    const source = [origin, job.project].filter(Boolean).join(' · ');
    const phase = job.phase === 'running' && live && job.since
      ? t('runningFor', { duration:duration(job.since) })
      : t(job.phase === 'waiting' ? 'queued' : job.phase);
    const reason = reasons.has(job.reason) ? t('reason_' + job.reason)
      : job.reason || (job.demand.quiet && job.phase === 'waiting' ? t('reason_quiet_host') : '');
    return `<li class="server-job">
      <div><strong>${esc(job.title)}</strong><small>${h('origin', {source})}</small></div>
      <span>${esc(demands(job.demand))}</span><span>${esc([phase, reason].filter(Boolean).join(' · '))}</span>
    </li>`;
  }

  function queue(health, live) {
    const groups = ['running','reserved','waiting'].map(phase => {
      const jobs = health.queue.filter(job => job.phase === phase);
      return jobs.length ? `<section class="server-group" data-phase="${phase}">
        <h3>${h(phase)} (${esc(i18n.number(jobs.length))})</h3>
        <ul>${jobs.map(job => jobRow(job, live)).join('')}</ul>
      </section>` : '';
    });
    return groups.join('') || `<p class="servers-empty">${h('noJobs')}</p>`;
  }

  function projects(health) {
    return health.projects.length
      ? `<ul class="server-projects">${health.projects.map(name => `<li>${esc(name)}</li>`).join('')}</ul>`
      : `<p class="servers-empty">${h('noProjects')}</p>`;
  }

  function details(host) {
    const { health, paused, name, target } = host;
    const state = stale ? 'unavailable' : status(host);
    const live = host.online && !stale;
    const available = live && !paused && !!health?.accepting;
    const subtitle = health ? [osName(health.os), t(health.coordinator ? 'coordinator' : 'worker'), health.arch].filter(Boolean).join(' · ') : '';
    const pending = state === 'pending' || !host.online && health && paused === health.accepting;
    const lastSeen = host.last_seen || health?.sampled_at;
    let message = '';
    if (!host.online || !health) {
      message = lastSeen && health ? h('lastSeen',{ when:serverLastSeen(lastSeen) }) : h('neverSeen');
    }
    const tabButton = id => `<button type="button" role="tab" data-ui-continuation-anchor id="server-${id}" aria-selected="${tab === id}" tabindex="${tab === id ? '0' : '-1'}" aria-controls="server-panel">${h(id)}</button>`;
    return `<div class="server-heading">
      <div><div class="server-identity"><h2 id="server-title">${esc(title(host))}</h2><span class="server-status" data-status="${state}">${h(state)}</span></div>
        ${subtitle ? `<p>${esc(subtitle)}</p>` : ''}
      </div>
      <div class="server-controls">
        <button type="button" class="btn" id="server-pause" ${saving ? 'disabled' : ''}>${h(paused ? 'resume' : 'pause')}</button>
        ${name !== 'local' ? `<details class="server-options" data-owner="${esc(name)}">
          <summary id="server-options" class="btn" aria-label="${h('options',{server:name})}" title="${h('options',{server:name})}">${icon('dots')}</summary>
          <div><span>${esc(target)}</span><button type="button" class="btn btn-danger" id="server-remove" ${saving ? 'disabled' : ''}>${h('remove',{server:name})}</button></div>
        </details>` : ''}
      </div>
    </div>
    ${message || host.problem ? `<p class="server-warning">${message} ${esc(host.problem)}</p>` : ''}
    ${health ? metrics(health.metrics) : ''}
    <div class="server-admission">${h('remote')}: <strong data-available="${!!available}">${h(available ? 'yes' : 'no')}</strong>
      ${pending ? `<span>${h(paused ? 'pausePending' : 'resumePending')}</span>` : ''}
    </div>
    ${health?.devices.length ? `<p class="server-devices">${h('devices')}: ${esc(health.devices.join(', '))}</p>` : ''}
    ${health ? `<div class="server-tabs" role="tablist" aria-labelledby="server-title">
      ${tabButton('queue')}${health.coordinator ? tabButton('projects') : ''}
    </div>
    <div id="server-panel" role="tabpanel" tabindex="0" aria-labelledby="server-${tab}">
      ${tab === 'projects' ? projects(health) : queue(health, live)}
    </div>` : ''}
    <p class="server-help">${h('pauseHelp')}</p>`;
  }

  // Keep the search, keyboard focus and list position stable as health changes.
  const rendered = new WeakMap();
  function replace(element, html) {
    if (rendered.get(element) === html) return;
    const focus = element.contains(document.activeElement) ? document.activeElement : null;
    const options = element.querySelector('.server-options[open]');
    element.innerHTML = html;
    rendered.set(element, html);
    if (options && element.querySelector('.server-options') && !saving && options.dataset.owner === active?.name) {
      element.querySelector('.server-options').open = true;
    }
    const currentServer = focus?.getAttribute('data-server');
    if (currentServer) {
      [...element.children].find(button => button.dataset.server === currentServer)?.focus({ preventScroll:true });
    } else if (focus?.id) {
      find('#' + focus.id)?.focus({ preventScroll:true });
    }
  }

  function draw() {
    const term = search.value.trim().toLocaleLowerCase(i18n.locale);
    const matches = term ? hosts.filter(host => [title(host), host.name, host.health?.os, t(status(host))]
      .some(value => value?.toLocaleLowerCase(i18n.locale).includes(term))) : hosts;
    active = matches.find(host => host.name === selected) || matches[0];
    if (!active?.health?.coordinator) tab = 'queue';
    const empty = hosts.length ? 'noMatches' : 'empty';
    replace(list, matches.length ? matches.map(row).join('') : `<p class="servers-empty" role="status">${h(empty)}</p>`);
    inspector.hidden = !active;
    replace(inspector, active ? details(active) : '');
    layout.setAttribute('aria-busy', 'false');
  }

  function showError(id) {
    alert.hidden = !id;
    alert.innerHTML = id ? `${markup(id)} <button type="button" class="btn btn-small" id="servers-retry">${retry}</button>` : '';
  }

  function schedule() {
    clearTimeout(timer);
    if (current() && !document.hidden) timer = setTimeout(refresh, 15000);
  }

  async function refresh() {
    if (refreshing || saving || !current() || document.hidden && hosts.length) return;
    const revision = ++readRevision;
    refreshing = true;
    try {
      const inventory = await api('execution.list', {});
      if (!current() || revision !== readRevision) return;
      hosts = inventory.hosts;
      stale = false;
      showError(null);
      draw();
    } catch (error) {
      if (!current() || revision !== readRevision) return;
      if (error.code === 'permission_denied') {
        root.innerHTML = heading + `<p class="notice denied">${markup('denied')}</p>`;
        return;
      }
      stale = true;
      showError(hosts.length ? 'stale' : 'failed');
      if (hosts.length) draw();
      else {
        layout.setAttribute('aria-busy','false');
        replace(list, `<p class="servers-empty">${h('unavailable')}</p>`);
      }
    } finally {
      refreshing = false;
      schedule();
    }
  }

  function revealSelection() {
    const button = list.querySelector('[aria-current=true]');
    button?.focus({ preventScroll:true });
    button?.scrollIntoView({ block:'nearest' });
  }

  async function configure(change) {
    if (saving) return;
    ++readRevision;
    saving = true;
    clearTimeout(timer);
    const form = dialog.querySelector('form');
    if (form && dialog.open) {
      form.querySelector('fieldset').disabled = true;
      form.querySelector('[role=alert]').hidden = true;
      form.querySelector('[type=submit]').innerHTML = markup('saving');
    }
    add.disabled = browse.disabled = true;
    draw();
    try {
      const inventory = await api('execution.configure', change, false);
      if (!current()) return;
      hosts = inventory.hosts;
      stale = false;
      showError(null);
      if (change.action !== 'pause') {
        selected = change.action === 'remove' ? 'local' : change.name;
        tab = 'queue';
        search.value = '';
        dialog.close();
      }
    } catch (error) {
      if (!current()) return;
      if (dialog.open) {
        const warning = form.querySelector('[role=alert]');
        warning.textContent = error.message;
        warning.hidden = false;
        form.querySelector('fieldset').disabled = false;
        form.querySelector('[type=submit]').innerHTML = markup('add');
        form.elements.namedItem('target').focus();
      } else {
        showError(error.code === 'permission_denied' ? 'denied' : 'changeFailed');
        alert.scrollIntoView({ block:'nearest' });
      }
      return;
    } finally {
      saving = false;
      if (current()) {
        add.disabled = browse.disabled = false;
        draw();
        schedule();
      }
    }
    if (change.action !== 'pause') revealSelection();
    else if (active?.name === change.name) find('#server-pause')?.focus({ preventScroll:true });
  }

  // Keep the shared language picker mounted in the dialog while switching steps.
  dialog.innerHTML = '<header class="dialog-head"><h2 id="server-dialog-title"></h2></header><div class="server-dialog-body"></div>';
  const content = find('.server-dialog-body');
  function openDialog(id, html) {
    i18n.text(find('#server-dialog-title'), 'servers.' + id);
    content.innerHTML = html;
    if (!dialog.open) dialog.showModal();
    content.querySelector('[autofocus], button:not([disabled])')?.focus();
  }

  const cancel = `<button type="button" data-cancel class="btn">${markup('cancel')}</button>`;
  function edit(device) {
    openDialog('add', `<form>
      <fieldset>
        <label>${markup('name')}<input name="name" required autocomplete="off" autofocus value="${esc(device?.name)}"></label>
        <label>${markup('target')}<input name="target" required autocomplete="off" autocapitalize="off" spellcheck="false"
          aria-describedby="server-target-help" value="${esc(device?.target)}"></label>
        <p id="server-target-help">${markup('targetHelp')}</p>
        <p role="alert" hidden></p>
        <div class="server-dialog-actions">
          ${device ? `<button type="button" class="btn" data-back>${markup('back')}</button>` : ''}
          ${cancel}<button type="submit" class="btn btn-primary">${markup('add')}</button>
        </div>
      </fieldset>
    </form>`);
    const form = content.querySelector('form');
    form.onsubmit = event => {
      event.preventDefault();
      const name = form.elements.namedItem('name').value.trim();
      const target = form.elements.namedItem('target').value.trim();
      const warning = form.querySelector('[role=alert]');
      if (!name || !target || findHost(name)) {
        warning.textContent = t(!name || !target ? 'required' : 'duplicate');
        warning.hidden = false;
        form.elements.namedItem(name && !target ? 'target' : 'name').focus();
        return;
      }
      configure({ action:'add', name, target });
    };
  }

  let discovery = 0, devices = [];
  function chooseDevice() {
    const choices = devices.map((device, index) => `<button class="server-row" type="button" data-device="${index}" data-status="${device.online ? 'online' : 'offline'}">
      <strong>${esc(device.name)}</strong><span class="server-status">${h(device.online ? 'online' : 'offline')}</span>
      <small>${esc([osName(device.os),device.target].filter(Boolean).join(' · '))}</small>
    </button>`).join('');
    openDialog('browse', `<p>${markup(devices.length ? 'chooseDevice' : 'noDevices')}</p>
      ${choices ? `<div class="server-devices-list">${choices}</div>` : ''}
      <div class="server-dialog-actions">${cancel}</div>`);
  }

  async function discover() {
    const request = ++discovery;
    openDialog('browse', `<p role="status">${i18n.markup('shell.loading_ba3bbb')}</p>${cancel}`);
    try {
      const result = await api('execution.tailscale', {});
      if (!current() || request !== discovery || !dialog.open) return;
      devices = result.devices;
      chooseDevice();
    } catch {
      if (!current() || request !== discovery || !dialog.open) return;
      openDialog('browse', `<p role="alert">${markup('discoveryFailed')}</p>
        <div class="server-dialog-actions">${cancel}<button type="button" class="btn" data-retry>${retry}</button></div>`);
    }
  }

  dialog.oncancel = event => { if (saving) event.preventDefault(); };
  dialog.onclose = () => { discovery++; devices = []; };
  dialog.onclick = event => {
    const button = event.target.closest('button');
    if (!button || saving) return;
    if (button.hasAttribute('data-cancel')) dialog.close();
    if (button.hasAttribute('data-retry')) discover();
    if (button.hasAttribute('data-back')) chooseDevice();
    if (button.hasAttribute('data-device')) edit(devices[button.dataset.device]);
  };
  browse.onclick = discover;
  add.onclick = () => edit();
  alert.onclick = event => { if (event.target.closest('#servers-retry')) refresh(); };
  search.oninput = draw;
  list.onclick = event => {
    const button = event.target.closest('[data-server]');
    if (!button) return;
    selected = button.dataset.server;
    tab = 'queue';
    draw();
    if (inspector.getBoundingClientRect().top > innerHeight - 100) inspector.scrollIntoView({ block:'start' });
  };
  inspector.onclick = event => {
    const button = event.target.closest('button');
    if (!button || !active) return;
    const { name, paused } = active;
    if (button.id === 'server-pause') configure({ action:'pause', name, paused:!paused });
    if (button.id === 'server-remove') configure({ action:'remove', name });
    if (button.matches('[role=tab]')) {
      tab = button.id === 'server-projects' ? 'projects' : 'queue';
      draw();
      find('#server-' + tab)?.focus({ preventScroll:true });
    }
  };
  inspector.onkeydown = event => {
    if (event.key === 'Escape' && find('.server-options[open]')) {
      find('.server-options').open = false;
      find('#server-options').focus();
    }
    if (!event.target.matches('[role=tab]') || !active?.health?.coordinator) return;
    if (!['ArrowLeft','ArrowRight','Home','End'].includes(event.key)) return;
    event.preventDefault();
    const next = event.key === 'Home' || event.key === 'End' ? event.key === 'Home' : tab === 'projects';
    find(next ? '#server-queue' : '#server-projects').click();
  };
  document.addEventListener('click', event => {
    const options = find('.server-options[open]');
    if (options && !options.contains(event.target)) options.open = false;
  }, { signal });
  document.addEventListener('dc2:localechange', () => {
    search.placeholder = search.ariaLabel = t('search');
    add.title = add.ariaLabel = t('add');
    browse.title = browse.ariaLabel = t('browse');
    draw();
  }, { signal });
  document.addEventListener('visibilitychange', () => {
    clearTimeout(timer);
    if (!document.hidden) refresh();
  }, { signal });
  signal.addEventListener('abort', () => {
    clearTimeout(timer);
    dialog.close();
  }, { once:true });
  await refresh();
}
