import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

const context = vm.createContext({ window: {} });
vm.runInContext(await fs.readFile(new URL('./workspace.js', import.meta.url), 'utf8'), context);
const { catalogue, href } = context.window.DevCoordinatorWorkspace;

test('one repository includes verified clones without merging their record identities', () => {
  const source = { key: 'verified-lens-kit-origin', name: 'lens-kit' };
  const repositories = [{ repository_id: 'main', display_name: 'lens-kit' }, { repository_id: 'daily', display_name: 'workspace' }, { repository_id: 'windows', display_name: 'workspace' }];
  const runs = repositories.map((record, index) => ({ ...record, repository_source: source, worktree_path: ['/fixtures/app/main', '/fixtures/app/main/.local/daily/workspace', '/fixtures/app/windows/.local/daily/workspace'][index] }));
  const groups = catalogue(repositories, runs, []);
  assert.equal(groups.length, 1);
  assert.equal(groups[0].name, 'lens-kit');
  assert.equal(groups[0].repositoryId, 'main');
  assert.equal(groups[0].records.length, 3);
  assert.equal(groups[0].paths.length, 3);
  assert.deepEqual(new Set(groups[0].records.map((record) => record.repository_id)), new Set(['main', 'daily', 'windows']));
});

test('matching names and nested paths alone never combine repositories', () => {
  const groups = catalogue([
    { repository_id: 'one', display_name: 'workspace', root_path: '/source' },
    { repository_id: 'two', display_name: 'workspace', root_path: '/source/workspace' },
  ], [{ repository_id: 'two', display_name: 'workspace', repository_source: { key: 'other-origin', name: 'workspace' } }], []);
  assert.equal(groups.length, 2);
  assert.deepEqual(new Set(groups.map(group => group.rootPath)), new Set(['/source', '/source/workspace']));
});

test('explicit projects group distinct sources and missing historical copies without changing exact routes', () => {
  const project = { project_id: 'project-optics', project_name: 'Example Optics' };
  const rows = [
    { ...project, repository_id: 'core', source_repository_id: 'core', display_name: 'core', root_path: '/new/source/core', repository_source: { key: 'core-origin', name: 'core' } },
    { ...project, repository_id: 'docs', source_repository_id: 'docs', display_name: 'docs', root_path: '/new/source/docs', repository_source: { key: 'docs-origin', name: 'docs' } },
    { ...project, repository_id: 'old-verification', source_repository_id: 'core', display_name: 'archived-path-test', root_path: '/tmp/already-missing' },
    { project_id: 'unrelated', project_name: 'Another product', repository_id: 'fork', display_name: 'core', repository_source: { key: 'core-origin', name: 'core' } },
  ];
  const groups = catalogue(rows, [], []);
  assert.equal(groups.length, 2);
  const group = groups.find(g => g.projectId === 'project-optics');
  assert.equal(group.name, 'Example Optics');
  assert.deepEqual(new Set(group.records.map(r => r.repository_id)), new Set(['core', 'docs', 'old-verification']));
  assert.equal(href('plan', 'old-verification'), '#/plan/old-verification');
});

test('governed test scratch repositories stay under their owning project', () => {
  const source = { key: 'neptune-origin', name: 'Neptune' };
  const groups = catalogue([
    { repository_id: 'neptune', display_name: 'Neptune', root_path: '/srv/projects/under-test', repository_source: source },
  ], [
    {
      repository_id: 'failed-replay',
      display_name: 'failed-replay-abc',
      worktree_path: '/srv/projects/under-test/.devcoordinator/test/current/scratch/replay/failed-replay-abc',
    },
  ], []);
  assert.equal(groups.length, 1);
  assert.equal(groups[0].name, 'Neptune');
  assert.deepEqual(new Set(groups[0].records.map(record => record.repository_id)), new Set(['neptune', 'failed-replay']));
  assert.ok(groups[0].paths.includes('/srv/projects/under-test/.devcoordinator/test/current/scratch/replay/failed-replay-abc'));
});

test('a registered scratch row does not mask its canonical scratch owner', () => {
  const source = { key: 'neptune-origin', name: 'Neptune' };
  const groups = catalogue([
    { repository_id: 'neptune', display_name: 'Neptune', root_path: '/srv/projects/under-test', repository_source: source },
    { repository_id: 'replay', display_name: 'failed-replay', root_path: '/srv/projects/under-test/.runtime/deployments/run/worktrees/1/.devcoordinator/test/current/scratch/replay/failed-replay', repository_group_key: 'replay', repository_group_name: 'failed-replay', worktree_path: '/srv/projects/under-test/.runtime/deployments/run/worktrees/1/.devcoordinator/test/current/scratch/replay/failed-replay' },
  ], [], []);
  assert.equal(groups.length, 1);
  assert.equal(groups[0].name, 'Neptune');
  assert.deepEqual(new Set(groups[0].records.map(record => record.repository_id)), new Set(['neptune', 'replay']));
});

test('ordinary nested repositories remain separate from their parent', () => {
  const groups = catalogue([
    { repository_id: 'parent', display_name: 'Parent', root_path: '/srv/projects/parent' },
  ], [
    { repository_id: 'nested', display_name: 'Nested', worktree_path: '/srv/projects/parent/tools/nested' },
  ], []);
  assert.equal(groups.length, 2);
  assert.deepEqual(new Set(groups.map(group => group.repositoryId)), new Set(['parent', 'nested']));
});

test('registered worktree paths stay under their canonical repository', () => {
  const groups = catalogue([
    { repository_id: 'garden', display_name: 'Seed Tool', repository_source: { key: 'garden-origin', name: 'garden' }, root_path: '/fixtures/multi' },
    { repository_id: 'garden', display_name: 'Seed Tool', repository_group_key: 'garden', repository_group_name: 'garden', root_path: '/fixtures/multi', worktree_path: '/fixtures/multi/.state/checkout-3' },
  ], [
    { repository_id: 'candidate', display_name: 'checkout-3', root_path: '/fixtures/multi/.state/checkout-3' },
  ], []);
  assert.equal(groups.length, 1);
  assert.equal(groups[0].name, 'garden');
  assert.equal(groups[0].repositoryId, 'garden');
  assert.ok(groups[0].paths.includes('/fixtures/multi/.state/checkout-3'));
});

test('a nested folder name alone never assigns another repository to a verified source', () => {
  for (const directory of ['.state', 'build', 'copies']) {
    const groups = catalogue([
      { repository_id: 'garden', display_name: 'Seed Tool', repository_source: { key: 'garden-origin', name: 'garden' }, root_path: '/fixtures/multi' },
      { repository_id: 'candidate', display_name: 'checkout-3', root_path: '/fixtures/multi/' + directory + '/checkout-3' },
    ], [], []);
    assert.deepEqual(new Set(groups.map(group => group.repositoryId)), new Set(['garden', 'candidate']));
  }
});

test('repository roots and source grouping survive unavailable or incomplete test results', () => {
  const source = { key: 'verified-origin', name: 'project' };
  const repositories = [
    { repository_id: 'release', display_name: '0.1.3-random', root_path: '/source/.local/0.1.3-random', repository_source: source },
    { repository_id: 'main', display_name: 'project', root_path: '/source/project', repository_source: source, presentation: { display_name: 'My project', icon: 'rocket' } },
    { repository_id: 'daily', display_name: 'workspace', root_path: '/build/daily/workspace', repository_source: source },
  ];
  for (const runs of [[], [{ repository_id: 'main', repository_source: null, worktree_path: '/build/current' }]]) {
    const groups = catalogue(repositories, runs, []);
    assert.equal(groups.length, 1);
    assert.equal(groups[0].name, 'My project');
    assert.equal(groups[0].defaultName, 'project');
    assert.equal(groups[0].rootPath, '/source/project');
    assert.equal(groups[0].repositoryId, 'main');
    assert.equal(groups[0].icon, 'rocket');
    assert.deepEqual(new Set(groups[0].records.map(record => record.repository_id)), new Set(['main', 'release', 'daily']));
    assert.ok(groups[0].paths.includes('/build/daily/workspace'));
  }
});

test('the catalogue includes repositories without tests or plans and preserves source identity', () => {
  const groups = catalogue([{ repository_id: 'plans', display_name: 'Plan only' }], [
    { repository_id: 'run', display_name: 'checkout', repository_source: { key: 'verified', name: 'Original' } },
  ], [{ repository_id: 'deployment', repository_name: 'Deployment only' }, { repository_id: 'run', repository_name: 'checkout' }]);
  assert.equal(groups.length, 3);
  assert.equal(groups.find((group) => group.repositoryId === 'run').name, 'Original');
});

test('collection routes carry repository context while ledger routes retain exact identity', () => {
  assert.equal(href('tests', 'repo/one'), '#/tests?repository=repo%2Fone');
  assert.equal(href('deployments', 'repo-one'), '#/deployments?repository=repo-one');
  for (const view of ['plan', 'progress', 'usage', 'decisions', 'glossary']) assert.equal(href(view, 'daily'), `#/${view}/daily`);
});
