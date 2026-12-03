import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

const location = { hash: '#/projects' };
const context = vm.createContext({
  window: {},
  location,
  URLSearchParams,
  encodeURIComponent,
  decodeURIComponent,
});
vm.runInContext(await fs.readFile(new URL('./navigation.js', import.meta.url), 'utf8'), context);
const navigation = context.window.DevCoordinatorNavigation;

test('project routes keep source scope and exact record details separate', () => {
  location.hash = '#/projects/atlas?view=tests&repository=source-1&evidence=run-1&worktree=copy-1';
  const project = navigation.parse();
  assert.equal(project.kind, 'project');
  assert.equal(project.projectId, 'atlas');
  assert.equal(project.repositoryId, 'source-1');
  assert.equal(project.view, 'tests');
  assert.equal(project.arg, 'run-1');
  assert.equal(project.params.get('worktree'), 'copy-1');

  location.hash = '#/projects/atlas?view=tests&repository=source-1&run=run-1';
  assert.equal(navigation.parse().arg, '');
  assert.equal(navigation.parse().params.get('run'), 'run-1');
});

test('legacy aliases canonicalize without losing the exact record identity', () => {
  location.hash = '#/tests/run-1?repository=source-1&image=image-7';
  const tests = navigation.parse();
  assert.equal(tests.kind, 'legacy');
  assert.equal(tests.repositoryId, 'source-1');
  assert.equal(tests.arg, 'run-1');
  assert.equal(tests.params.get('evidence'), 'run-1');
  assert.equal(tests.params.get('image'), 'image-7');

  location.hash = '#/agent-settings';
  const settings = navigation.parse();
  assert.equal(settings.kind, 'global');
  assert.equal(settings.view, 'admin');
  assert.equal(settings.params.get('settings'), 'agents');
});

test('links stay in the current project when membership is verified and fall back to an exact legacy link otherwise', () => {
  navigation.rememberMembership('atlas', ['source-1', 'copy-1']);
  location.hash = '#/projects/atlas?view=overview&repository=source-1';
  assert.equal(navigation.featureHref('sketches', 'source-1'), '#/projects/atlas?view=sketches&repository=source-1');
  const exact = new URLSearchParams(navigation.featureHref('tests', 'copy-1', { evidence: 'run-1', worktree: 'copy-1' }).split('?')[1]);
  assert.deepEqual(Object.fromEntries(exact), { view: 'tests', evidence: 'run-1', worktree: 'copy-1', repository: 'copy-1' });

  location.hash = '#/health';
  assert.equal(navigation.featureHref('tests', 'unassigned', { evidence: 'run-2' }), '#/tests/run-2?repository=unassigned');
  assert.equal(navigation.chooserHref('sketches', { surface: 'console', q: 'a b' }), '#/projects?view=sketches&surface=console&q=a+b');
});

test('malformed paths become missing routes instead of throwing or widening scope', () => {
  location.hash = '#/projects/%E0%A4%A?view=sketches';
  const route = navigation.parse();
  assert.equal(route.kind, 'chooser');
  assert.equal(route.projectId, '');
  assert.equal(route.view, 'sketches');

  location.hash = '#/projects/atlas/extra?view=sketches';
  assert.equal(navigation.parse().kind, 'missing');
});
