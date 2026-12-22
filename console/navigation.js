'use strict';

window.DevCoordinatorNavigation = (() => {
  const groups = [
    { key: null, views: ['overview'] },
    { key: 'source', views: ['copies', 'branches', 'storage', 'history'] },
    { key: 'work', views: ['plan', 'progress', 'usage', 'performance'] },
    { key: 'delivery', views: ['deployments'] },
    { key: 'quality', views: ['tests'] },
    { key: 'design', views: ['sketches'] },
    { key: 'knowledge', views: ['decisions', 'glossary'] },
  ];
  const labels = {
    overview: 'shell.projectOverview', copies: 'shell.projectCopies', branches: 'shell.projectBranches',
    storage: 'shell.projectStorage', history: 'shell.projectHistory', plan: 'common.destination_plan',
    progress: 'common.destination_progress', usage: 'common.destination_usage', performance: 'common.destination_performance',
    deployments: 'common.destination_deployments', tests: 'common.destination_tests', sketches: 'common.destination_sketches',
    decisions: 'common.destination_decisions', glossary: 'shell.projectGlossary',
  };
  const groupLabels = {
    source: 'shell.groupSource', work: 'shell.groupWork', delivery: 'shell.groupDelivery',
    quality: 'shell.groupQuality', design: 'shell.groupDesign', knowledge: 'shell.groupKnowledge',
  };
  const hostDestinations = [
    { view: 'projects', href: '#/projects', label: 'common.projects_04e2a9' },
    { view: 'health', href: '#/health', label: 'common.destination_health' },
    { view: 'servers', href: '#/servers', label: 'common.destination_servers' },
    { view: 'storage', href: '#/storage', label: 'shell.hostStorage' },
    { view: 'bugs', href: '#/bugs', label: 'common.destination_bugs' },
    { view: 'requests', href: '#/requests', label: 'shell.featureRequests' },
    { view: 'agent-hub', href: '#/agent-hub', label: 'common.destination_agent_hub' },
    { view: 'glossary-shared', href: '#/glossary/shared', label: 'common.destination_shared_glossary' },
    { view: 'admin', href: '#/admin', label: 'common.destination_admin' },
  ];
  const sourceViews = new Set(['overview', 'copies', 'branches', 'storage', 'history']);
  const worktreeViews = new Set(['usage', 'performance', 'tests', 'deployments']);
  const knownView = view => Object.hasOwn(labels, view);
  const ownRepository = view => knownView(view) && !sourceViews.has(view);
  const featureRoles = { progress: 'operator', usage: 'operator', performance: 'server-admin', tests: 'server-admin', sketches: 'server-admin' };
  const adminOnly = view => ['storage', 'servers', 'admin', 'agent-settings'].includes(view);

  function visible(view, who, permissions) {
    if (who?.administrator) return true;
    const required = featureRoles[view];
    if (!required) return true;
    if (required === 'server-admin') return false;
    if (permissions) return permissions.edit || permissions.admin;
    // The feature's API always rechecks the exact repository's authorization.
    const roles = Object.values(who?.grants || {});
    return roles.includes('administrator') || required === 'operator' && roles.includes('operator');
  }

  function queryParams(input) {
    if (input instanceof URLSearchParams || typeof input === 'string') return new URLSearchParams(input);
    return new URLSearchParams(Object.entries(input || {}).filter(([, value]) => value != null && value !== ''));
  }

  function projectHref(projectId, view = 'overview', input) {
    if (!projectId) return chooserHref(view);
    const params = queryParams(input);
    params.delete('view');
    const query = new URLSearchParams({ view });
    for (const [key, value] of params) query.append(key, value);
    return `#/projects/${encodeURIComponent(projectId)}?${query}`;
  }

  function chooserHref(view = 'overview', input) {
    const params = queryParams(input);
    params.delete('view');
    if (view === 'overview' && !params.size) return '#/projects';
    const query = new URLSearchParams({view});
    for (const [k,v] of params) query.append(k,v);
    return '#/projects?' + query;
  }

  function decode(value) {
    try { return decodeURIComponent(value); } catch { return ''; }
  }

  function parse(hash = location.hash) {
    const home = !hash || hash === '#' || hash === '#/';
    const text = hash || '';
    const split = text.indexOf('?');
    const path = split < 0 ? text : text.slice(0, split);
    const params = new URLSearchParams(split < 0 ? '' : text.slice(split + 1));
    const [page = '', id = '', child = ''] = path.replace(/^#\/?/, '').split('/').map(decode);
    const base = { projectId: '', repositoryId: '', arg: '', params };
    if (home) return { ...base, kind: 'global', view: 'health', home: true };
    if (!page || page === 'projects') {
      // Existing bare project bookmarks opened Copies. New links specify their view.
      const view = params.get('view') || (id ? 'copies' : 'overview');
      if (!knownView(view) || child) return { ...base, kind: 'missing', view };
      return { ...base, kind: id ? 'project' : 'chooser', projectId: id, repositoryId: params.get('repository') || '', view,
        arg: (view === 'tests' && params.get('evidence')) || (view === 'deployments' && params.get('deployment')) || '' };
    }
    if (page === 'agent-settings') {
      params.set('settings', 'agents');
      return { ...base, kind: 'global', view: 'admin', alias: true };
    }
    if (page === 'tests' && !id && ['capacity', 'retention'].includes(params.get('settings'))) {
      params.delete('repository');
      return { ...base, kind: 'global', view: 'admin', alias: true };
    }
    if (page === 'glossary' && (!id || id === 'shared')) return { ...base, kind: 'global', view: 'glossary', arg: child };
    if (hostDestinations.some(entry => entry.view === page)) return { ...base, kind: 'global', view: page, arg: id };
    if (!ownRepository(page)) return { ...base, kind: 'missing', view: page };
    const resource = page === 'deployments' || page === 'tests';
    if (page === 'glossary' && child) params.set('concept', child);
    if (resource && id) params.set(page === 'tests' ? 'evidence' : 'deployment', id);
    return { ...base, kind: 'legacy', view: page, repositoryId: resource ? params.get('repository') || '' : id, arg: resource ? id : '' };
  }

  // This map is a hint for generating links. Resolution revalidates the target
  // with project.status/project.context before the feature receives an identity.
  const projectsByRepository = new Map();
  function rememberMembership(projectId, ids) {
    for (const id of ids) {
      if (!id) continue;
      const previous = projectsByRepository.get(id);
      // A repository can belong to more than one project. Prefer a verified
      // current parent and otherwise leave the choice to the resolver.
      if (!previous) projectsByRepository.set(id, new Set([projectId]));
      else previous.add(projectId);
    }
  }
  function featureHref(view, repo, input) {
    const current = parse();
    const params = queryParams(input);
    const repositoryId = repo || (current.kind === 'project' ? current.repositoryId : '');
    if (repositoryId) params.set('repository', repositoryId);
    const parents = projectsByRepository.get(repositoryId);
    const sameProject = current.kind === 'project' && (!repositoryId || repositoryId === current.repositoryId || parents?.has(current.projectId));
    if (sameProject && worktreeViews.has(view) && current.params.has('tree')
        && current.repositoryId === repositoryId && !params.has('tree')
        && (!params.has('worktree') || params.get('worktree') === current.params.get('tree'))) {
      params.set('tree', current.params.get('tree'));
    }
    const projectId = sameProject ? current.projectId : parents?.size === 1 ? [...parents][0] : '';
    if (projectId) return projectHref(projectId, view, params);
    // A cross-project resource (e.g. a deployment in Health) may have no known
    // membership yet. Its exact old-style link is a supported resolver entry.
    if (!repositoryId && !params.get('deployment') && !params.get('evidence')) return chooserHref(view);
    let path;
    if (view === 'tests' || view === 'deployments') {
      const field = view === 'tests' ? 'evidence' : 'deployment';
      const detail = params.get(field);
      params.delete(field);
      path = '#/' + view + (detail ? '/' + encodeURIComponent(detail) : '');
    } else {
      path = '#/' + view + '/' + encodeURIComponent(repositoryId);
      params.delete('repository');
      if (view === 'glossary' && params.get('concept')) {
        path += '/' + encodeURIComponent(params.get('concept'));
        params.delete('concept');
      }
    }
    return path + (params.size ? '?' + params : '');
  }

  return { groups, labels, groupLabels, hostDestinations, adminOnly, sourceViews, worktreeViews, ownRepository,
    visible, projectHref, chooserHref, parse, featureHref, rememberMembership };
})();
