// The site's small interactive parts. Everything here is an enhancement: without JavaScript the
// menu still opens, and the logs and commands are static.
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

  // Build page: #rust, #android or #web in the address opens that platform's guide, and picking
  // one puts it there, so a guide can be linked to.
  const platforms = document.querySelector('[data-pick]');
  if (platforms) {
    const inputs = [...platforms.querySelectorAll('input')];
    const open = () => {
      const chosen = inputs.find((i) => '#' + i.value === location.hash);
      if (chosen) chosen.checked = true;
    };
    open();
    window.addEventListener('hashchange', open);
    platforms.addEventListener('change', (e) => history.replaceState(null, '', '#' + e.target.value));
  }

  // Build page: color the examples' strings, comments and keywords. Only the look changes, so
  // copying still gives the plain text.
  document.querySelectorAll('[data-stack] pre code').forEach((code) => {
    const text = code.textContent;
    const token = /(\/\/[^\n]*)|("[^"\n]*")|\b(import|from|await|async|const|let|mut|val|if|pub|trait|fn|new|npm|cargo)\b/g;
    const out = document.createDocumentFragment();
    let at = 0;
    for (const m of text.matchAll(token)) {
      const span = document.createElement('span');
      span.className = m[1] ? 'tok-c' : m[2] ? 'tok-s' : 'tok-k';
      span.textContent = m[0];
      out.append(text.slice(at, m.index), span);
      at = m.index + m[0].length;
    }
    out.append(text.slice(at));
    code.replaceChildren(out);
  });

  // Server guide: the visitor's domain goes into every command, and the contents show which
  // section is on screen. The domain is never sent or saved.
  const domain = document.querySelector('[data-domain]');
  if (domain) {
    const EXAMPLE = 'electuary.example.com';
    const input = domain.querySelector('input');
    const help = domain.querySelector('.field__help');
    const hint = help.textContent;
    const spots = [...document.querySelectorAll('.doc__body code')].filter((c) => c.textContent.includes(EXAMPLE)).map((c) => [c, c.textContent]);
    const name = /^(?=.{4,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z][a-z0-9-]*[a-z0-9]$/;
    domain.hidden = false;
    input.addEventListener('input', () => {
      const typed = input.value.trim().toLowerCase().replace(/^https?:\/\//, '').replace(/\/+$/, '');
      const ok = name.test(typed);
      const wrong = Boolean(typed) && !ok;
      input.setAttribute('aria-invalid', String(wrong));
      help.classList.toggle('is-error', wrong);
      help.textContent = wrong ? 'Enter a whole domain, such as electuary.example.com.' : hint;
      spots.forEach(([code, text]) => { code.textContent = text.replaceAll(EXAMPLE, ok ? typed : EXAMPLE); });
    });

    const links = [...document.querySelectorAll('.doc__contents a')];
    const heads = links.map((a) => document.getElementById(decodeURIComponent(a.hash.slice(1))));
    let queued = false;
    const mark = () => {
      queued = false;
      let now = heads.findLastIndex((h) => h.getBoundingClientRect().top < innerHeight * 0.3);
      if (innerHeight + scrollY >= document.documentElement.scrollHeight - 4) now = heads.length - 1;
      links.forEach((a, i) => { if (i === now) a.setAttribute('aria-current', 'true'); else a.removeAttribute('aria-current'); });
    };
    window.addEventListener('scroll', () => { if (!queued) { queued = true; requestAnimationFrame(mark); } }, { passive: true });
    mark();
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

  const still = matchMedia('(prefers-reduced-motion: reduce)').matches;
  const watchable = !still && 'IntersectionObserver' in window;

  // Call `step` repeatedly while `el` is on screen and the tab is visible. Each call returns how
  // many milliseconds to wait before the next.
  const loop = (el, step) => {
    let seen = false, timer = null, next = 0;
    const go = () => {
      if (timer || !seen || document.hidden) return;
      timer = setTimeout(() => { timer = null; next = step(); go(); }, next);
    };
    const stop = () => { clearTimeout(timer); timer = null; };
    new IntersectionObserver(([e]) => { seen = e.isIntersecting; if (seen) go(); else stop(); }).observe(el);
    document.addEventListener('visibilitychange', () => (document.hidden ? stop() : go()));
  };

  // The hero's filter scan: a cursor sweeps the blocks, checking each filter; the matches and
  // as many decoys are fetched alike, and only the gold dots say which were matches. It starts
  // again with other blocks after a pause. Without script, or with reduced motion, it's a still.
  const scan = document.querySelector('[data-scan]');
  if (scan && watchable) {
    const cols = Number(scan.dataset.cols);
    const cells = [...scan.querySelectorAll('.f')];
    const dots = [...scan.querySelectorAll('.dot')];
    const cursor = scan.querySelector('.cursor');
    const byCol = Array.from({ length: cols }, (_, c) => cells.filter((r) => Number(r.dataset.c) === c));
    const x = (el) => Number(el.getAttribute('x'));
    const x0 = x(cells[0]), pitch = x(cells[1]) - x0;
    let picked = [], col = -1;
    const choose = () => {
      cells.forEach((r) => r.classList.remove('is-fetched', 'is-checked'));
      // Only blocks clear of the headline, its text and the logs, wherever the layout puts them.
      const keepOut = [...document.querySelectorAll('.hero__head h1, .hero__side, .logs')].map((el) => el.getBoundingClientRect());
      const clear = (r) => {
        const b = r.getBoundingClientRect();
        return b.width > 0 && !keepOut.some((k) => b.right > k.left - 16 && b.left < k.right + 16 && b.bottom > k.top - 16 && b.top < k.bottom + 16);
      };
      const pool = cells.filter(clear);
      if (pool.length < dots.length * 2) pool.push(...cells.filter((r) => !pool.includes(r)));
      picked = Array.from({ length: dots.length * 2 }, () => pool.splice(Math.floor(Math.random() * pool.length), 1)[0]);
      dots.forEach((d, i) => {
        d.setAttribute('x', x(picked[i]) + 12);
        d.setAttribute('y', Number(picked[i].getAttribute('y')) + 12);
        d.classList.add('is-off');
      });
    };
    loop(scan, () => {
      if (col >= 0) byCol[col].forEach((r) => r.classList.remove('is-checked'));
      if (col === -1) choose();
      col += 1;
      if (col === cols) {
        cursor.setAttribute('x', -20);
        col = -1;
        return 5000;
      }
      byCol[col].forEach((r) => r.classList.add('is-checked'));
      cursor.setAttribute('x', x0 + col * pitch - 10);
      picked.forEach((r, i) => {
        if (Number(r.dataset.c) !== col) return;
        r.classList.add('is-fetched');
        if (dots[i]) dots[i].classList.remove('is-off');
      });
      return col === 0 ? 600 : 150;
    });
  }

  // The hero's two logs: the same wallet syncing against each kind of server. New lines run
  // for a few seconds, then stop. Static under reduced motion, and without script.
  const typical = document.querySelector('[data-stream="typical"]');
  const sealed = document.querySelector('[data-stream="electuary"]');
  if (typical && sealed && !still) {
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
})();
