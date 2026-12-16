import { i18n } from './i18n.mjs';
const scripts = [
  'glossary.js', 'artifact-content.js', 'artifacts.js', 'tests.js', 'workspace.js',
  'usage-loading.js', 'performance.js', 'health.js', 'tickets.js', 'sketches.js',
  'storage.js', 'project-explorer.js', 'project-shell.js', 'app.js',
];
function preload(file, module = false) {
  const link = document.createElement('link');
  link.rel = module ? 'modulepreload' : 'preload';
  link.as = 'script';
  link.href = `/${file}`;
  link.fetchPriority = 'low';
  document.head.append(link);
}
try {
  // Start downloads while the locale files load. Keep the hub module lazy
  // for other pages and wait for translations before running classic scripts.
  if (window.DevCoordinatorNavigation.parse().view === 'agent-hub') preload('agent-hub.js', true);
  for (const file of scripts) if (file !== 'app.js') preload(file);
  await i18n.ready;
  // Retry a missing early script once. If it is still unavailable, the
  // existing recovery message can now use the selected language.
  if (!document.documentElement.dataset.theme) await import('./theme.js');
  await Promise.all(scripts.map(file => new Promise((resolve,reject) => {
    const script = document.createElement('script'); script.src = `/${file}`; script.async = false;
    script.onload = resolve; script.onerror = () => reject(new Error('Console script unavailable'));
    document.body.appendChild(script);
  })));
} catch {
  if (!document.documentElement.dataset.theme) {
    // The usual theme code could not run. Respect the saved choice without
    // writing a replacement preference while the switch is unavailable.
    let saved;
    try { saved = localStorage.getItem('dc2-theme'); } catch {}
    document.documentElement.dataset.theme = saved === 'light' || saved === 'dark'
      ? saved : window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
    document.getElementById('theme-toggle')?.setAttribute('disabled', '');
  }
  const main = document.getElementById('main');
  main.replaceChildren();
  const message = document.createElement('p');
  const retry = document.createElement('button'); retry.type = 'button'; retry.className = 'btn';
  // Source English remains usable if even the catalog or manifest failed.
  try {
    i18n.text(message, 'shell.loadFailed');
    i18n.text(retry, 'shell.reload');
  } catch {
    message.textContent = 'The Console could not load. Reload to try again.';
    retry.textContent = 'Reload';
  }
  retry.addEventListener('click', () => location.reload());
  main.append(message,retry);
}
