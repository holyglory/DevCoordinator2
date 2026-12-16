(() => {
  const preference = window.matchMedia('(prefers-color-scheme: dark)');
  let selected;
  try { selected = localStorage.getItem('dc2-theme'); } catch {}
  const apply = (theme) => {
    document.documentElement.dataset.theme = theme;
    const toggle = document.getElementById('theme-toggle');
    if (toggle) {
      if (window.DevCoordinatorI18n?.manifest) {
        window.DevCoordinatorI18n.text(toggle, theme === 'dark' ? 'shell.lightMode' : 'shell.darkMode');
        window.DevCoordinatorI18n.text(toggle, theme === 'dark' ? 'shell.switchLight' : 'shell.switchDark', {}, 'aria-label');
      } else {
        toggle.textContent = theme === 'dark' ? 'Light mode' : 'Dark mode';
        toggle.setAttribute('aria-label', `Switch to ${theme === 'dark' ? 'light' : 'dark'} mode`);
      }
    }
  };
  apply(selected === 'light' || selected === 'dark' ? selected : preference.matches ? 'dark' : 'light');
  document.addEventListener('dc2:localechange', () => apply(document.documentElement.dataset.theme));
  function bindToggle() {
    apply(document.documentElement.dataset.theme);
    document.getElementById('theme-toggle')?.addEventListener('click', () => {
      selected = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark';
      try { localStorage.setItem('dc2-theme', selected); } catch {}
      apply(selected);
    });
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', bindToggle, { once: true });
  } else {
    bindToggle();
  }
  preference.addEventListener('change', () => {
    if (selected !== 'light' && selected !== 'dark') apply(preference.matches ? 'dark' : 'light');
  });
})();

// A failed static import prevents the Console entry module and its error
// handler from running. Observe only that entry during initial navigation.
if (document.readyState === 'loading') {
  let unavailable = false;
  const observeEntry = ({ target }) => {
    if (target instanceof HTMLScriptElement && target.getAttribute('src') === '/bootstrap.mjs') {
      unavailable = true;
    }
  };
  document.addEventListener('error', observeEntry, true);
  document.addEventListener('DOMContentLoaded', () => {
    document.removeEventListener('error', observeEntry, true);
    if (!unavailable) return;
    const main = document.querySelector('#main');
    if (!main?.querySelector(':scope > .skeleton')) return;
    const message = document.createElement('p');
    message.textContent = 'The Console could not load. Reload to try again.';
    const retry = document.createElement('button');
    retry.type = 'button';
    retry.className = 'btn';
    retry.textContent = 'Reload';
    retry.addEventListener('click', () => location.reload());
    main.replaceChildren(message, retry);
  }, { once: true });
}
