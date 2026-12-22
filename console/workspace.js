'use strict';

window.DevCoordinatorWorkspace = (() => {
  const icons = new Set(['folder','code','app-window','world','rocket','database','device-desktop','device-mobile','tools','flask','palette','star','plane','book','chart-bar','shield']);

  function catalogue(repositories, runs, deployments) {
    const records = new Map();
    // Registered worktrees carry an explicit owning repository relation. Use
    // that relation for exact paths before considering the narrower legacy
    // scratch/source heuristics, so a standalone plan row for a known
    // worktree is displayed under its canonical repository without merging
    // ordinary nested repositories.
    const registeredWorktreeOwners = new Map(
      repositories
        .filter((row) => row.worktree_path && row.repository_group_key)
        .map((row) => [row.worktree_path, {
          repository_id: row.repository_group_key,
          display_name: row.repository_group_name || row.display_name,
          repository_source: row.repository_source,
        }]),
    );
    const isPathInside = (path, root) => {
      if (!path || !root) return false;
      const normalizedRoot = root.endsWith('/') ? root.slice(0, -1) : root;
      return path === normalizedRoot || path.startsWith(`${normalizedRoot}/`);
    };
    // A governed test may create a temporary Git repository under the
    // owning checkout's scratch directory. It is still a distinct registered
    // worktree, but presenting it as another top-level repository hides the
    // project that owns the run. Keep this relationship presentation-only;
    // the scratch repository's exact ID remains in its checkout disclosure.
    const scratchOwner = (row) => {
      const path = row.worktree_path || row.root_path;
      if (!path || !path.includes('/.devcoordinator/test/current/scratch/')) return null;
      return repositories
        .filter((candidate) => candidate.repository_id !== row.repository_id && isPathInside(path, candidate.root_path))
        .sort((left, right) => (right.root_path?.length || 0) - (left.root_path?.length || 0))[0] || null;
    };
    const registeredRootOwner = (row) => {
      const path = row.worktree_path || row.root_path;
      if (!path) return null;
      return repositories
        .filter((candidate) => candidate.repository_id !== row.repository_id
          && row.repository_source?.key
          && candidate.repository_source?.key === row.repository_source.key
          && isPathInside(path, candidate.root_path))
        .sort((left, right) => (right.root_path?.length || 0) - (left.root_path?.length || 0))[0] || null;
    };
    const add = (row) => {
      if (!row.repository_id) return;
      const previous = records.get(row.repository_id);
      const registeredOwnerCandidate = registeredWorktreeOwners.get(row.worktree_path || row.root_path);
      // The registry also returns a row for the worktree's own repository
      // record. That self-reference is not an owning group; allow the
      // explicit scratch/source relation to resolve the canonical parent.
      const registeredOwner = registeredOwnerCandidate?.repository_id === row.repository_id
        ? null
        : registeredOwnerCandidate;
      const owner = registeredOwner || scratchOwner(row) || registeredRootOwner(row);
      const ownerSource = owner?.repository_source;
      const ownerGroupKey = owner ? (ownerSource?.key || owner.repository_id) : row.repository_group_key;
      const ownerGroupName = owner ? (ownerSource?.name || owner.display_name) : row.repository_group_name;
      records.set(row.repository_id, {
        ...previous, ...row,
        display_name: previous?.display_name || row.display_name || 'Repository',
        root_path: previous?.root_path || row.root_path,
        repository_source: previous?.repository_source || row.repository_source,
        repository_group_key: previous?.repository_group_key || ownerGroupKey,
        repository_group_name: previous?.repository_group_name || ownerGroupName,
        paths: [...new Set([...(previous?.paths || []), row.root_path, row.worktree_path].filter(Boolean))],
      });
    };
    repositories.forEach(add);
    runs.forEach(add);
    deployments.forEach((deployment) => add({ ...deployment, repository_id: deployment.repository_id, display_name: deployment.repository_name }));
    const groups = new Map();
    for (const record of records.values()) {
      const key = record.project_id || record.repository_group_key || record.repository_source?.key || record.repository_id;
      if (!groups.has(key)) groups.set(key, { key, projectId: record.project_id || null, name: record.project_name || record.repository_group_name || record.repository_source?.name || record.display_name, records: [] });
      groups.get(key).records.push(record);
    }
    for (const group of groups.values()) {
      group.records.sort((left, right) => Number(right.repository_id === right.source_repository_id) - Number(left.repository_id === left.source_repository_id)
        || Number(right.repository_id === group.key) - Number(left.repository_id === group.key)
        || Number(right.display_name === group.name) - Number(left.display_name === group.name)
        || left.display_name.localeCompare(right.display_name) || left.repository_id.localeCompare(right.repository_id));
      group.repositoryId = group.records[0].repository_id;
      group.paths = [...new Set(group.records.flatMap((record) => record.paths))];
      group.rootPath = group.records[0].root_path || group.paths[0] || '';
      group.defaultName = group.name;
      group.presentation = group.records[0].presentation;
      group.name = group.projectId ? group.defaultName : group.presentation?.display_name || group.defaultName;
      group.icon = icons.has(group.presentation?.icon) ? group.presentation.icon : 'folder';
    }
    return [...groups.values()].sort((left, right) => left.name.localeCompare(right.name) || left.key.localeCompare(right.key));
  }

  function href(view, repositoryId) {
    return ['tests', 'deployments'].includes(view)
      ? `#/${view}?repository=${encodeURIComponent(repositoryId)}`
      : `#/${view}/${encodeURIComponent(repositoryId)}`;
  }

  function create({apiPage, identity}) {
    const nav = window.DevCoordinatorNavigation;
    let activeRoute;
    let currentGroup;
    let retainedEvidence;
    let currentRun;
    let deployment;
    let catalogueComplete = true;
    let catalogueError = null;
    const listeners = new Set();
    const t = key => window.DevCoordinatorI18n.t(key);
    const fault = (code, key) => Object.assign(new Error(t(key)), {code});
    const notFound = () => fault('not_found', 'common.error_not_found');

    async function exactRepository(repositoryId, signal) {
      try {
        const header = await apiPage('plan.overview', {repository_id:repositoryId, limit:1});
        signal.throwIfAborted();
        return header.repository_id === repositoryId ? {
          repository_id: repositoryId,
          name: header.display_name || repositoryId,
          presentation: header.presentation || null,
          permissions: { edit: identity()?.administrator === true, cleanup: identity()?.administrator === true, admin: identity()?.administrator === true },
        } : null;
      } catch (error) {
        if (['permission_denied', 'repository_not_found', 'not_found'].includes(error.code)) return null;
        throw error;
      }
    }

    async function readMemberships(ids, signal) {
      const result = [];
      const unique = [...new Set(ids.filter(Boolean))];
      for (let i = 0; i < unique.length; i += 200) {
        signal.throwIfAborted();
        const page = await apiPage('project.context', {repository_ids: unique.slice(i, i + 200)});
        result.push(...page.memberships);
      }
      signal.throwIfAborted();
      return result;
    }

    // The registry joins the canonical source and its visible physical copies.
    // Names, checkout paths and Git remotes never establish this relationship.
    async function worktrees(projectId, repositoryId, selection, signal) {
      signal.throwIfAborted();
      const {worktree_page:page} = await apiPage('project.context', {
        repository_ids:[repositoryId],
        worktree_scope:{project_id:projectId, repository_id:repositoryId, ...selection},
      });
      signal.throwIfAborted();
      if (!Array.isArray(page?.worktrees) || page.next_worktree_id && page.next_worktree_id <= (selection.after_worktree_id || '')) {
        throw fault('bad_response', 'common.error_network');
      }
      return page;
    }

    async function recordOwner(route, signal) {
      if (!route.arg) return null;
      if (route.view === 'deployments') {
        const d = await apiPage('deployment.status', {deployment_id: route.arg});
        signal.throwIfAborted();
        if (d.deployment_id !== route.arg) throw notFound();
        deployment = d;
        return d.repository_id || null;
      }
      if (route.view !== 'tests') return null;
      const runId = route.arg;
      const worktree = route.params.get('worktree');
      const image = route.params.get('image');
      if (worktree || !image) {
        const list = await apiPage('test.list', {limit:20, ...(route.repositoryId ? {repository_id:route.repositoryId} : {})})
          .catch(error => { if (error.code === 'permission_denied') return {runs:[]}; throw error; });
        signal.throwIfAborted();
        const matches = list.runs.filter(row => (row.run_id === runId || row.earlier_visual_evidence?.run_id === runId) && (!worktree || row.worktree_id === worktree));
        if (matches.length === 1) {
          currentRun = matches[0];
          return currentRun.repository_id;
        }
      }
      const result = await apiPage('test.evidence.lookup', {run_id:runId, image_id:image || undefined, worktree_id:worktree || undefined});
      signal.throwIfAborted();
      if (result.context.run_id !== runId || (worktree && result.context.worktree_id !== worktree)) throw notFound();
      retainedEvidence = result;
      return result.context.repository_id;
    }

    async function branchOrCopyOwner(route, status, signal) {
      const copyId = route.params.get('checkout');
      const branchId = route.params.get('branch');
      if (copyId) {
        const copy = status.checkouts.find(row => row.worktree_id === copyId)
          || await apiPage('project.checkout.get', {project_id:route.projectId, worktree_id:copyId});
        signal.throwIfAborted();
        if (copy.worktree_id !== copyId) throw notFound();
        return copy.repository_id;
      }
      if (branchId) {
        const branch = status.branches.find(row => row.branch_id === branchId)
          || await apiPage('project.branch.get', {project_id:route.projectId, branch_id:branchId});
        signal.throwIfAborted();
        if (branch.branch_id !== branchId) throw notFound();
        return branch.repository_id;
      }
      return '';
    }

    function remember(route) {
      try {
        sessionStorage.setItem('dc2-workspace-project', route.projectId);
        if (route.repositoryId) sessionStorage.setItem('dc2-project-repository:' + route.projectId, route.repositoryId);
      } catch { /* Optional browser storage. The URL is authoritative. */ }
    }

    async function migratePreference(signal) {
      let old;
      try { old = sessionStorage.getItem('dc2-workspace-repository'); } catch { return; }
      if (!old) return;
      const memberships = await readMemberships([old], signal);
      try {
        if (memberships.length === 1 && !sessionStorage.getItem('dc2-workspace-project')) {
          remember({projectId:memberships[0].project_id, repositoryId:old});
        }
        sessionStorage.removeItem('dc2-workspace-repository');
      } catch {}
    }

    function notify() {
      for (const listener of listeners) listener();
    }

    async function loadTestRecords(route, signal) {
      const seen = new Set();
      let cursor;
      do {
        const page = await apiPage('plan.overview', {headers_only:true, limit:200, ...(cursor ? {after_repository_id:cursor} : {})});
        signal.throwIfAborted();
        const rows = page.headers || [];
        const memberships = await readMemberships(rows.map(row => row.repository_id), signal);
        const members = new Set(memberships.filter(m => m.project_id === route.projectId && m.source_repository_id === route.repositoryId).map(m => m.repository_id));
        const known = new Set(currentGroup.records.map(row => row.repository_id));
        for (const row of rows) if (members.has(row.repository_id) && !known.has(row.repository_id)) currentGroup.records.push(row);
        nav.rememberMembership(route.projectId, members);
        notify();
        cursor = page.next_repository_id;
        if (cursor && seen.has(cursor)) throw fault('bad_response', 'common.error_network');
        seen.add(cursor);
      } while (cursor);
    }

    // Deployments and runs may belong to a physical checkout with its own
    // repository record. Only explicit registry membership can add such a row.
    async function filterDeployments(rows, signal) {
      const route = activeRoute;
      if (!route?.repositoryId) return [];
      if (route.tree) return rows.filter(row => row.repository_id === route.tree.repository_id && row.worktree_id === route.tree.worktree_id);
      if (route.repositoryId !== route.sourceRepositoryId) return rows.filter(row => row.repository_id === route.repositoryId);
      const others = rows.filter(row => row.repository_id && row.repository_id !== route.repositoryId);
      const memberships = await readMemberships(others.map(row => row.repository_id), signal);
      const allowed = new Set([route.repositoryId, ...memberships.filter(m => m.project_id === route.projectId && m.source_repository_id === route.repositoryId).map(m => m.repository_id)]);
      nav.rememberMembership(route.projectId, allowed);
      return rows.filter(row => allowed.has(row.repository_id));
    }

    async function resolve(signal, parsed = nav.parse()) {
      // Location changes before the hashchange handler can abort a pending
      // request. Only normalize the URL that started this resolution.
      const requestedHash = location.hash;
      function replace(href) {
        signal.throwIfAborted();
        if (location.hash !== requestedHash) throw fault('stale', 'common.error_request');
        if (location.hash !== href) history.replaceState(history.state, '', href);
      }
      retainedEvidence = null;
      currentRun = null;
      deployment = null;
      currentGroup = null;
      activeRoute = null;
      catalogueComplete = true;
      catalogueError = null;
      const route = {...parsed, params:new URLSearchParams(parsed.params)};
      const treeId = route.params.get('tree');
      if (route.params.has('tree') && (!treeId || !route.repositoryId || route.params.getAll('tree').length !== 1
          || !nav.worktreeViews?.has(route.view) || (route.params.has('worktree') && route.params.get('worktree') !== treeId))) throw notFound();
      if (route.kind === 'global') {
        if (route.alias) replace('#/admin?' + route.params);
        return route;
      }
      if (route.kind === 'missing') throw notFound();
      if (route.kind === 'chooser') {
        if (route.repositoryId) {
          route.candidates = await readMemberships([route.repositoryId],signal);
          if (!route.candidates.length) {
            const repository = await exactRepository(route.repositoryId, signal);
            return {...route,kind:'unassigned', ...(repository ? {repository, repositories:[repository]} : {})};
          }
          route.candidates = route.candidates.map(row => ({project_id:row.project_id, name:row.project_name}));
        }
        void migratePreference(signal).catch(() => {});
        return route;
      }

      const owner = await recordOwner(route, signal);
      signal.throwIfAborted();
      if (owner && route.repositoryId && owner !== route.repositoryId) throw notFound();
      let requested = owner || route.repositoryId;
      let membership;
      if (route.kind === 'legacy') {
        if (!requested) {
          if (route.arg) return {...route,kind:'unassigned'};
          const next = nav.chooserHref(route.view, route.params);
          replace(next);
          return nav.parse(next);
        }
        const rows = await readMemberships([requested],signal);
        if (!rows.length) {
          const repository = await exactRepository(requested, signal);
          return {...route,kind:'unassigned',repositoryId:requested, ...(repository ? {repository, repositories:[repository]} : {})};
        }
        if (rows.length > 1) {
          route.params.set('repository', requested);
          replace(nav.chooserHref(route.view, route.params));
          return {...route,kind:'chooser',repositoryId:requested,candidates:rows.map(row => ({project_id:row.project_id,name:row.project_name}))};
        }
        membership = rows[0];
        route.projectId = membership.project_id;
      }

      const status = await apiPage('project.status', {project_id:route.projectId});
      signal.throwIfAborted();
      if (status.project?.project_id !== route.projectId) throw notFound();
      route.kind = 'project';
      route.project = status.project;
      route.status = status;
      route.repositories = status.repositories;
      if (nav.ownRepository(route.view) && !requested) {
        requested = await branchOrCopyOwner(route,status,signal);
        const primary = route.repositories.filter(row => row.primary_checkout_id);
        if (!requested && primary.length === 1) requested = primary[0].repository_id;
        if (!requested && route.repositories.length === 1) requested = route.repositories[0].repository_id;
      }

      let source = route.repositories.find(row => row.repository_id === requested);
      if (requested && !source) {
        const rows = membership ? [membership] : await readMemberships([requested],signal);
        membership = rows.find(row => row.project_id === route.projectId);
        source = route.repositories.find(row => row.repository_id === membership?.source_repository_id);
        if (!source) throw notFound();
        // Keep a historic checkout's exact identity usable even when it is off
        // the first registry page, renamed, or no longer present on disk.
        const header = await apiPage('plan.overview', {repository_id:requested, limit:1});
        signal.throwIfAborted();
        if (header.repository_id !== requested) throw notFound();
        route.repositories = [...route.repositories, {repository_id:requested, name:header.display_name,
          repository_name:header.display_name, presentation:header.presentation || null, permissions:source.permissions}];
      } else if (source && !Object.hasOwn(source, 'presentation')) {
        try {
          const header = await apiPage('plan.overview', {repository_id:requested, limit:1});
          signal.throwIfAborted();
          if (header.repository_id === requested) {
            route.repositories = route.repositories.map(row => row === source
              ? {...source, repository_name:header.display_name || source.name, presentation:header.presentation || null}
              : row);
          }
        } catch (error) {
          if (error.code !== 'permission_denied') throw error;
        }
      }
      signal.throwIfAborted();
      if (treeId) {
        if (!source || route.kind !== 'project') throw notFound();
        const page = await worktrees(route.projectId, source.repository_id, {worktree_id:treeId}, signal);
        const selected = page.worktrees[0];
        if (page.worktrees.length !== 1 || selected.repository_id !== requested || selected.worktree_id !== treeId
            || (deployment && deployment.worktree_id !== treeId)
            || (currentRun && currentRun.worktree_id !== treeId)
            || (retainedEvidence && retainedEvidence.context.worktree_id !== treeId)) throw notFound();
        route.tree = selected;
        const permissions = { admin:selected.access_role === 'administrator', edit:['administrator','operator'].includes(selected.access_role) };
        if (!nav.visible(route.view, identity(), permissions)) throw notFound();
        route.repositories = route.repositories.map(row => row.repository_id === requested ? {...row,permissions} : row);
      }
      route.repositoryId = requested || '';
      route.sourceRepositoryId = source?.repository_id || '';
      route.needsRepository = nav.ownRepository(route.view) && !requested;
      if (requested) route.params.set('repository', requested);
      replace(nav.projectHref(route.projectId,route.view,route.params));
      nav.rememberMembership(route.projectId,route.repositories.map(row => row.repository_id));
      if (route.view === 'tests' && route.arg) route.arg += '?' + route.params;
      else if (nav.ownRepository(route.view) && !['tests','deployments'].includes(route.view)) route.arg = requested || '';
      activeRoute = route;
      const record = route.repositories.find(row => row.repository_id === requested);
      currentGroup = {name:status.project.name, projectId:route.projectId, repositoryId:requested, records:record ? [record] : []};
      remember(route);
      if (route.view === 'tests' && !route.tree && requested && requested === source?.repository_id && !route.arg && identity()?.administrator) {
        catalogueComplete = false;
        void loadTestRecords(route,signal).catch(err => { if (!signal.aborted) catalogueError = err; })
          .finally(() => { if (!signal.aborted) { catalogueComplete = true; notify(); } });
      }
      return route;
    }
    return {
      resolve, filterDeployments, worktrees, current:() => currentGroup,
      get tree() { return activeRoute?.tree || null; },
      get active() { return activeRoute?.kind === 'project'; },
      get repositoryId() { return activeRoute?.repositoryId || ''; },
      get retainedEvidence() { return retainedEvidence; },
      get evidenceRun() { return currentRun; },
      get deployment() { return deployment; },
      get catalogueComplete() { return catalogueComplete; },
      get catalogueError() { return catalogueError; },
      subscribe(listener) { listeners.add(listener); return () => listeners.delete(listener); },
    };
  }
  return { catalogue, href, create };
})();
