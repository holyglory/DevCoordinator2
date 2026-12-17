'use strict';
window.DevCoordinatorPerformance = (() => {
  const DAY = 86400000;
  const itemKinds = new Set(['user_feedback', 'improvement', 'goal', 'stub', 'unknown', 'unattributed']);
  const statuses = { proposed: 'Proposed', applied: 'Applied', retained: 'Retained', reverted: 'Reverted', unchanged: 'No change', inconclusive: 'Inconclusive' };
  const kindLabel = key => itemKinds.has(key) ? window.DevCoordinatorI18n.t("performance.kind_" + key) : activityLabel(key);
  const activityLabel = key => window.DevCoordinatorI18n.activity(key);
  const day = value => new Date(value).toISOString().slice(0, 10);
  const date = value => new Date(value).toLocaleDateString(window.DevCoordinatorI18n.locale, { timeZone: 'UTC', month: 'short', day: 'numeric', year: 'numeric' });
  const period = (start, end) => `${date(start)} – ${date(end - 1)} · UTC`;
  function create({ api, esc, compactNumber, durationMs, coverageText, identity }) {
    const navigation = window.DevCoordinatorNavigation;
    const sessions = new Map();
    const cache = new Map();
    let detailId = 0;
    const amount = (value, time = false) => {
      if (!value || value.exact == null && !value.measured) return '—';
      const format = time ? durationMs : compactNumber;
      return `${value.exact == null ? '≥ ' : ''}${format(value.measured)}`;
    };
    const translated = compute => window.DevCoordinatorI18n.computedMarkup(compute);
    const message = (key, args) => window.DevCoordinatorI18n.markup('performance.' + key, args);
    const liveAttribute = (name, compute) => `${name}="${esc(compute())}" ${window.DevCoordinatorI18n.computedAttribute(name, compute)}`;
    const exact = value => value ? [text('measured_tokens_ca4840'), integer(value.measured),
      value.exact == null ? text('incomplete_measurement_3407ad') : ''].filter(Boolean).join(' · ') : window.DevCoordinatorI18n.t('common.unavailable');
    const integer = value => value == null ? '—' : Number(value).toLocaleString(window.DevCoordinatorI18n.locale);
    const usd = micros => micros == null ? '—' : new Intl.NumberFormat(window.DevCoordinatorI18n.locale, { style: 'currency', currency: 'USD', minimumFractionDigits: Number(micros) < 10000 ? 4 : 2, maximumFractionDigits: 6 }).format(Number(micros) / 1000000);
    const text = key => window.DevCoordinatorI18n.t('performance.' + key);
    const costStatus = cost => ['complete', 'partial'].includes(cost?.status) ? cost.status : 'unavailable';
    const costState = cost => text(costStatus(cost) === 'complete' ? 'pricesComplete' : costStatus(cost) === 'partial' ? 'pricesPartial' : 'pricingUnavailable');
    const missingRates = cost => Number(cost?.unavailable_reasons?.rate_card_missing || 0) > 0;
    const costAvailability = (cost, breakdown = false) => costStatus(cost) !== 'unavailable' ? costState(cost)
      : missingRates(cost) ? text('noMatchingRates') : text(breakdown ? 'noCostBreakdown' : 'pricingUnavailable');
    function tokenDetail(getLabel, measurement, source = null) {
      const id = `performance-token-detail-${++detailId}`;
      const cost = source?.cost || source || {};
      const rows = [
        ['common.inputTokens', source?.input_tokens ?? cost.input_tokens],
        ['common.cachedInput', source?.cached_input_tokens ?? cost.cached_input_tokens],
        ['performance.uncachedInput', source?.uncached_input_tokens ?? cost.uncached_input_tokens],
        ['performance.cacheWrite', source?.cache_write_tokens ?? cost.cache_write_tokens],
        ['common.outputTokens', source?.output_tokens ?? cost.output_tokens],
        ['performance.reasoningOutput', source?.reasoning_tokens ?? cost.reasoning_tokens],
      ];
      const costs = [
        ['performance.inputCost', cost.input_usd_micros],
        ['performance.cachedCost', cost.cached_input_usd_micros],
        ['performance.writeCost', cost.cache_write_usd_micros],
        ['performance.outputCost', cost.output_usd_micros],
      ];
      const hasComponents = rows.some(([, value]) => value != null) || costs.some(([, value]) => value != null);
      if (!hasComponents) return `<span class="performance-token-value" ${liveAttribute("title", () => exact(measurement))}>${translated(() => amount(measurement))}</span>`;
      const components = (items, format) => items.map(([name, value]) =>
        `<div><dt>${window.DevCoordinatorI18n.markup(name)}</dt><dd>${value == null
          ? window.DevCoordinatorI18n.markup('common.unavailable') : translated(() => format(value))}</dd></div>`).join('');
      const accessibleName = () => window.DevCoordinatorI18n.t('performance.showDetails', { name: getLabel() });
      return `<span class="performance-token-detail"><button type="button" class="performance-token-detail-button" data-performance-token-detail="${id}" aria-expanded="false" aria-controls="${id}" ${liveAttribute("aria-label", accessibleName)}>${translated(() => amount(measurement))}</button><span class="performance-token-popover" id="${id}" role="dialog" data-i18n-attrs='{"aria-label":"performance.tokenDetails"}' aria-label="${esc(text('tokenDetails'))}" data-ui-contextual-overlay="Token breakdown temporarily overlays surrounding measurements" hidden><strong data-ui-continuation-anchor>${translated(getLabel)}</strong><dl>${components(rows, integer)}</dl><dl class="performance-cost-detail">${components(costs, usd)}</dl><small>${translated(() => costState(cost))} · ${message(cost.processing_tier === 'standard' ? 'standardBasis' : 'apiEquivalentCost')}</small></span></span>`;
    }
    function placeTokenPopover(button, popover) {
      const viewport = window.visualViewport;
      const leftEdge = (viewport?.offsetLeft || 0) + 8;
      const topEdge = (viewport?.offsetTop || 0) + 8;
      const width = (viewport?.width || window.innerWidth) - 16;
      const height = (viewport?.height || window.innerHeight) - 16;
      popover.style.maxWidth = `${width}px`;
      popover.style.maxHeight = `${height}px`;
      popover.style.left = '0px';
      popover.style.top = '0px';
      const anchor = button.getBoundingClientRect();
      const panel = popover.getBoundingClientRect();
      const left = Math.max(leftEdge, Math.min(anchor.right - panel.width, leftEdge + width - panel.width));
      const below = anchor.bottom + 8;
      const preferredTop = below + panel.height <= topEdge + height ? below : anchor.top - panel.height - 8;
      const top = Math.max(topEdge, Math.min(preferredTop, topEdge + height - panel.height));
      // Account for a containing block in browsers without the native popover layer.
      popover.style.left = `${left - panel.left}px`;
      popover.style.top = `${top - panel.top}px`;
    }
    function setTokenPopoverOpen(button, popover, open) {
      if (!open && popover.hasAttribute('popover') && popover.matches(':popover-open')) popover.hidePopover();
      popover.hidden = !open;
      button.setAttribute('aria-expanded', String(open));
      if (!open) return;
      // The top layer keeps activity-table scroll containers from clipping details.
      if (typeof popover.showPopover === 'function') {
        popover.setAttribute('popover', 'manual');
        popover.showPopover();
      }
      placeTokenPopover(button, popover);
    }
    const costAmount = cost => usd(cost?.estimated_usd_micros);
    const totalSource = usage => usage?.totals || usage?.outcomes?.totals?.cost || null;
    const usageRefreshPending = coverage => window.DevCoordinatorUsageLoading.pending(coverage);
    const coverageStatusText = coverage => {
      const snapshot = coverage?.snapshot;
      const unavailableReasons = Object.keys(coverage?.unavailable_reasons || {});
      // A refresh can remain marked as active after the coordinator has
      // established that no source can answer this request. Keep that state
      // truthful instead of leaving the page saying "Loading usage…" forever.
      if (coverage?.state === 'unavailable' && !snapshot?.updated_at_ms && unavailableReasons.length && !usageRefreshPending(coverage)) {
        return coverageText({ ...coverage, snapshot: snapshot ? { ...snapshot, refreshing: false } : snapshot });
      }
      return coverageText(coverage);
    };
    const badge = disposition => `<span class="performance-status ${esc(disposition)}">${window.DevCoordinatorI18n.computedMarkup(() => statuses[disposition] ? window.DevCoordinatorI18n.t("performance.status_" + disposition) : disposition)}</span>`;
    const color = key => ({coding:'var(--chart-blue)',integration_testing:'var(--chart-violet)',unknown:'var(--muted)',unattributed:'var(--muted)'})[key] || `var(--chart-${['blue', 'violet', 'amber', 'teal', 'green'][Array.from(key).reduce((n, c) => n + c.charCodeAt(0), 0) % 5]})`;
    const entries = values => Object.entries(values || {}).sort((a, b) => b[1].measured - a[1].measured || a[0].localeCompare(b[0]));
    function mix(values, total, label = activityLabel) {
      if (!total) return "<span class=\"muted\"><span data-i18n=\"performance.no_measured_tokens_bba758\">No measured tokens</span></span>";
      return `<span class="performance-stack" role="img" aria-label="" ${window.DevCoordinatorI18n.computedAttribute("aria-label", () => entries(values).map(([key, value]) => `${label(key)}: ${exact(value)}`).join('; '))}>${entries(values).map(([key, value]) => `<span style="width:${Math.max(0, Math.min(100, value.measured / total * 100))}%;background:${key === 'unattributed' || key === 'unknown' ? 'var(--muted)' : color(key)}" ${liveAttribute("title", () => `${label(key)}: ${exact(value)}`)}></span>`).join('')}</span>`;
    }
    function distribution(title, values, total, kind = false, source = null, componentSources = null) {
      const label = kind ? kindLabel : activityLabel;
      const rows = entries(values); const sum = rows.reduce((n, [, value]) => n + value.measured, 0);
      return `<section class="performance-distribution"><div class="performance-section-head"><h2>${window.DevCoordinatorI18n.markup("performance." + title)}</h2><span><span data-i18n="performance.total_c9b3c3">Total</span> <strong ${liveAttribute("title", () => exact(total))}>${tokenDetail(() => text(kind ? 'planTotal' : 'activityTotal'), total, source)}</strong></span></div>${mix(values, sum, label)}<div class="performance-legend">${rows.slice(0, 5).map(([key, value]) => `<span><i style="background:${key === 'unattributed' ? 'var(--muted)' : color(key)}"></i>${translated(() => label(key))}<strong>${tokenDetail(() => label(key), value, componentSources?.[key])}</strong></span>`).join('')}${rows.length > 5 ? `<span>${window.DevCoordinatorI18n.markup("performance.value1_more_activities_a0186b", {value1: rows.length - 5})}</span>` : ''}</div><details class="performance-exact"><summary><span data-i18n="performance.exact_values_29bdd9">Exact values</span></summary><table><thead><tr><th>${(kind ? window.DevCoordinatorI18n.markup("performance.plan_item_kind_4accd6") : window.DevCoordinatorI18n.markup("performance.activity_38da15"))}</th><th><span data-i18n="performance.measured_tokens_ca4840">Measured tokens</span></th><th><span data-i18n="performance.share_29887a">Share</span></th></tr></thead><tbody>${rows.map(([key, value]) => `<tr><td>${translated(() => label(key))}</td><td><span class="performance-exact-value">${translated(() => integer(value.measured))}</span>${value.exact == null ? window.DevCoordinatorI18n.markup("performance.partial_27f7a4") : ''}</td><td>${sum ? window.DevCoordinatorI18n.formatted('percent', value.measured / sum, { minimumFractionDigits: 1 }) : '—'}</td></tr>`).join('')}</tbody></table></details></section>`;
    }
    function activityComponentSources(usage, values, scoped) {
      if (scoped || !usage?.activities?.length) return null;
      const fields = ['input_tokens', 'cached_input_tokens', 'cache_write_tokens', 'uncached_input_tokens', 'output_tokens', 'reasoning_tokens', 'input_usd_micros', 'cached_input_usd_micros', 'cache_write_usd_micros', 'output_usd_micros'];
      const sources = {};
      for (const [activity, measurement] of Object.entries(values || {})) {
        const rows = usage.activities.filter(row => row.activity === activity && row.total_tokens != null);
        const total = rows.reduce((sum, row) => sum + Number(row.total_tokens || 0), 0);
        if (!rows.length || total !== Number(measurement.measured)) continue;
        const source = {};
        for (const field of fields) {
          if (rows.every(row => row.cost && row.cost[field] != null)) source[field] = rows.reduce((sum, row) => sum + Number(row.cost[field] || 0), 0);
        }
        if (rows.every(row => row.cost?.status)) source.status = rows.every(row => row.cost.status === rows[0].cost.status) ? rows[0].cost.status : 'partial';
        if (rows.every(row => row.cost?.basis)) source.basis = rows.every(row => row.cost.basis === rows[0].cost.basis) ? rows[0].cost.basis : 'api_equivalent';
        if (Object.keys(source).some(key => fields.includes(key))) sources[activity] = source;
      }
      return sources;
    }
    function costMatrix(usage) {
      const activityRows = usage.activities || [];
      if (!activityRows.length) return '';
      const phases = new Map();
      for (const row of activityRows) {
        if (!phases.has(row.activity)) phases.set(row.activity, new Set());
        if (row.phase) phases.get(row.activity).add(row.phase);
      }
      const rowLabel = row => phases.get(row.activity).size > 1 && row.phase
        ? `${activityLabel(row.activity)} · ${window.DevCoordinatorI18n.t('common.phase_' + row.phase)}`
        : activityLabel(row.activity);
      const note = missingRates(usage.totals?.cost) ? 'missingRatesNote'
        : activityRows.some(row => row.cost?.model_requests == null || costStatus(row.cost) === 'unavailable') ? 'missingBreakdownNote' : null;
      return `<section class="performance-cost-matrix"><div class="performance-section-head"><div><h2>${message("activityBreakdown")}</h2><p class="muted">${message("activityCostNote")}</p></div><small class="muted">${message(usage.totals?.cost?.processing_tier === 'standard' ? 'standardBasis' : 'apiEquivalentCost')}</small></div><div class="tablewrap"><table><thead><tr><th>${message("activity_38da15")}</th><th>${window.DevCoordinatorI18n.markup("common.label_tokens")}</th><th>${window.DevCoordinatorI18n.markup("common.apiEquivalentUsd")}</th><th>${window.DevCoordinatorI18n.markup('performance.requests')}</th><th>${window.DevCoordinatorI18n.markup('performance.costData')}</th></tr></thead><tbody>${activityRows.map(row => `<tr><td>${translated(() => rowLabel(row))}</td><td>${tokenDetail(() => rowLabel(row), { measured: row.total_tokens, exact: usage.coverage.state === 'complete' ? row.total_tokens : null }, row.cost)}</td><td><strong>${translated(() => costAmount(row.cost))}</strong></td><td>${row.cost?.model_requests == null ? window.DevCoordinatorI18n.markup('performance.notRecorded') : translated(() => integer(row.cost.model_requests))}</td><td><span class="performance-status ${costStatus(row.cost)}">${window.DevCoordinatorI18n.computedMarkup(() => costAvailability(row.cost, true))}</span></td></tr>`).join('')}</tbody></table></div>${note ? `<p class="performance-cost-note muted" data-performance-cost-note>${window.DevCoordinatorI18n.markup('performance.' + note)}</p>` : ''}</section>`;
    }
    function selection(repositoryId) {
      let session = sessions.get(repositoryId);
      const now = Date.now();
      if (!session) { session = { end: now, lifetimeEnd: now, range: '7d', scroll: 0 }; if (sessions.size >= 16) sessions.delete(sessions.keys().next().value); sessions.set(repositoryId, session); }
      const query = new URLSearchParams(location.hash.split('?')[1] || '');
      const range = ['7d', '30d', '90d', 'custom'].includes(query.get('range')) ? query.get('range') : session.range;
      const parsedEnd = Number(query.get('to'));
      const end = query.has('to') && Number.isSafeInteger(parsedEnd) && parsedEnd > 0 ? Math.min(parsedEnd, Date.now()) : session.end;
      const parsedStart = Number(query.get('from'));
      const start = query.has('from') && Number.isSafeInteger(parsedStart) && parsedStart >= 0 && parsedStart < end ? parsedStart : Math.max(0, end - (parseInt(range, 10) || 7) * DAY);
      session.end = end; session.range = range;
      const recordedTo = Number(query.get('recordedTo'));
      if (query.has('recordedTo') && Number.isSafeInteger(recordedTo) && recordedTo > 0) session.lifetimeEnd = Math.min(recordedTo, now);
      const reference = query.get('review');
      return { session, range, start, end, reference };
    }
    function prepare(repositoryId, signal) {
      if (!repositoryId || signal.aborted || !identity()?.administrator) return null;
      const { session, range, start, end, reference } = selection(repositoryId);
      const query = new URLSearchParams({ range, from: String(start), to: String(end), recordedTo: String(session.lifetimeEnd) });
      if (reference) query.set('review', reference);
      // Pin the exact scope before navigation metadata resolves. The renderer
      // consumes these two requests; it must not invent a second cutoff.
      const requested = navigation.parse();
      const route = requested.kind === 'project'
        ? navigation.projectHref(requested.projectId, 'performance', { repository: repositoryId, ...Object.fromEntries(query) })
        : `${location.hash.split('?')[0]}?${query}`;
      if (location.hash !== route) history.replaceState(history.state, '', route);
      const reads = new Map();
      for (const params of [
        { repository_id: repositoryId, window_start_ms: start, window_end_ms: end, outcome_limit: 5, totals_only: true },
        { repository_id: repositoryId, window_start_ms: 0, window_end_ms: session.lifetimeEnd, totals_only: true },
      ]) {
        const key = `performance.overview:${JSON.stringify(params)}`;
        const saved = cache.get(key);
        const pending = saved && Date.now() - saved.at < 60000 ? Promise.resolve(saved.data) : api('performance.overview', params);
        // A navigation failure/abort may prevent the renderer consuming this read.
        pending.catch(() => {});
        reads.set(key, pending);
      }
      return { signal, reads };
    }
    async function render(root, repositoryId, signal, prepared = null) {
      const heading = `<h1><a class="destination-link" href="${esc(navigation.featureHref('performance', repositoryId))}"><span data-i18n="performance.performance_442ade">Performance</span></a></h1>`;
      if (!identity()?.administrator) { root.innerHTML = heading + "<p class=\"notice\"><span data-i18n=\"performance.administrator_access_is_required_to_read_perform_81e663\">Administrator access is required to read performance reviews.</span></p>"; return; }
      if (!repositoryId) { root.innerHTML = heading + "<p><span data-i18n=\"performance.no_repository_is_selected_386f0c\">No repository is selected.</span></p>"; return; }
      const { session, range, start, end, reference } = selection(repositoryId);
      const active = () => !signal.aborted && root.querySelector('[data-performance-page]');
      const find = name => root.querySelector(`[data-performance-${name}]`);
      const requests = { repository_id: repositoryId, window_start_ms: start, window_end_ms: end, outcome_limit: 5 };
      const periodHeadlineKey = `performance.overview:${JSON.stringify({ ...requests, totals_only: true })}`;
      let currentUsage = null; let reviewData = null; let historyBefore = session.history?.next_before ?? null; let revisionBefore = null;
      const refreshTimers = new Map();
      let loadingProgress;
      const headlinesReady = { period: false, lifetime: false };
      let detailsStarted = false;
      let reviewStarted = false;
      let periodMeasurement = null;
      let periodDetailsReady = false;
      function route(review, overrides = {}) {
        const p = new URLSearchParams({ range, from: String(start), to: String(end), recordedTo: String(session.lifetimeEnd), ...overrides });
        if (review) p.set('review', review);
        return navigation.featureHref('performance', repositoryId, p);
      }
      // Reloads must consume the same exact query, including a read still in progress.
      if (location.hash !== route(reference)) history.replaceState(history.state, '', route(reference));
      function navigate(review, overrides) {
        if (!reference) session.scroll = window.scrollY;
        location.hash = route(review, overrides);
      }
      function errorPanel(target, message, retry) {
        target.innerHTML = `<p role="alert">${esc(message)}</p><button type="button" class="btn btn-small"><span data-i18n="performance.retry_942087">Retry</span></button>`;
        target.querySelector('button').addEventListener('click', retry);
      }
      function clearRefresh(name) {
        window.clearTimeout(refreshTimers.get(name));
        refreshTimers.delete(name);
      }
      function needsRefresh(data) {
        const coverage = data?.usage?.coverage || data?.coverage;
        return usageRefreshPending(coverage);
      }
      const pendingMeasurements = coverage => coverage?.state === 'unavailable' && usageRefreshPending(coverage);
      function scheduleRefresh(name, readAgain, waiting) {
        if (refreshTimers.has(name) || signal.aborted) return;
        refreshTimers.set(name, window.setTimeout(() => {
          refreshTimers.delete(name);
          if (active()) readAgain(true);
        }, waiting ? 5000 : 0));
      }
      async function read(operation, params, useCache = true) {
        // A refresh updates the same period instead of caching a second version.
        const scope = { ...params }; delete scope.wait_for_refresh;
        const key = `${operation}:${JSON.stringify(scope)}`; const saved = cache.get(key);
        if (useCache && saved && Date.now() - saved.at < 60000) return saved.data;
        loadingProgress.begin(key, operation === 'performance.reviews');
        try {
          const pending = useCache && prepared?.signal === signal ? prepared.reads.get(key) : null;
          prepared?.reads.delete(key);
          const data = await (pending || api(operation, params));
          if (active()) {
            const coverage = data.usage?.coverage || data.coverage;
            // Completed rich data replaces this same-period headline. An older
            // headline response must not resurrect progress after its retry is retired.
            if (key === periodHeadlineKey && periodDetailsReady) loadingProgress.finish(key);
            else loadingProgress.update(key, coverage);
            if (!window.DevCoordinatorUsageLoading.pending(coverage)) {
              if (cache.size >= 32) cache.delete(cache.keys().next().value);
              cache.set(key, { at: Date.now(), data });
            }
          }
          return data;
        } catch (error) { loadingProgress.finish(key); throw error; }
      }
      const previousHeight = root.querySelector("[data-performance-page]") ? root.getBoundingClientRect().height : 0;
      if (previousHeight) root.style.minHeight = previousHeight + "px";
      root.innerHTML = `<section data-performance-page><div class="performance-top"><header class="performance-heading"><h1><a class="destination-link" href="${esc(navigation.featureHref('performance', repositoryId))}"><span data-i18n="performance.performance_442ade">Performance</span></a></h1><div class="performance-controls"><div class="performance-range" aria-label="Overview period" data-i18n-attrs='{"aria-label":"performance.overview_period_80309e"}'>${['7d', '30d', '90d'].map(value => `<button type="button" class="btn btn-small" data-performance-range="${value}" aria-pressed="${range === value}">${value}</button>`).join('')}<button type="button" class="btn btn-small" data-performance-custom-open aria-label="Custom dates" data-i18n-attrs='{"aria-label":"performance.custom_dates_9c855c"}'><span class="ti ti-calendar performance-action-icon" aria-hidden="true"></span><span class="performance-action-label" data-i18n="performance.custom_494ca7">Custom</span></button><dialog class="performance-date-dialog"><form><h2><span data-i18n="performance.custom_dates_9c855c">Custom dates</span></h2><label><span data-i18n="performance.from_utc_bec5d5">From (UTC)</span><input type="date" name="from" value="${day(start)}" required></label><label><span data-i18n="performance.through_utc_615e9f">Through (UTC)</span><input type="date" name="to" value="${day(end - 1)}" max="${day(Date.now())}" required></label><p role="alert"></p><button class="btn btn-primary" type="submit"><span data-i18n="performance.apply_dates_eb4a4d">Apply dates</span></button><button class="btn" type="button" data-performance-cancel-dates><span data-i18n="performance.cancel_19766e">Cancel</span></button></form></dialog></div><button type="button" class="btn btn-small" data-performance-refresh aria-label="Refresh" data-i18n-attrs='{"aria-label":"performance.refresh_0e9161"}'><span class="ti ti-refresh performance-action-icon" aria-hidden="true"></span><span class="performance-action-label" data-i18n="performance.refresh_0e9161">Refresh</span></button></div></header>
        <div class="performance-totals" aria-label="Repository totals" data-i18n-attrs='{"aria-label":"performance.repository_totals_3058a4"}'><div><span data-i18n="performance.summaryRecorded">Recorded</span><strong data-performance-lifetime aria-label="All recorded tokens" data-i18n-attrs='{"aria-label":"performance.all_recorded_tokens_998a8f"}'><span data-i18n="performance.loading_ba3bbb">Loading…</span></strong></div><div><span data-i18n="performance.summaryPeriod">Period</span><strong data-performance-period-total aria-label="Overview period tokens" data-i18n-attrs='{"aria-label":"performance.overview_period_tokens_9bcdf5"}'><span data-i18n="performance.loading_ba3bbb">Loading…</span></strong></div><div><span data-i18n="performance.apiEquivalentCost">API-equivalent cost</span><strong data-performance-period-cost><span data-i18n="performance.loading_ba3bbb">Loading…</span></strong><small data-performance-cost-status hidden>${message("standardBasis")}</small></div><div><span data-i18n="performance.summaryReviews">Reviews</span><strong data-performance-count><span data-i18n="performance.loading_ba3bbb">Loading…</span></strong></div></div></div>
        <div class="performance-scope"><div><h2 data-performance-scope-title ${reference ? '' : 'hidden'}>${(reference ? window.DevCoordinatorI18n.markup("performance.review_usage_c39675") : window.DevCoordinatorI18n.markup("performance.overview_usage_83f004"))}</h2><span data-performance-scope-total ${reference ? '' : 'hidden'}></span>${reference ? '' : `<span class="performance-window">${window.DevCoordinatorI18n.computedMarkup(() => period(start, end))}</span>`}${window.DevCoordinatorUsageLoading.markup()}</div><p class="performance-coverage muted" data-performance-coverage role="status"><span data-i18n="performance.loading_measurements_baea02">Loading measurements…</span></p>${reference ? "<button type=\"button\" class=\"btn btn-small\" data-performance-overview><span data-i18n=\"performance.return_to_overview_d8eeb2\">Return to overview</span></button>" : ''}</div>
        <div class="performance-distributions" data-performance-charts><p><span data-i18n="performance.loading_token_breakdowns_b62cda">Loading token breakdowns…</span></p></div>
        <div class="performance-workspace"><div class="performance-primary"><section class="performance-outcomes"><div class="performance-section-head"><h2><span data-i18n="performance.tokens_by_outcome_860e7c">Tokens by outcome</span></h2><span data-performance-outcome-count></span></div><div data-performance-outcomes><span data-i18n="performance.loading_outcomes_a12af3">Loading outcomes…</span></div><div data-performance-outcomes-more></div></section>
        <section class="performance-history"><h2><span data-i18n="performance.review_history_063ea2">Review history</span></h2><div data-performance-history><span data-i18n="performance.loading_reviews_510c76">Loading reviews…</span></div><div data-performance-history-more></div></section></div>
        <aside class="performance-reader" data-performance-reader tabindex="-1" aria-label="Selected performance review" data-i18n-attrs='{"aria-label":"performance.selected_performance_review_362d6a"}'>${reference ? "<p><span data-i18n=\"performance.loading_review_fc2441\">Loading review…</span></p>" : "<h2><span data-i18n=\"performance.review_details_1640b0\">Review details</span></h2><p class=\"muted\"><span data-i18n=\"performance.select_a_review_to_see_its_decisions_measurement_316280\">Select a review to see its decisions, measurements and evidence.</span></p>"}</aside></div></section>`;
      loadingProgress = window.DevCoordinatorUsageLoading.create({ target: () => find('page')?.querySelector('[data-usage-loading]'), signal });
      signal.addEventListener('abort', () => { for (const name of refreshTimers.keys()) clearRefresh(name); root.style.minHeight = ''; }, { once: true });
      root.querySelectorAll('[data-performance-range]').forEach(button => button.addEventListener('click', () => { const nextEnd = Date.now(); navigate(null, { range: button.dataset.performanceRange, from: String(nextEnd - parseInt(button.dataset.performanceRange, 10) * DAY), to: String(nextEnd) }); }));
      find('overview')?.addEventListener('click', () => navigate(null));
      find('refresh').addEventListener('click', () => {
        cache.clear(); session.history = null; session.periodUsage = null;
        const nextEnd = Date.now(); session.lifetimeEnd = nextEnd;
        const bounds = range === 'custom' ? {} : { from: String(Math.max(0, nextEnd - parseInt(range, 10) * DAY)), to: String(nextEnd) };
        history.replaceState(history.state, '', route(reference, bounds));
        window.render();
      });
      const form = root.querySelector('.performance-date-dialog form');
      const custom = root.querySelector('.performance-date-dialog');
      root.append(custom);
      find('custom-open').addEventListener('click', () => custom.showModal());
      custom.addEventListener('close', () => find('custom-open')?.focus());
      find('cancel-dates').addEventListener('click', () => custom.close());
      form.addEventListener('submit', event => { event.preventDefault(); const from = Date.parse(form.elements.from.value + 'T00:00:00Z'); const to = Math.min(Date.parse(form.elements.to.value + 'T00:00:00Z') + DAY, Date.now()); if (!Number.isFinite(from) || !Number.isFinite(to) || from < 0 || from >= to) { window.DevCoordinatorI18n.text(form.querySelector('[role=alert]'), "performance.choose_a_start_date_on_or_before_the_end_date_89966f"); return; } navigate(null, { range: 'custom', from: String(from), to: String(to) }); });
      function placeReader() {
        const reader = find('reader'); if (!reader || !reference) return;
        const selectedRow = [...find('history').querySelectorAll('[data-performance-select]')].find(link => link.dataset.performanceSelect.split('@')[0] === reference.split('@')[0])?.closest('tr');
        if (matchMedia('(max-width: 1000px)').matches && selectedRow) {
          let host = root.querySelector('.performance-inline-reader');
          if (!host) { host = document.createElement('tr'); host.className = 'performance-inline-reader'; host.innerHTML = '<td colspan="3"></td>'; selectedRow.after(host); }
          host.firstElementChild.append(reader);
        } else { root.querySelector('.performance-workspace').append(reader); root.querySelector('.performance-inline-reader')?.remove(); }
      }
      window.addEventListener('resize', placeReader, { signal });
      const openTokenPopover = () => root.querySelector('.performance-token-popover:not([hidden])');
      const placeOpenTokenPopover = () => {
        const popover = openTokenPopover();
        if (popover) placeTokenPopover(popover.previousElementSibling, popover);
      };
      document.addEventListener('dc2:localechange', placeOpenTokenPopover, { signal });
      window.addEventListener('resize', placeOpenTokenPopover, { signal });
      window.addEventListener('scroll', placeOpenTokenPopover, { signal, passive: true, capture: true });
      window.visualViewport?.addEventListener('resize', placeOpenTokenPopover, { signal });
      window.visualViewport?.addEventListener('scroll', placeOpenTokenPopover, { signal, passive: true });
      // The breakdown is non-modal. Let Tab move normally, including out of the page section.
      document.addEventListener('focusin', event => {
        const popover = openTokenPopover();
        if (popover && !popover.parentElement.contains(event.target)) {
          setTokenPopoverOpen(popover.previousElementSibling, popover, false);
        }
      }, { signal });
      document.addEventListener('keydown', event => {
        if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing) return;
        const popover = openTokenPopover();
        if (!popover) return;
        event.preventDefault();
        const button = popover.previousElementSibling;
        setTokenPopoverOpen(button, popover, false);
        button.focus({ preventScroll: true });
      }, { signal });
      root.addEventListener('click', event => {
        const button = event.target.closest('[data-performance-token-detail]');
        if (!button) return;
        const popover = root.querySelector('#' + CSS.escape(button.dataset.performanceTokenDetail));
        if (!popover) return;
        const open = openTokenPopover();
        if (open) setTokenPopoverOpen(open.previousElementSibling, open, false);
        if (open !== popover) setTokenPopoverOpen(button, popover, true);
      }, { signal });
      const showCoverage = usage => { window.DevCoordinatorI18n.bind(find('coverage'), () => `${coverageStatusText(usage.coverage)}${usage.outcomes.unattributed.operations ? ' · ' + window.DevCoordinatorI18n.t("performance.unattributedWork") : ''}`); };
      function showUsage(usage, append = false) {
        const previousUsage = currentUsage; currentUsage = usage;
        if (!reference) { session.periodUsage = { start, end, usage: append && previousUsage ? { ...usage, outcomes: { ...usage.outcomes, rows: [...previousUsage.outcomes.rows, ...usage.outcomes.rows] } } : usage }; currentUsage = session.periodUsage.usage; }
        const outcomes = usage.outcomes; const total = outcomes.totals.providerTotalTokens;
        const workstream = reference && reviewData?.review.record.workstreamId;
        // The producer scopes outcomes by workstream; its other rows remain repository-wide.
        const source = workstream ? outcomes.totals.cost : usage.totals;
        if (!append && pendingMeasurements(usage.coverage) && !total.measured) {
          showCoverage(usage);
          if (!reference && periodMeasurement) find('scope-total').textContent = amount(periodMeasurement.total_tokens);
          else window.DevCoordinatorI18n.text(find('scope-total'), 'performance.loading_measurements_baea02');
          find('charts').innerHTML = `<p>${window.DevCoordinatorI18n.markup('performance.loading_token_breakdowns_b62cda')}</p>`;
          window.DevCoordinatorI18n.text(find('outcomes'), 'performance.loading_outcomes_a12af3');
          window.DevCoordinatorI18n.text(find('outcome-count'), 'performance.loading_ba3bbb');
          find('outcomes-more').innerHTML = '';
          return;
        }
        if (!append) {
          showCoverage(usage);
          find('scope-total').innerHTML = reference ? tokenDetail(() => text('reviewTotalLabel'), total, source) : esc(amount(total));
          const activitySources = activityComponentSources(usage, outcomes.totals.activities, Boolean(workstream));
          find('charts').innerHTML = distribution('tokensByActivity', outcomes.totals.activities, total, false, source, activitySources) + distribution('tokensByKind', outcomes.kinds, total, true, source) + (workstream ? '' : costMatrix(usage));
          find('outcomes').innerHTML = `<table class="performance-outcome-table"><thead><tr><th><span data-i18n="performance.outcome_4e80ab">Outcome</span></th><th><span data-i18n="performance.plan_item_kind_4accd6">Plan item kind</span></th><th><span data-i18n="performance.activity_mix_3b0dfb">Activity mix</span></th><th><span data-i18n="performance.total_tokens_e7601c">Total tokens</span></th><th>${window.DevCoordinatorI18n.markup("common.apiEquivalentUsd")}</th></tr></thead><tbody></tbody><tfoot><tr><th colspan="4">${window.DevCoordinatorI18n.markup(reference ? "performance.reviewTotalLabel" : "performance.periodTotalLabel")}</th><td>${tokenDetail(() => text(reference ? 'reviewTotalLabel' : 'periodTotalLabel'), total, source)}</td></tr></tfoot></table>`;
        }
        if (usage.coverage.state === 'unavailable' && !total.measured) find('charts').innerHTML = "<p class=\"muted\"><span data-i18n=\"performance.token_measurements_are_unavailable_for_this_peri_cd0465\">Token measurements are unavailable for this period.</span></p>";
        const body = find('outcomes').querySelector('tbody');
        const unassigned = { outcomeId: null, title: null, unattributed: true, effort: outcomes.unattributed };
        const rows = [...outcomes.rows, ...(!append && (outcomes.unattributed.operations || outcomes.unattributed.providerTotalTokens.measured) ? [unassigned] : [])];
        body.insertAdjacentHTML('beforeend', rows.map(row => `<tr><td data-label="Outcome" data-i18n-attrs='{"data-label":"performance.outcome_4e80ab"}'>${row.outcomeId && row.title ? `<a href="${esc(navigation.featureHref('plan', repositoryId, { task: row.outcomeId }))}">${esc(row.title)}</a>` : (row.unattributed ? window.DevCoordinatorI18n.markup("performance.kind_unattributed") : row.title ? esc(row.title) : window.DevCoordinatorI18n.markup("performance.outcome_no_longer_available_a63b43"))}</td><td data-label="Plan item kind" data-i18n-attrs='{"data-label":"performance.plan_item_kind_4accd6"}'>${row.outcomeId ? (itemKinds.has(row.kind) ? window.DevCoordinatorI18n.computedMarkup(() => kindLabel(row.kind)) : window.DevCoordinatorI18n.markup("performance.unknown_kind_2a60d8")) : esc('—')}</td><td data-label="Activity mix" data-i18n-attrs='{"data-label":"performance.activity_mix_3b0dfb"}'>${mix(row.effort.activities, row.effort.providerTotalTokens.measured)}</td><td data-label="Total tokens" data-i18n-attrs='{"data-label":"performance.total_tokens_e7601c"}'>${tokenDetail(() => row.title || text('outcomeTotal'), row.effort.providerTotalTokens, row.effort.cost)}</td><td data-label="${esc(window.DevCoordinatorI18n.t('common.apiEquivalentUsd'))}" data-i18n-attrs='{"data-label":"common.apiEquivalentUsd"}'><strong>${translated(() => costAmount(row.effort.cost))}</strong></td></tr>`).join(''));
        if (!rows.length && !append) body.innerHTML = "<tr><td colspan=\"4\"><span data-i18n=\"performance.no_measured_outcomes_for_this_period_e905c6\">No measured outcomes for this period.</span></td></tr>";
        window.DevCoordinatorI18n.bind(find('outcome-count'), () => window.DevCoordinatorI18n.t("performance.value1_attributed_outcomes_6e3dca", {value1: outcomes.totalRows}));
        find('outcomes-more').innerHTML = outcomes.nextCursor ? "<button type=\"button\" class=\"btn btn-small\"><span data-i18n=\"performance.load_more_outcomes_408c45\">Load more outcomes</span></button>" : '';
        find('outcomes-more').querySelector('button')?.addEventListener('click', async event => {
          event.currentTarget.disabled = true;
          try { const data = reference ? await read('performance.review', { repository_id: repositoryId, reference, outcome_cursor: currentUsage.outcomes.nextCursor, outcome_limit: 5 }, false) : await read('performance.overview', { ...requests, outcome_cursor: currentUsage.outcomes.nextCursor }, false); if (active()) showUsage(data.usage, true); }
          catch (error) { if (active()) errorPanel(find('outcomes-more'), error.message, () => { cache.clear(); window.render(); }); }
        });
      }
      function evidenceMarkup(item) {
        const ref = item.source; let href = null;
        if (item.available && ref.kind === 'outcome') href = navigation.featureHref('plan', repositoryId, { task: ref.reference });
        if (item.available && ref.kind === 'decision') href = navigation.featureHref('decisions', repositoryId, { q: ref.reference });
        if (item.available && ref.kind === 'run' && ref.reference.includes('/')) { const [worktree, run] = ref.reference.split('/'); href = navigation.featureHref('tests', repositoryId, { run, worktree }); }
        return `<li>${item.available && ref.kind === 'release' ? `<button class="btn btn-small" type="button" data-performance-release="${esc(ref.reference)}"><span data-i18n="performance.view_delivery_evidence_c18555">View delivery evidence</span></button>` : ''}${href ? `<a href="${esc(href)}">${esc(item.title)}</a>` : `<strong>${esc(item.title)}</strong>`}${!item.available ? "<span class=\"muted\"> <span data-i18n=\"performance.evidence_unavailable_492fe7\">· Evidence unavailable</span></span>" : ''}${item.body ? `<p>${esc(item.body)}</p>` : ''}</li>`;
      }
      function comparisonMetrics(comparison) {
        const { efficiency, metrics, verified_improvement } = comparison;
        const rows = efficiency ? [efficiency.design_time_ms, efficiency.api_cost_usd_micros, ...metrics] : metrics;
        const labels = {
          design_time_ms: 'performance.timeToOutcome',
          api_cost_usd_micros: 'performance.apiEquivalentCost',
          tokens: 'common.label_tokens',
          active_agent_ms: 'performance.label_active_agent_time',
          elapsed_execution_ms: 'performance.label_elapsed_execution_time',
          recorded_wait_ms: 'performance.label_recorded_waiting_time',
        };
        return rows.map(metric => {
          const price = metric.metric === 'api_cost_usd_micros';
          const time = !price && metric.metric !== 'tokens';
          const title = () => window.DevCoordinatorI18n.t(labels[metric.metric]);
          const format = value => price ? usd(value.exact) : amount(value, time);
          const max = Math.max(metric.before.measured, metric.after.measured, 1);
          const values = [['Before', metric.before], ['After', metric.after]].map(([label, value]) => {
            const side = () => window.DevCoordinatorI18n.label(label);
            const meter = value.exact == null && !value.measured ? '' : `<meter min="0" max="${max}" value="${value.measured}" ${liveAttribute("aria-label", () => `${title()} · ${side()} · ${format(value)}`)}></meter>`;
            return `<div><span>${translated(side)}</span><strong>${translated(() => format(value))}</strong>${meter}</div>`;
          }).join('');
          const change = Math.abs(metric.reduction);
          const delta = metric.reduction == null ? message('incomplete_measurement_3407ad')
            : message(metric.reduction > 0 ? 'reduction' : metric.reduction < 0 ? 'increase' : 'status_unchanged')
              + (change ? ' ' + translated(() => price ? usd(change) : time ? durationMs(change) : compactNumber(change)) : '')
              + (metric.reduction_percent == null ? '' : ` (${Math.abs(metric.reduction_percent).toFixed(1)}%)`);
          return `<div class="performance-metric"><h4>${translated(title)}</h4><div class="performance-before-after">${values}</div><p class="${metric.reduction > 0 && verified_improvement ? 'performance-gain' : 'muted'}">${delta}</p></div>`;
        }).join('');
      }
      function showReview(data) {
        reviewData = data; const r = data.review; const e = r.record.experiment;
        window.DevCoordinatorI18n.bind(find('scope-title'), () => window.DevCoordinatorI18n.t("performance.review_usage_value1_a681eb", {value1: period(r.record.windowStartMs, r.record.windowEndMs)}));
        showUsage(data.usage);
        const text = (title, value) => value ? `<h3>${window.DevCoordinatorI18n.computedMarkup(() => window.DevCoordinatorI18n.label(title))}</h3><p>${esc(value)}</p>` : '';
        find('reader').innerHTML = `<div class="performance-section-head"><h2>${window.DevCoordinatorI18n.computedMarkup(() => date(r.recorded_at_ms))} · ${message("review_c97ace")}</h2>${badge(e.disposition)}</div><p class="muted">${message("reviewRevision", { number: r.revision })}${(r.completed ? '' : window.DevCoordinatorI18n.markup("performance.review_in_progress_bf2daa"))}</p>${e.chosenAction ? `<h3>${message('decisionHeading')}</h3><p>${esc(e.chosenAction)}</p>` : ''}
          <section class="performance-comparison"><h3><span data-i18n="performance.performance_comparison_fc2574">Performance comparison</span></h3>${data.comparisons.length ? data.comparisons.map(comparison => `<div>${comparison.verified_improvement ? "<strong class=\"performance-gain\"><span data-i18n=\"performance.verified_improvement_70cd1e\">Verified improvement</span></strong>" : "<strong><span data-i18n=\"performance.comparison_not_verified_as_an_improvement_63ee70\">Comparison not verified as an improvement</span></strong>"}<p class="muted">${window.DevCoordinatorI18n.computedMarkup(() => period(comparison.window_start_ms, comparison.window_end_ms))}</p>${comparisonMetrics(comparison)}<p class="muted">${esc(comparison.explanation)}</p></div>`).join('') : "<p class=\"muted\"><span data-i18n=\"performance.no_verified_before_and_after_measurements_are_re_8de459\">No verified before-and-after measurements are recorded for this review.</span></p>"}</section>
          <details open><summary><span data-i18n="performance.reasoning_and_alternatives_db7b7b">Reasoning and alternatives</span></summary>${text('Hypothesis', e.hypothesis)}<h3><span data-i18n="performance.alternatives_considered_73534c">Alternatives considered</span></h3><ul>${e.alternatives.map(value => `<li>${esc(value)}</li>`).join('')}</ul>${text('Rationale', e.reason)}${text('Baseline', e.baseline.interpretation)}${text('Comparison', e.comparison?.narrative)}${text('Changed inputs', e.comparison?.inputChangeReason)}${text('Success criteria', e.successCriteria)}${text('Revert condition', e.rollbackCondition)}${e.observations.map(o => text(activityLabel(o.kind), o.interpretation)).join('')}</details>
          <details><summary><span data-i18n="performance.evidence_and_measurement_coverage_5fff3b">Evidence and measurement coverage</span></summary><ul class="performance-evidence">${data.evidence.map(evidenceMarkup).join('')}</ul>${e.baseline.missingMeasurements.length ? `<h3><span data-i18n="performance.recorded_measurement_gaps_503313">Recorded measurement gaps</span></h3><ul>${e.baseline.missingMeasurements.map(gap => `<li>${window.DevCoordinatorI18n.computedMarkup(() => activityLabel(gap))}</li>`).join('')}</ul>` : ''}<p>${esc(data.usage.outcomes.basis)}</p></details>
          <details data-performance-revisions><summary><span data-i18n="performance.revision_history_5ae0d3">Revision history</span></summary><div data-performance-revision-list></div><div data-performance-revision-more></div></details>`;
        find('revisions').addEventListener('toggle', () => { if (find('revisions').open && !find('revision-list').children.length) loadRevisions(); });
        find('reader').querySelectorAll('[data-performance-release]').forEach(button => button.addEventListener('click', async () => {
          button.disabled = true;
          try { const receipt = await api('release.evidence', { reference: button.dataset.performanceRelease });
            if (active() && button.isConnected) { const info = document.createElement('p'); window.DevCoordinatorI18n.bind(info, () => receipt.target + ' · ' + window.DevCoordinatorI18n.t(receipt.qualified ? 'performance.verifiedDelivery' : 'performance.verificationPending') + (receipt.verified_at_ms ? ' · ' + date(receipt.verified_at_ms) : ''));
              if (receipt.access && /^https?:\/\//.test(receipt.access)) { const link = document.createElement('a'); link.href = receipt.access; window.DevCoordinatorI18n.text(link, "performance.open_delivered_result_93d4e9"); info.append(' · ', link); } button.after(info); button.remove(); }
          } catch (error) { if (active() && button.isConnected) { button.disabled = false; button.parentElement.querySelector('[role=alert]')?.remove(); const message = document.createElement('p'); message.setAttribute('role','alert'); window.DevCoordinatorI18n.bind(message, () => error.message); button.after(message); } }
        }));
        placeReader();
        if (session.focusReview) { window.scrollTo({ top: session.activationScroll || 0 }); find('reader').focus({ preventScroll: true }); if (matchMedia('(max-width: 1000px)').matches) find('reader').querySelector('h2').scrollIntoView({ block: 'nearest' }); session.focusReview = false; }
      }
      async function loadRevisions(more = false) {
        try { const data = await read('performance.reviews', { repository_id: repositoryId, record_id: reviewData.review.record_id, ...(more ? { before: revisionBefore } : {}) }); if (!active()) return; revisionBefore = data.next_before;
          find('revision-list').insertAdjacentHTML('beforeend', data.records.map(({ review }) => `<p><a href="${esc(route(review.reference))}"${review.reference === reference ? ' aria-current="true"' : ''}>${message("reviewRevision", { number: review.revision })} · ${window.DevCoordinatorI18n.computedMarkup(() => date(review.recorded_at_ms))}</a> ${badge(review.record.experiment.disposition)}</p>`).join(''));
          find('revision-more').innerHTML = revisionBefore ? "<button class=\"btn btn-small\" type=\"button\"><span data-i18n=\"performance.earlier_revisions_e54f55\">Earlier revisions</span></button>" : ''; find('revision-more').querySelector('button')?.addEventListener('click', () => loadRevisions(true));
        } catch (error) { if (active()) errorPanel(find('revision-list'), error.message, () => loadRevisions()); }
      }
      async function loadHistory(more = false) {
        try { const data = !more && session.history ? session.history : await read('performance.reviews', { repository_id: repositoryId, ...(more ? { before: historyBefore } : {}) }); if (!active()) return; historyBefore = data.next_before; session.history = more && session.history ? { ...data, records: [...session.history.records, ...data.records] } : data; find('count').textContent = String(data.total_reviews);
          if (!more) find('history').innerHTML = data.records.length ? "<table><thead><tr><th><span data-i18n=\"performance.date_99c40a\">Date</span></th><th><span data-i18n=\"performance.review_decision_beaf31\">Review decision</span></th><th><span data-i18n=\"performance.status_920e41\">Status</span></th></tr></thead><tbody></tbody></table>" : "<p class=\"muted\"><span data-i18n=\"performance.no_performance_reviews_have_been_recorded_for_th_5e849a\">No performance reviews have been recorded for this repository.</span></p>";
          find('history').querySelector('tbody')?.insertAdjacentHTML('beforeend', data.records.map(({ review, revision_count }) => `<tr${review.record_id === reference?.split('@')[0] ? ' class="selected"' : ''}><td>${window.DevCoordinatorI18n.computedMarkup(() => date(review.recorded_at_ms))}</td><td><a data-performance-select="${esc(review.reference)}" href="${esc(route(review.reference))}">${esc(review.record.experiment.chosenAction.length > 140 ? review.record.experiment.chosenAction.slice(0, 137) + "…" : review.record.experiment.chosenAction)}</a>${revision_count > 1 ? `<small>${window.DevCoordinatorI18n.markup("performance.value1_revisions_ed2971", {value1: revision_count})}</small>` : ''}</td><td>${badge(review.record.experiment.disposition)}</td></tr>`).join(''));
          placeReader();
          find('history-more').innerHTML = historyBefore ? "<button type=\"button\" class=\"btn btn-small\"><span data-i18n=\"performance.load_earlier_reviews_48a029\">Load earlier reviews</span></button>" : ''; find('history-more').querySelector('button')?.addEventListener('click', event => { event.currentTarget.disabled = true; loadHistory(true); });
        } catch (error) { if (active()) { if (!more) window.DevCoordinatorI18n.text(find('count'), "performance.unavailable_ca1844"); errorPanel(more ? find('history-more') : find('history'), error.message, () => loadHistory(more)); } }
      }
      root.addEventListener('click', event => { if (event.target.closest('[data-performance-select]')) { session.focusReview = true; session.activationScroll = window.scrollY; if (!reference) session.scroll = window.scrollY; } }, { signal });
      function startDetails() {
        if (!active() || detailsStarted || !headlinesReady.period || !headlinesReady.lifetime) return;
        detailsStarted = true;
        void loadPeriod();
        startReview();
      }
      function startReview() {
        if (!active() || !reference || reviewStarted) return;
        reviewStarted = true;
        void loadReview();
      }
      function showPeriodTotal(data, headline = false) {
        const pending = pendingMeasurements(data.usage?.coverage || data.coverage) && !data.total_tokens.measured;
        if (data.total_tokens.exact != null || data.total_tokens.measured) periodMeasurement = data;
        // A rich read may still be queued after the exact headline has arrived.
        if (pending && periodMeasurement) return;
        const measured = periodMeasurement || data;
        const target = find('period-total');
        const open = target.querySelector('.performance-token-popover:not([hidden])');
        const focused = target.contains(document.activeElement);
        target.innerHTML = pending ? window.DevCoordinatorI18n.markup('performance.loading_ba3bbb') : tokenDetail(() => text('periodTotalLabel'), measured.total_tokens, measured.totals);
        if (open) {
          const popover = target.querySelector('.performance-token-popover');
          if (popover) setTokenPopoverOpen(target.querySelector('button'), popover, true);
          if (focused) target.querySelector('button')?.focus({ preventScroll: true });
        }
        const costPending = pending || headline && data.cost?.estimated_usd_micros == null;
        const costTarget = find('period-cost');
        costTarget.innerHTML = costPending ? window.DevCoordinatorI18n.markup('performance.loading_ba3bbb') : data.cost?.estimated_usd_micros != null ? esc(costAmount(data.cost)) : window.DevCoordinatorI18n.computedMarkup(() => costAvailability(data.cost));
        costTarget.classList.toggle('performance-cost-unavailable', costPending || data.cost?.estimated_usd_micros == null);
        const basisLabel = () => text(data.cost?.processing_tier === 'standard' ? 'standardBasis' : 'apiEquivalentCost');
        const basis = () => costPending ? basisLabel() : `${costState(data.cost)} · ${basisLabel()}`;
        window.DevCoordinatorI18n.bind(find('cost-status'), basis);
        window.DevCoordinatorI18n.bind(costTarget, basis, 'title');
      }
      async function loadPeriodHeadline(waitForRefresh = false) {
        try {
          const data = await read('performance.overview', { ...requests, totals_only: true, ...(waitForRefresh ? { wait_for_refresh: true } : {}) }, !waitForRefresh);
          if (!active() || periodDetailsReady) return;
          showPeriodTotal(data, true);
          if (!reference) {
            find('scope-total').innerHTML = pendingMeasurements(data.coverage) && !data.total_tokens.measured ? window.DevCoordinatorI18n.markup('performance.loading_measurements_baea02') : esc(amount(data.total_tokens));
            window.DevCoordinatorI18n.bind(find('coverage'), () => coverageStatusText(data.coverage));
          }
          if (needsRefresh(data)) scheduleRefresh('period-headline', loadPeriodHeadline, waitForRefresh);
          else clearRefresh('period-headline');
          if (!pendingMeasurements(data.coverage)) { headlinesReady.period = true; startDetails(); }
        } catch (error) {
          if (active()) { window.DevCoordinatorI18n.text(find('period-total'), 'performance.unavailable_ca1844'); headlinesReady.period = true; startDetails(); }
        }
      }
      async function loadPeriod(waitForRefresh = false) {
        try {
          const data = await read('performance.overview', waitForRefresh ? { ...requests, wait_for_refresh: true } : requests, !waitForRefresh);
          if (!active()) return;
          showPeriodTotal(data);
          if (!reference) {
            if (data.usage) showUsage(data.usage);
            if (session.scroll) window.scrollTo({ top: session.scroll });
          }
          if (needsRefresh(data)) scheduleRefresh('period', loadPeriod, waitForRefresh);
          else { clearRefresh('period'); clearRefresh('period-headline'); periodDetailsReady = true; loadingProgress.finish(periodHeadlineKey); }
        }
        catch (error) { if (active()) { if (!periodMeasurement) window.DevCoordinatorI18n.text(find('period-total'), "performance.unavailable_ca1844"); window.DevCoordinatorI18n.text(find('period-cost'), "performance.unavailable_ca1844"); if (!reference) { window.DevCoordinatorI18n.text(find('coverage'), "performance.measurements_could_not_be_loaded_77193b"); window.DevCoordinatorI18n.text(find('outcomes'), "performance.measurements_could_not_be_loaded_77193b"); errorPanel(find('charts'), error.message, loadPeriod); } } }
      }
      async function loadLifetime(waitForRefresh = false) {
        try {
          const data = await read('performance.overview', { repository_id: repositoryId, window_start_ms: 0, window_end_ms: session.lifetimeEnd, totals_only: true, ...(waitForRefresh ? { wait_for_refresh: true } : {}) }, !waitForRefresh);
          if (!active()) return;
          find('lifetime').innerHTML = pendingMeasurements(data.coverage) && !data.total_tokens.measured ? window.DevCoordinatorI18n.markup('performance.loading_ba3bbb') : tokenDetail(() => text('allRecordedTotal'), data.total_tokens, data.totals);
          find('lifetime').title = coverageStatusText(data.coverage);
          if (needsRefresh(data)) scheduleRefresh('lifetime', loadLifetime, waitForRefresh);
          else { clearRefresh('lifetime'); }
          if (!pendingMeasurements(data.coverage)) { headlinesReady.lifetime = true; startDetails(); }
        }
        catch (error) { if (active()) { window.DevCoordinatorI18n.text(find('lifetime'), "performance.unavailable_ca1844"); find('lifetime').title = error.message; headlinesReady.lifetime = true; startDetails(); } }
      }
      async function loadReview(waitForRefresh = false) {
        try { const data = await read('performance.review', { repository_id: repositoryId, reference, outcome_limit: 5 }, !waitForRefresh); if (!active()) return; showReview(data); if (needsRefresh(data)) scheduleRefresh('review', loadReview, waitForRefresh); else { clearRefresh('review'); } }
        catch (error) { if (active()) { errorPanel(find('reader'), error.message, loadReview); window.DevCoordinatorI18n.text(find('coverage'), "performance.review_measurements_are_unavailable_497d4e"); find('charts').innerHTML = ''; window.DevCoordinatorI18n.text(find('outcomes'), "performance.review_measurements_are_unavailable_497d4e"); } }
      }
      await Promise.allSettled([loadHistory(), loadPeriodHeadline(), loadLifetime()]);
      if (active()) {
        // The stored decision stays readable even when a source cannot yet
        // finish the two initial headline attempts.
        startReview();
        root.style.minHeight = '';
      }
    }
    return { render, prepare };
  }
  return { create };
})();
