// The site's small interactive parts. Everything here is an enhancement: without JavaScript the
// menu still opens, every platform's install commands show, and the logs and commands are static.
(() => {
  'use strict';

  // The phone menu closes when a link is chosen, on Escape, or on a tap outside it.
  const menu = document.querySelector('.menu');
  if (menu) {
    menu.querySelectorAll('a').forEach((a) => a.addEventListener('click', () => { menu.open = false; }));
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && menu.open) { menu.open = false; menu.querySelector('summary').focus(); }
    });
    document.addEventListener('click', (e) => { if (menu.open && !menu.contains(e.target)) menu.open = false; });
  }

  // Copy buttons copy the command beside them, and say so to screen readers.
  const live = document.createElement('p');
  live.className = 'visually-hidden';
  live.setAttribute('role', 'status');
  document.body.append(live);
  const announce = (text) => { live.textContent = ''; setTimeout(() => { live.textContent = text; }, 50); };
  // A button copies its data-copy value, or else the command beside it. Delegated, so buttons
  // the status page adds later work too.
  if (navigator.clipboard) {
    document.querySelectorAll('[data-copy]').forEach((btn) => { btn.hidden = false; });
    document.addEventListener('click', async (e) => {
      const btn = e.target.closest('[data-copy]');
      if (!btn) return;
      const text = btn.dataset.copy || btn.parentElement.querySelector('code').textContent;
      // Icon buttons show a tick; text buttons say so. Either way the original comes back.
      const label = btn.dataset.label || (btn.dataset.label = btn.innerHTML);
      try {
        await navigator.clipboard.writeText(text);
        btn.textContent = 'icon' in btn.dataset ? '✓' : 'Copied ✓';
        announce('Copied to the clipboard');
      } catch {
        btn.textContent = 'Select and copy';
      }
      setTimeout(() => { btn.innerHTML = label; }, 2000);
    });
  }

  // Install commands: one platform at a time, guessed from the browser, switchable.
  const pick = document.querySelector('[data-platform-pick]');
  if (pick) {
    const choices = [...pick.querySelectorAll('[data-for]')];
    const blocks = [...document.querySelectorAll('[data-platform]')];
    const show = (key, focus) => {
      choices.forEach((c) => {
        const on = c.dataset.for === key;
        c.setAttribute('aria-checked', String(on));
        c.tabIndex = on ? 0 : -1;
        if (on && focus) c.focus();
      });
      blocks.forEach((b) => { b.hidden = b.dataset.platform !== key; });
    };
    const ua = navigator.userAgent;
    const guess = /Mac/.test(ua) ? 'mac' : /aarch64|arm64/i.test(ua) ? 'linux-arm' : 'linux-x86';
    pick.hidden = false;
    document.querySelector('[data-platforms]').classList.add('is-picked');
    show(guess, false);
    choices.forEach((c, i) => {
      c.addEventListener('click', () => show(c.dataset.for, false));
      c.addEventListener('keydown', (e) => {
        const n = choices.length;
        const to = { ArrowRight: i + 1, ArrowDown: i + 1, ArrowLeft: i - 1, ArrowUp: i - 1, Home: 0, End: n - 1 }[e.key];
        if (to === undefined) return;
        e.preventDefault();
        show(choices[(to + n) % n].dataset.for, true);
      });
    });
  }

  // The hero's two logs: the same wallet syncing against each kind of server. New lines run
  // for a few seconds, then stop. Static under reduced motion, and without script.
  const typical = document.querySelector('[data-stream="typical"]');
  const sealed = document.querySelector('[data-stream="electuary"]');
  if (typical && sealed && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
    const leaky = [
      ['subscribe   xsl1pm2…r7a', 'your address'],
      ['get_history xsl1pm2…r7a', 'your payments'],
      ['subscribe   xsl1p4h…0ce', 'your change'],
      ['get_balance xsl1p4h…0ce', 'your balance'],
      ['subscribe   xsl1pzw…9kx', 'your address'],
      ['get_history xsl1pzw…9kx', 'your payments'],
    ];
    const same = [
      ['GET /v1/page/2', 'every wallet'],
      ['GET /v1/block/c08e…', 'match or decoy'],
      ['GET /v1/mempool', 'every wallet'],
      ['GET /v1/block/7d21…', 'match or decoy'],
      ['GET /v1/checkpoints', 'every wallet'],
      ['GET /v1/filters/2', 'every wallet'],
    ];
    const push = (list, [text, tag], tagName) => {
      const li = document.createElement('li');
      const code = document.createElement('code'); code.textContent = text;
      const t = document.createElement(tagName); t.textContent = tag;
      li.append(code, t);
      li.className = 'is-new';
      list.append(li);
      list.firstElementChild.remove();
    };
    let i = 0;
    const tick = () => {
      if (i >= leaky.length) return;
      push(typical, leaky[i], 'mark');
      push(sealed, same[i], 'span');
      i += 1;
      setTimeout(tick, 1400);
    };
    setTimeout(tick, 1200);
  }

  // The server picker fills in the create command. It only lists the servers: checking them
  // would show every visitor's address to every operator, so live state is on the status page.
  const code = document.querySelector('[data-command]');
  const picker = document.querySelector('[data-picker]');
  const S = window.ElectuaryStatus;
  if (!code || !picker || !S) return;
  const placeholders = ['https://first.example', 'https://second.example'];
  const render = (urls) => {
    const list = urls.length ? urls : placeholders;
    code.textContent = 'electuary-wallet create ' + list.map((u) => '--server ' + u).join(' ');
  };
  const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };

  (async () => {
    const servers = await S.loadServers();
    if (!servers.length) { picker.querySelector('[data-empty]').hidden = false; return; }
    const rows = servers.map((server) => {
      const row = el('label', 'picker__row');
      const box = el('input'); box.type = 'checkbox'; box.value = server.url.replace(/\/+$/, '');
      const name = el('span', 'picker__host', S.label(server));
      if (S.who(server)) name.append(el('span', 'picker__op', S.who(server)));
      row.append(box, name);
      picker.append(row);
      box.addEventListener('change', () => render([...picker.querySelectorAll('input:checked')].map((b) => b.value)));
      return { server, box };
    });
    // Suggest the first two servers run by different operators, known by npub where given.
    const id = (s) => s.npub || s.operator;
    const chosen = [];
    rows.forEach((row) => {
      if (chosen.length >= 2) return;
      if (chosen.some((c) => id(c.server) && id(c.server) === id(row.server))) return;
      chosen.push(row);
    });
    chosen.forEach((row) => { row.box.checked = true; });
    picker.querySelector('[data-one]').hidden = servers.length !== 1;
    picker.querySelector('[data-live]').hidden = false;
    render(chosen.map((row) => row.box.value));
  })();
})();
