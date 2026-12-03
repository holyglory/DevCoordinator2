import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

const calls = [];
const location = { hash: '' };
const sessionStorage = new Map();
const storage = { getItem: key => sessionStorage.get(key) || null, setItem: (key, value) => sessionStorage.set(key, String(value)), removeItem: key => sessionStorage.delete(key) };
const context = vm.createContext({
  window: {
    DevCoordinatorI18n: { t: key => key },
    DevCoordinatorNavigation: {
      sourceViews: new Set(['overview', 'copies', 'branches', 'storage', 'history']),
      ownRepository: view => !['overview', 'copies', 'branches', 'storage', 'history'].includes(view),
      rememberMembership() {},
      projectHref: (project, view, params = {}) => `#/projects/${project}?view=${view}&${new URLSearchParams(params)}`,
      chooserHref: view => `#/projects?view=${view}`,
      parse: () => ({ kind: 'chooser', view: 'overview', params: new URLSearchParams() }),
    },
  },
  URLSearchParams,
  AbortController,
  location,
  history: { replaceState: (_state, _title, href) => { location.hash = href; } },
  sessionStorage: storage,
});
vm.runInContext(await fs.readFile(new URL('./workspace.js', import.meta.url), 'utf8'), context);

const status = {
  project: { project_id: 'atlas', name: 'Atlas' },
  repositories: [{ repository_id: 'source', name: 'Atlas', permissions: { edit: true, admin: true }, primary_checkout_id: null }],
  branches: [], checkouts: [], storage: {}, activity: [], permissions: { edit: true, admin: true },
};

function makeWorkspace(handler) {
  calls.length = 0;
  const apiPage = async (operation, params) => {
    calls.push({ operation, params });
    return handler(operation, params);
  };
  return context.window.DevCoordinatorWorkspace.create({ apiPage, identity: () => ({ administrator: true }) });
}

function signal() {
  return new AbortController().signal;
}

test('authorized repository without project membership remains addressable and exact', async () => {
  const workspace = makeWorkspace((operation, params) => {
    if (operation === 'project.context') return { memberships: [] };
    if (operation === 'plan.overview') return { repository_id: params.repository_id, display_name: 'Orphan', presentation: { repository_id: params.repository_id, display_name: 'Fieldwork', icon: 'plane' } };
    throw new Error(`unexpected ${operation}`);
  });
  const route = await workspace.resolve(signal(), { kind: 'legacy', view: 'plan', repositoryId: 'orphan', arg: '', params: new URLSearchParams() });
  assert.equal(route.kind, 'unassigned');
  assert.equal(route.repository.repository_id, 'orphan');
  assert.equal(route.repository.presentation.display_name, 'Fieldwork');
  assert.equal(calls.at(-1).operation, 'plan.overview');
});

test('repository authorization failure does not expose a record as unassigned', async () => {
  const workspace = makeWorkspace((operation) => {
    if (operation === 'project.context') return { memberships: [] };
    if (operation === 'plan.overview') throw Object.assign(new Error('denied'), { code: 'permission_denied' });
    throw new Error(`unexpected ${operation}`);
  });
  const route = await workspace.resolve(signal(), { kind: 'legacy', view: 'plan', repositoryId: 'private', arg: '', params: new URLSearchParams() });
  assert.equal(route.kind, 'unassigned');
  assert.equal(route.repository, undefined);
});

test('project source keeps its presentation metadata while retaining the source identity', async () => {
  const workspace = makeWorkspace((operation, params) => {
    if (operation === 'project.status') return structuredClone(status);
    if (operation === 'plan.overview') return { repository_id: params.repository_id, display_name: 'Atlas', presentation: { repository_id: 'source', display_name: 'Fieldwork', icon: 'plane' } };
    throw new Error(`unexpected ${operation}`);
  });
  const route = await workspace.resolve(signal(), { kind: 'project', projectId: 'atlas', view: 'overview', repositoryId: 'source', arg: '', params: new URLSearchParams('repository=source') });
  assert.equal(route.kind, 'project');
  assert.equal(route.repositoryId, 'source');
  assert.equal(route.repositories[0].presentation.display_name, 'Fieldwork');
  assert.equal(workspace.repositoryId, 'source');
});
