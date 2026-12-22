'use strict';

window.DevCoordinatorProjectShell = (() => {
  const iconDefinitions = {
    folder: ['Folder', 'M3 7V5h6l3 3h9v12H3Z'],
    code: ['Code', 'm8 7-5 5 5 5m8-10 5 5-5 5m-3-13-2 16'],
    'app-window': ['App', 'M3 4h18v16H3Zm0 5h18M6 6.5h.01M9 6.5h.01'],
    world: ['Web', 'M3 12a9 9 0 1 0 18 0 9 9 0 1 0-18 0m0 0h18M12 3c-5 5-5 13 0 18 5-5 5-13 0-18'],
    rocket: ['Launch', 'm13 4 7-1-1 7-8 8-5-5Zm-6 7-4 1v5l4-1m6 1-1 4h5l1-4M5 19l-2 2m12-13h.01'],
    database: ['Data', 'M4 6c0-4 16-4 16 0s-16 4-16 0m0 0v12c0 4 16 4 16 0V6M4 12c0 4 16 4 16 0'],
    'device-desktop': ['Desktop', 'M4 4h16v12H4Zm5 16h6m-3-4v4'],
    'device-mobile': ['Mobile', 'M7 3h10v18H7Zm4 15h2'],
    tools: ['Tools', 'm14 6 4-3 3 3-3 4m-4-4L4 16l4 4 12-12M6 18l-3 3'],
    flask: ['Research', 'M9 3h6m-5 0v6l-5 9c-.5 1 .2 2 1.3 2h11.4c1.1 0 1.8-1 1.3-2l-5-9V3m-6 9h6'],
    palette: ['Design', 'M12 3a9 9 0 1 0 0 18h1.5a1.5 1.5 0 0 0 0-3H12a1.5 1.5 0 0 1 0-3h1a2 2 0 0 0 0-4h-1a2 2 0 0 1 0-4h1Z'],
    star: ['Favorite', 'm12 3 3 6 7 1-5 5 1 7-6-3-6 3 1-7-5-5 7-1Z'],
    plane: ['Flight', 'm12 3 2 7 7 4v2l-7-2v5l2 2-4-1-4 1 2-2v-5l-7 2v-2l7-4Z'],
    book: ['Docs', 'M12 5v16M3 3c4 0 7 1 9 2 2-1 5-2 9-2v16c-4 0-7-1-9 2-2-1-5-2-9-2Z'],
    'chart-bar': ['Analytics', 'M3 21h18M5 21V11h3v10m3 0V3h3v18m3 0v-7h3v7'],
    shield: ['Security', 'm12 3 9 4v5c0 5-6 8-9 10-3-2-9-5-9-10V7Zm-4 9 3 3 5-6'],
  };

  function repositoryIcon(name) {
    const path = (iconDefinitions[name] || iconDefinitions.folder)[1];
    return `<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="${path}"/></svg>`;
  }

  function create({ api, esc, identity, workspace, resetUsage, refresh }) {
    const nav = window.DevCoordinatorNavigation;
    const i18n = window.DevCoordinatorI18n;
    const shell = document.getElementById('console-workspace');
    const main = document.getElementById('main');
    const header = shell.querySelector('[data-project-context]');
    const title = shell.querySelector('[data-project-title]');
    const rail = document.getElementById('project-rail');
    const list = rail.querySelector('[data-project-list]');
    const search = rail.querySelector('[data-project-search]');
    const more = rail.querySelector('[data-project-more]');
    const status = rail.querySelector('[data-project-list-status]');
    const resize = rail.querySelector('[data-project-resize]');
    const overlay = shell.querySelector('[data-project-overlay]');
    const toggle = shell.querySelector('[data-project-toggle]');
    const close = rail.querySelector('[data-project-close]');
    const directory = document.getElementById('project-directory');
    const directoryToggle = shell.querySelector('[data-project-directory-toggle]');
    const repoPicker = header.querySelector('[data-repository-picker]');
    const repoSelect = header.querySelector('[data-project-repository]');
    const picker = header.querySelector('[data-worktree-picker]');
    const trigger = picker.querySelector('[data-worktree-trigger]');
    const menu = picker.querySelector('[data-worktree-menu]');
    const searchTree = menu.querySelector('[data-worktree-search]');
    const choices = menu.querySelector('[data-worktree-choices]');
    const repositoryPresentation = header.querySelector('#repository-presentation');
    const repositoryHeading = header.querySelector('#workspace-heading');
    const compact = matchMedia('(max-width: 760px)');
    const hostNav = document.getElementById('nav');
    let route;
    let routeSignal;
    let actor;
    let scope = {};
    let query = '';
    let projects = [];
    let cursor = '';
    let loaded = false;
    let loading = false;
    let issue = '';
    let generation = 0;
    let debounce;
    let drawerOpen = false;
    let directoryOpen = false;
    let collapsed = false;
    let preferredWidth = 0;
    let dragging;
    let background = [];

    function remember(key, value) {
      try { localStorage.setItem(key, value); } catch {}
    }
    try {
      preferredWidth = Number(localStorage.getItem('dc2-project-rail-width') || localStorage.getItem('dc2-repository-width')) || 0;
      collapsed = (localStorage.getItem('dc2-project-rail-collapsed') ?? localStorage.getItem('dc2-repository-collapsed')) === 'true';
    } catch {}

    const previousMarkup = new WeakMap();
    const hostLinks = nav.hostDestinations.map(({ view, href, label }) => {
      const anchor = document.createElement('a');
      anchor.href = href;
      anchor.dataset.view = view;
      if (nav.adminOnly(view)) anchor.id = 'nav-' + view;
      i18n.text(anchor, label);
      hostNav.append(anchor);
      return anchor;
    });
    function drawHosts() {
      const current = route?.kind === 'global' ? (route.view === 'glossary' ? 'glossary-shared' : route.view) : 'projects';
      for (const anchor of hostLinks) {
        const view = anchor.dataset.view;
        anchor.hidden = nav.adminOnly(view) && !identity()?.administrator;
        anchor.classList.toggle('active', view === current);
        if (view === current) anchor.setAttribute('aria-current', 'page');
        else anchor.removeAttribute('aria-current');
      }
    }
    drawHosts();

    function folder() { return '<span class="pe-icon pe-icon-folder" aria-hidden="true"></span>'; }
    function destination(inputView, projectId = route.projectId) {
      const params = {};
      if (projectId === route.projectId) {
        if (scope.repository) params.repository = scope.repository;
        if (scope.tree && nav.worktreeViews.has(inputView)) params.tree = scope.tree;
        if (nav.sourceViews.has(inputView)) {
          if (scope.branch) params.branch = scope.branch;
          if (scope.checkout) params.checkout = scope.checkout;
        }
      }
      return nav.projectHref(projectId, inputView, params);
    }

    function selectedRepository() {
      return route?.repositories?.find(item => item.repository_id === route.repositoryId) || null;
    }

    function repositoryDisplayName(record = selectedRepository()) {
      return record?.presentation?.display_name || record?.repository_name || record?.name || '';
    }

    function sourceRows() {
      return route?.status?.repositories.map(source => route.repositories.find(row => row.repository_id === source.repository_id) || source) || [];
    }

    function treeLabel(tree) {
      return tree.branch_name || tree.worktree_id;
    }

    function updateTreeCaption() {
      const source = sourceRows().find(record => record.repository_id === route.sourceRepositoryId);
      const detail = route.tree ? treeLabel(route.tree)
        : route.repositoryId !== route.sourceRepositoryId ? repositoryDisplayName() : i18n.t('shell.allTrees');
      const label = [repositoryDisplayName(source || null), detail].filter(Boolean).join(' / ');
      trigger.querySelector('[data-worktree-caption]').textContent = label;
      trigger.title = label;
    }

    const expanded = new Map();
    let treeSearchTimer;
    function treeIcon(name) {
      return '<span class="pe-icon pe-icon-' + name + '" aria-hidden="true"></span>';
    }

    function drawTrees(changedId) {
      const focused = document.activeElement;
      const focus = choices.contains(focused) && focused.dataset.treeFocus;
      const query = searchTree.value.trim().toLocaleLowerCase();
      const rows = sourceRows().filter(row => nav.visible(route.view, identity(), row.permissions));
      // An in-flight lookup may finish between pointerdown and click on a
      // sibling. Keep the repository buttons and unrelated results mounted.
      const groups = new Map([...choices.children].map(node => [node.dataset.worktreeGroup, node]));
      for (const row of rows) {
        const id = row.repository_id;
        let container = groups.get(id);
        if (container && changedId && changedId !== id) continue;
        const selected = id === route.sourceRepositoryId;
        const group = expanded.get(id);
        const name = repositoryDisplayName(row);
        const current = selected && !route.tree && id === route.repositoryId;
        const mark = active => active ? treeIcon('circle-check') : '';
        const trees = group?.items || [];
        const menuRows = trees.map(tree => {
          const key = tree.worktree_id;
          const active = selected && key === route.tree?.worktree_id && tree.repository_id === route.repositoryId;
          const primary = tree.primary ? '<small>' + i18n.markup('shell.primary_efe10c') + '</small>' : '';
          const label = treeLabel(tree);
          const ambiguous = tree.branch_name && trees.some(other => other !== tree && other.branch_name === label);
          return `<button type="button" class="worktree-row" data-pick-worktree="${esc(key)}" data-tree-focus="tree-${esc(key)}" aria-current="${active}" title="${esc(key)}">
            ${mark(active)}${treeIcon('git-branch')}<span>${esc(ambiguous ? label + ' · ' + key : label)}</span>${primary}</button>`;
        }).join('');
        const actionFocus = 'data-tree-focus="page-' + esc(id) + '"';
        const action = group?.error ? '<button type="button" data-worktree-retry ' + actionFocus + '>' + i18n.markup('common.retry_942087') + '</button>'
          : group?.loading ? '<span role="status" tabindex="-1" ' + actionFocus + '>' + i18n.markup('shell.loading_ba3bbb') + '</span>'
          : group?.cursor ? '<button type="button" data-worktree-more ' + actionFocus + '>' + i18n.markup('projects.moreCopies') + '</button>'
          : group && !trees.length ? '<span role="status" data-no-worktrees>' + i18n.markup(query ? 'shell.noMatchingTrees' : 'projects.noCopies') + '</span>' : '';
        if (!container) {
          container = document.createElement('div');
          container.dataset.worktreeGroup = id;
          container.innerHTML = `<button type="button" class="worktree-repository" data-worktree-repository="${esc(id)}" data-tree-focus="repo-${esc(id)}">
            ${treeIcon('chevron-right')}${treeIcon('database')}<strong>${esc(name)}</strong>
          </button><div data-worktree-results></div>`;
          choices.append(container);
        }
        const header = container.querySelector('[data-worktree-repository]');
        header.setAttribute('aria-expanded', String(!!group));
        header.firstElementChild.className = 'pe-icon pe-icon-chevron-' + (group ? 'down' : 'right');
        container.querySelector('[data-worktree-results]').innerHTML = group
          ? `<button type="button" class="worktree-row" data-pick-all data-tree-focus="all-${esc(id)}" aria-current="${current}">
            ${mark(current)}${treeIcon('file-text')}<span>${i18n.markup('shell.allTrees')}</span></button>
            ${menuRows}${action}` : '';
      }
      if (focus && !focused.isConnected) choices.querySelector('[data-tree-focus="' + CSS.escape(focus) + '"]')?.focus({preventScroll:true});
    }

    async function readTrees(id, more = false) {
      const query = searchTree.value.trim();
      const group = more ? expanded.get(id) : {items:[], cursor:null};
      if (!group || group.loading || more && !group.cursor) return;
      const previous = new Set(group.items.map(row => row.worktree_id));
      expanded.set(id, group);
      group.loading = true;
      group.error = false;
      drawTrees(id);
      const signal = routeSignal;
      const active = () => !signal.aborted && expanded.get(id) === group && query === searchTree.value.trim();
      try {
        const page = await workspace.worktrees(route.projectId, id, {
          ...(query ? {query} : {}), ...(group.cursor ? {after_worktree_id:group.cursor} : {}),
        },signal);
        if (!active()) return;
        const next = page.worktrees.filter(tree => nav.visible(route.view, identity(), {
          edit:['operator','administrator'].includes(tree.access_role), admin:tree.access_role === 'administrator',
        }));
        group.cursor = page.next_worktree_id;
        const items = new Map(group.items.map(row => [row.worktree_id, row]));
        if (!query && route.tree && id === route.sourceRepositoryId) items.set(route.tree.worktree_id, route.tree);
        for (const tree of next) items.set(tree.worktree_id, tree);
        group.items = [...items.values()];
        group.items.sort((a,b) => Number(b.primary) - Number(a.primary));
      } catch {
        if (active()) group.error = true;
      } finally {
        if (active()) {
          const pending = document.activeElement?.dataset.treeFocus === 'page-' + id;
          group.loading = false;
          drawTrees(id);
          if (pending && !group.error) {
            const first = group.items.find(row => !previous.has(row.worktree_id));
            const key = first ? 'tree-' + first.worktree_id : (group.cursor ? 'page-' : 'repo-') + id;
            choices.querySelector('[data-tree-focus="' + CSS.escape(key) + '"]')?.focus();
          }
        }
      }
    }

    function positionMenu() {
      if (!menu.matches(':popover-open')) return;
      const box = trigger.getBoundingClientRect();
      const left = Math.max(10, Math.min(box.left, innerWidth - menu.offsetWidth - 10));
      const top = Math.max(8, Math.min(box.bottom + 5, innerHeight - 208));
      menu.style.left = left + 'px';
      menu.style.top = top + 'px';
      menu.style.maxHeight = Math.max(120, innerHeight - top - 12) + 'px';
    }

    function closePicker(focus = false) {
      clearTimeout(treeSearchTimer);
      expanded.clear();
      if (menu.matches(':popover-open')) menu.hidePopover();
      trigger.setAttribute('aria-expanded', 'false');
      if (focus) trigger.focus({preventScroll:true});
    }
    menu.addEventListener('beforetoggle', event => {
      clearTimeout(treeSearchTimer);
      expanded.clear();
      trigger.setAttribute('aria-expanded', String(event.newState === 'open'));
      if (event.newState === 'closed') return;
      choices.replaceChildren();
      searchTree.value = '';
      void readTrees(route.sourceRepositoryId);
    });
    menu.addEventListener('toggle', event => {
      if (event.newState !== 'open') return;
      positionMenu();
      searchTree.focus({preventScroll:true});
    });
    window.addEventListener('resize', positionMenu);
    document.addEventListener('scroll', positionMenu, {capture:true, passive:true});
    menu.addEventListener('keydown', event => {
      if (event.key === 'Escape') { event.preventDefault(); closePicker(true); return; }
      if (!['ArrowDown', 'ArrowUp'].includes(event.key)) return;
      const controls = [searchTree, ...choices.querySelectorAll('button')];
      const n = controls.indexOf(document.activeElement);
      const delta = event.key === 'ArrowDown' ? 1 : -1;
      event.preventDefault();
      controls[(n + delta + controls.length) % controls.length].focus();
    });
    function searchWorktrees(event) {
      clearTimeout(treeSearchTimer);
      if (event.isComposing || !menu.matches(':popover-open')) return;
      // project.context bounds the query in UTF-8 bytes, not UTF-16 code units.
      const {read} = new TextEncoder().encodeInto(searchTree.value, new Uint8Array(200));
      if (read < searchTree.value.length) searchTree.value = searchTree.value.slice(0, read);
      treeSearchTimer = setTimeout(() => {
        const ids = expanded.size ? [...expanded.keys()] : [route.sourceRepositoryId];
        for (const id of ids) void readTrees(id);
      }, 120);
    }
    searchTree.addEventListener('input', searchWorktrees);
    searchTree.addEventListener('compositionend', searchWorktrees);
    choices.addEventListener('click', event => {
      const button = event.target.closest('button');
      if (!button) return;
      const id = button.closest('[data-worktree-group]').dataset.worktreeGroup;
      const group = expanded.get(id);
      if (button.hasAttribute('data-worktree-repository')) {
        if (expanded.delete(id)) drawTrees(id);
        else void readTrees(id);
        return;
      }
      if (button.hasAttribute('data-worktree-more') || button.hasAttribute('data-worktree-retry')) {
        void readTrees(id, !!group?.cursor);
        return;
      }
      const tree = group?.items.find(w => w.worktree_id === button.dataset.pickWorktree);
      if (!tree && !button.hasAttribute('data-pick-all')) return;
      closePicker(true);
      const repository = tree?.repository_id || id;
      const target = nav.projectHref(route.projectId, route.view, {repository, tree:tree?.worktree_id});
      resetUsage(repository);
      if (target === location.hash) {
        if (!tree && route.view === 'usage') refresh();
        return;
      }
      location.hash = target;
    });
    document.addEventListener('dc2:localechange', () => {
      if (!picker.hidden) updateTreeCaption();
      if (menu.matches(':popover-open')) drawTrees();
    });

    function updateRepositoryPresentation() {
      const record = selectedRepository();
      const displayName = repositoryDisplayName(record);
      repositoryHeading.textContent = displayName;
      const icon = record?.presentation?.icon;
      if (icon && icon !== 'folder') repositoryHeading.insertAdjacentHTML('afterbegin', repositoryIcon(icon));
      repositoryHeading.hidden = !picker.hidden || !displayName || (displayName === route?.project?.name && !icon);
      if (!picker.hidden) updateTreeCaption();
      repositoryPresentation.hidden = !((route?.kind === 'project' || route?.kind === 'unassigned') && record && identity()?.administrator === true);
      repoSelect.replaceChildren(...(route?.repositories || []).map(item => new Option(repositoryDisplayName(item), item.repository_id)));
      repoSelect.value = route?.repositoryId || '';
    }

    function openRepositoryPresentation() {
      const record = selectedRepository();
      if (!record || identity()?.administrator !== true) return;
      const defaultName = record.repository_name || record.name || route.project?.name || '';
      const currentName = record.presentation?.display_name || defaultName;
      const currentIcon = record.presentation?.icon || 'folder';
      const signal = routeSignal;
      const dialog = document.createElement('dialog');
      dialog.id = 'repository-presentation-dialog';
      dialog.className = 'repository-presentation-dialog';
      dialog.setAttribute('aria-labelledby', 'repository-presentation-title');
      dialog.innerHTML = `<form method="dialog"><h2 id="repository-presentation-title"><span data-i18n="shell.repository_appearance_c85fe7">Repository appearance</span></h2><label class="f"><span data-i18n="shell.name_in_console_ddff94">Name in Console</span><input name="display_name" maxlength="80" required value="${esc(currentName)}" placeholder="${esc(defaultName)}"></label><fieldset><legend><span data-i18n="shell.icon_a35abc">Icon</span></legend><div class="repository-icon-picker">${Object.keys(iconDefinitions).map(value => `<label><input type="radio" name="icon" value="${esc(value)}"${currentIcon === value ? ' checked' : ''}>${repositoryIcon(value)}<span>${i18n.markup('shell.icon_' + value)}</span></label>`).join('')}</div></fieldset><p class="muted"><span data-i18n="shell.the_repository_and_its_checkout_paths_stay_uncha_592111">The repository and its checkout paths stay unchanged.</span></p><p role="alert" hidden></p><div class="actions"><button class="btn btn-small" type="button" data-presentation-reset><span data-i18n="shell.use_defaults_41d83b">Use defaults</span></button><button class="btn" type="button" data-presentation-cancel><span data-i18n="shell.cancel_19766e">Cancel</span></button><button class="btn btn-primary" type="submit"><span data-i18n="shell.save_1509f5">Save</span></button></div></form>`;
      document.body.appendChild(dialog);
      const form = dialog.querySelector('form');
      const close = () => { if (dialog.open) dialog.close(); else dialog.remove(); };
      signal?.addEventListener('abort', close, {once:true});
      dialog.addEventListener('close', () => {
        signal?.removeEventListener('abort', close);
        dialog.remove();
        if (!signal?.aborted && !repositoryPresentation.hidden) repositoryPresentation.focus();
      });
      dialog.querySelector('[data-presentation-cancel]').addEventListener('click', close);
      dialog.querySelector('[data-presentation-reset]').addEventListener('click', () => {
        form.elements.display_name.value = defaultName;
        form.elements.icon.value = 'folder';
      });
      form.addEventListener('submit', async event => {
        event.preventDefault();
        const displayName = form.elements.display_name.value.trim();
        form.elements.display_name.setCustomValidity(!displayName || /[\u0000-\u001f\u007f-\u009f]/.test(displayName) ? 'Enter a repository name without control characters.' : '');
        if (!form.reportValidity()) return;
        const values = { repository_id: record.repository_id, display_name: displayName === defaultName ? null : displayName, icon: form.elements.icon.value === 'folder' ? null : form.elements.icon.value };
        for (const control of form.elements) control.disabled = true;
        try {
          const result = await api('repository.presentation.update', values, false);
          if (signal?.aborted) return;
          record.presentation = result?.display_name || result?.icon ? result : null;
          updateRepositoryPresentation();
          close();
        } catch (error) {
          const message = dialog.querySelector('[role=alert]');
          message.textContent = error.message || i18n.t('shell.could_not_save_repository_appearance_try_again_955cdd');
          message.hidden = false;
          for (const control of form.elements) control.disabled = false;
        }
      });
      dialog.showModal();
      form.elements.display_name.focus();
      form.elements.display_name.select();
    }

    function drawDirectory() {
      if (!route?.projectId) { directory.replaceChildren(); previousMarkup.delete(directory); return; }
      const repositories = route.repositories || [];
      const scoped = repositories.find(record => record.repository_id === scope.repository);
      const mayView = view => {
        if (scoped || !repositories.length) return nav.visible(view, identity(), scoped?.permissions);
        return repositories.some(item => nav.visible(view, identity(), item.permissions));
      };
      const focusedView = directory.contains(document.activeElement) && document.activeElement.dataset.projectView;
      const markup = nav.groups.map(({ key, views }) => {
        const visible = views.filter(mayView);
        if (!visible.length) return '';
        const name = key ? `<span class="project-group-label">${i18n.markup(nav.groupLabels[key])}</span>` : '';
        const links = visible.map(view => `<a href="${esc(destination(view))}" data-project-view="${view}"${route.view === view ? ' aria-current="page"' : ''}>${i18n.markup(nav.labels[view])}</a>`).join('');
        return `<div class="project-feature-group${views.includes(route.view) ? ' is-current' : ''}"${key ? '' : ' data-overview-group'}>${name}${links}</div>`;
      }).join('');
      if (previousMarkup.get(directory) === markup) return;
      previousMarkup.set(directory, markup);
      directory.innerHTML = markup;
      if (focusedView) directory.querySelector('[data-project-view="' + CSS.escape(focusedView) + '"]')?.focus({ preventScroll: true });
    }

    function updateSourceSelection({ branch, checkout, repository }) {
      if (route?.kind !== 'project' || !nav.sourceViews.has(route.view)) return;
      scope = { branch, checkout, repository };
      drawDirectory();
    }

    function projectLinks(rows, chooser) {
      return rows.map(project => {
        const id = project.project_id;
        const current = id === route.projectId;
        const attributes = chooser ? ' data-choose-project' : ' data-project-option';
        const extra = chooser && Number.isInteger(project.repository_count) ? `<small>${i18n.markup('shell.repositories_1e32af')} · ${i18n.formatted('number', project.repository_count)}</small>` : '';
        const target = route.home ? nav.projectHref(id, 'overview') : route.kind === 'chooser'
          ? nav.projectHref(id, route.view, route.params)
          : destination(route.view, id);
        return `<a${attributes} data-project-id="${esc(id)}" href="${esc(target)}" title="${esc(project.name)}"${current ? ' aria-current="page"' : ''}>${folder()}<span>${esc(project.name)}</span>${extra}</a>`;
      }).join('');
    }

    function restoreProjectFocus(container, markup) {
      if (previousMarkup.get(container) === markup) return;
      const id = container.contains(document.activeElement) && document.activeElement.closest('a')?.dataset.projectId;
      const scroll = container.scrollTop;
      previousMarkup.set(container, markup);
      container.innerHTML = markup;
      container.scrollTop = scroll;
      if (id) container.querySelector('[data-project-id="' + CSS.escape(id) + '"]')?.focus({ preventScroll: true });
    }

    function drawList() {
      if (!route || (!route.home && route.kind !== 'project' && route.kind !== 'chooser')) return;
      const candidates = route.candidates ? new Map(Array.from(route.candidates, item => [
        typeof item === 'string' ? item : item.project_id, item,
      ])) : null;
      const rows = candidates ? projects.filter(project => candidates.has(project.project_id)) : [...projects];
      if (candidates) {
        const ids = new Set(rows.map(item => item.project_id));
        for (const [id, item] of candidates) {
          if (typeof item !== 'string' && !ids.has(id)) {
            const name = item.name || item.project_name;
            if (name && name.toLocaleLowerCase().includes(query.toLocaleLowerCase())) rows.push({...item, name});
          }
        }
      }
      if (route.project && !rows.some(item => item.project_id === route.projectId) &&
          (!query || route.project.name.toLocaleLowerCase().includes(query.toLocaleLowerCase()))) rows.unshift(route.project);
      const loadingText = i18n.markup('shell.loadingProjects');
      const emptyText = i18n.markup(query ? 'shell.noMatchingProjects' : 'shell.noProjects');
      const notice = issue
        ? `<p role="alert">${esc(issue)}</p><button class="btn btn-small" type="button" data-retry-projects>${i18n.markup('common.retry_942087')}</button>`
        : loading ? loadingText : rows.length ? '' : emptyText;
      restoreProjectFocus(list, projectLinks(rows, false));
      status.innerHTML = notice;
      list.setAttribute('aria-busy', String(loading));
      const hasMore = Boolean(cursor) && (!candidates || rows.length < candidates.size);
      more.hidden = !hasMore;
      more.disabled = loading;
      if (route.kind === 'chooser') {
        const results = main.querySelector('[data-project-choices]');
        if (results) {
          restoreProjectFocus(results, projectLinks(rows, true));
          main.querySelector('[data-directory-more]').hidden = !hasMore;
          main.querySelector('[data-directory-more]').disabled = loading;
          main.querySelector('[data-directory-status]').innerHTML = notice;
        }
      }
    }

    async function readProjects(append = false) {
      const version = ++generation;
      const after = append ? cursor : '';
      loading = true;
      issue = '';
      drawList();
      try {
        const page = await api('project.list', { limit: 50, ...(after && { after_project_id: after }), ...(query && { query }) }, false);
        if (version !== generation) return;
        const records = new Map((append ? projects : []).map(project => [project.project_id, project]));
        for (const project of page.projects) records.set(project.project_id, project);
        projects = [...records.values()];
        cursor = page.next_project_id || '';
        loaded = true;
      } catch (error) {
        if (version !== generation) return;
        issue = error.message || i18n.t('shell.loadFailed');
        if (error.code === 'permission_denied') { projects = []; cursor = ''; }
      } finally {
        if (version === generation) { loading = false; drawList(); }
      }
    }

    function renderRepositoryChoice() {
      const rows = route.repositories || [];
      const view = i18n.markup(nav.labels[route.view]);
      const repositoryLink = record => {
        const params = new URLSearchParams(route.params);
        params.set('repository', record.repository_id);
        return nav.projectHref(route.projectId, route.view, params);
      };
      const choices = rows.map(record => `<a data-choose-repository href="${esc(repositoryLink(record))}">${folder()}<span>${esc(repositoryDisplayName(record))}</span></a>`).join('');
      main.innerHTML = `<h1><a class="destination-link" href="${esc(nav.projectHref(route.projectId, route.view))}">${view}</a></h1><h2>${i18n.markup('shell.chooseRepository')}</h2><div class="project-choices">${choices || i18n.markup('shell.noRepositories')}</div>`;
    }

    function setDirectory(open) {
      directoryOpen = open;
      directory.classList.toggle('is-open', open);
      directoryToggle.setAttribute('aria-expanded', String(open));
    }

    function setDrawer(open, restoreFocus = false) {
      if (drawerOpen !== open) {
        drawerOpen = open;
        shell.classList.toggle('project-drawer-open', open);
        overlay.hidden = !open;
        if (open) {
          rail.setAttribute('role', 'dialog');
          rail.setAttribute('aria-modal', 'true');
          rail.dataset.uiContextualOverlay = 'Project selection';
          background = [document.querySelector('.top'), document.getElementById('banner'), shell.querySelector('.workspace-content')]
            .map(element => [element, element.inert]);
          for (const [element] of background) element.inert = true;
          search.focus();
        } else {
          rail.removeAttribute('role');
          rail.removeAttribute('aria-modal');
          delete rail.dataset.uiContextualOverlay;
          for (const [element, inert] of background) element.inert = inert;
          background = [];
        }
      }
      toggle.setAttribute('aria-expanded', String(compact.matches ? open : !collapsed));
      if (restoreFocus) toggle.focus();
    }

    function railLayout() {
      if (!compact.matches) setDrawer(false);
      const maximum = Math.max(180, Math.min(480, innerWidth - 540));
      const width = Math.min(maximum, Math.max(180, preferredWidth || Math.round(Math.min(247, innerWidth / 6))));
      shell.style.setProperty('--project-rail-width', width + 'px');
      resize.setAttribute('aria-valuemax', String(maximum));
      resize.setAttribute('aria-valuenow', String(width));
      shell.classList.toggle('project-rail-collapsed', !compact.matches && collapsed);
      toggle.setAttribute('aria-expanded', String(compact.matches ? drawerOpen : !collapsed));
    }

    function setCollapsed(value) {
      collapsed = value;
      remember('dc2-project-rail-collapsed', String(value));
      railLayout();
    }

    function handleSelection(event) {
      if (event.target.closest('[data-retry-projects]')) { void readProjects(Boolean(cursor)); return; }
      if (event.target.closest('[data-directory-more]')) { void readProjects(true); return; }
      const anchor = event.target.closest('a');
      if (anchor && !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey) {
        if (drawerOpen) setDrawer(false, true);
        if (directoryOpen && directory.contains(anchor)) { setDirectory(false); directoryToggle.focus(); }
      }
    }

    function keyboard(event) {
      if (event.key === 'Escape') {
        if (drawerOpen) { event.preventDefault(); setDrawer(false, true); }
        else if (directoryOpen) { event.preventDefault(); setDirectory(false); directoryToggle.focus(); }
        return;
      }
      const container = drawerOpen ? rail : event.target.closest('[data-project-list], #project-directory, [data-project-choices]');
      if (!container) return;
      const targets = [...container.querySelectorAll(drawerOpen ? 'input, button:not([disabled]), a' : 'a')].filter(el => el.getClientRects().length);
      if (!targets.length) return;
      const current = targets.indexOf(document.activeElement);
      if (event.key === 'Tab' && drawerOpen) {
        if (current === 0 && event.shiftKey) { event.preventDefault(); targets.at(-1).focus(); }
        else if (current === targets.length - 1 && !event.shiftKey) { event.preventDefault(); targets[0].focus(); }
        return;
      }
      if (document.activeElement?.matches('input, button, select') && !(document.activeElement === search && event.key === 'ArrowDown')) return;
      const keys = { ArrowDown: 1, ArrowUp: -1 };
      if (event.key in keys || event.key === 'Home' || event.key === 'End') {
        const next = event.key === 'Home' ? 0 : event.key === 'End' ? targets.length - 1 : (current + keys[event.key] + targets.length) % targets.length;
        event.preventDefault(); targets[next].focus();
      }
    }

    function show(next, signal) {
      closePicker();
      picker.hidden = true;
      route = next;
      routeSignal = signal;
      setDrawer(false);
      setDirectory(false);
      const scoped = next.home || next.kind === 'project' || next.kind === 'chooser';
      const standalone = next.kind === 'unassigned' && next.repository;
      shell.toggleAttribute('data-project-shell', scoped || standalone);
      rail.hidden = !scoped;
      header.hidden = !(scoped || standalone);
      drawHosts();
      if (standalone) {
        scope = { repository: next.repositoryId };
        title.innerHTML = `<span>${esc(repositoryDisplayName(next.repository))}</span>`;
        directory.hidden = true;
        directoryToggle.hidden = true;
        repoPicker.hidden = true;
        updateRepositoryPresentation();
        railLayout();
        return;
      }
      if (!scoped) return;
      const who = identity();
      if (actor !== who) {
        actor = who;
        generation++;
        clearTimeout(debounce);
        projects = []; query = ''; cursor = ''; loading = false; loaded = false; issue = ''; search.value = '';
      }
      scope = { repository: next.repositoryId, tree: next.tree?.worktree_id, branch: next.params?.get('branch'), checkout: next.params?.get('checkout') };
      title.innerHTML = next.project ? `<a href="${esc(nav.projectHref(next.projectId, 'overview'))}" title="${esc(next.project.name)}">${esc(next.project.name)}</a>` : '';
      directory.hidden = !next.project;
      directoryToggle.hidden = !next.project;
      const rows = next.repositories || [];
      picker.hidden = !(next.kind === 'project' && nav.worktreeViews.has(next.view) && next.repositoryId && next.sourceRepositoryId);
      repoPicker.hidden = !picker.hidden || !(nav.ownRepository(next.view) && next.repositoryId && rows.length > 1);
      updateRepositoryPresentation();
      drawDirectory();
      if (next.kind === 'chooser') {
        main.innerHTML = `<h1><a class="destination-link" href="${esc(nav.chooserHref(next.view))}">${i18n.markup('shell.chooseProject')}</a></h1><div class="project-choices" data-project-choices></div><button type="button" class="btn btn-small" data-directory-more hidden>${i18n.markup('shell.moreProjects')}</button><div data-directory-status role="status"></div>`;
      } else if (next.needsRepository) renderRepositoryChoice();
      railLayout();
      if (!loaded && !loading && !signal?.aborted) void readProjects();
      else drawList();
    }

    more.addEventListener('click', () => void readProjects(true));
    search.addEventListener('input', () => {
      clearTimeout(debounce);
      query = search.value.trim();
      generation++;
      cursor = ''; loaded = false; issue = ''; loading = true;
      projects = projects.filter(project => !query || [project.name, project.slug].some(value => value?.toLocaleLowerCase().includes(query.toLocaleLowerCase())));
      drawList();
      debounce = setTimeout(() => void readProjects(), 120);
    });
    repoSelect.addEventListener('change', () => {
      if (repoSelect.value) location.hash = nav.projectHref(route.projectId, route.view, { repository: repoSelect.value });
    });
    repositoryPresentation.addEventListener('click', openRepositoryPresentation);
    toggle.addEventListener('click', () => compact.matches ? setDrawer(!drawerOpen) : setCollapsed(!collapsed));
    close.addEventListener('click', () => { if (compact.matches) setDrawer(false, true); else { setCollapsed(true); toggle.focus(); } });
    directoryToggle.addEventListener('click', () => setDirectory(!directoryOpen));
    overlay.addEventListener('click', () => setDrawer(false, true));
    shell.addEventListener('click', handleSelection);
    shell.addEventListener('keydown', keyboard);

    function changeWidth(value) {
      preferredWidth = Math.min(Number(resize.getAttribute('aria-valuemax')), Math.max(180, value));
      railLayout();
    }
    resize.addEventListener('pointerdown', event => {
      if (event.button !== 0 || compact.matches) return;
      dragging = { x: event.clientX, width: rail.getBoundingClientRect().width, preferred: preferredWidth };
      resize.setPointerCapture(event.pointerId);
      shell.classList.add('project-rail-resizing');
    });
    resize.addEventListener('pointermove', event => {
      if (dragging) changeWidth(dragging.width + (event.clientX - dragging.x) * (document.dir === 'rtl' ? -1 : 1));
    });
    function finishResize(event) {
      if (!dragging) return;
      if (event.type === 'pointercancel') preferredWidth = dragging.preferred;
      else remember('dc2-project-rail-width', String(preferredWidth));
      dragging = null;
      shell.classList.remove('project-rail-resizing'); railLayout();
    }
    resize.addEventListener('pointerup', finishResize);
    resize.addEventListener('pointercancel', finishResize);
    resize.addEventListener('keydown', event => {
      if (event.key === 'Enter') { event.preventDefault(); setCollapsed(true); toggle.focus(); return; }
      const value = Number(resize.getAttribute('aria-valuenow'));
      const delta = document.dir === 'rtl' ? -16 : 16;
      const widths = { Home: 180, End: Number(resize.getAttribute('aria-valuemax')), ArrowLeft: value - delta, ArrowRight: value + delta };
      if (event.key in widths) { event.preventDefault(); changeWidth(widths[event.key]); remember('dc2-project-rail-width', String(preferredWidth)); }
    });
    const pane = shell.querySelector('.workspace-content');
    new ResizeObserver(() => pane.classList.toggle('workspace-narrow', pane.clientWidth <= 800)).observe(pane);
    window.addEventListener('resize', railLayout);
    return { show, updateSourceSelection };
  }
  return { create };
})();
