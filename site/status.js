// Live server status for the Electuary site. Every request goes from the visitor's
// browser straight to each server's public endpoints (/health, /v1/status, /v1/filter-header).
// Nothing passes through this site, and server data is only ever inserted as text.
(() => {
  'use strict';

  const MAINNET_GENESIS = 'd8e64c7500b36853a63af1ce775ab29f8cd748670388ce232f5894d8590da512';
  const DEADLINE_MS = 10000; // for each server's whole check
  const LAG_BLOCKS = 3; // a healthy server further behind than this is marked behind
  const REFRESH_MS = 30000;

  const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');

  // Scruple's canonical varint (LEB128). Returns [value, next offset].
  function varint(buf, at) {
    let value = 0, shift = 0;
    for (;;) {
      if (at >= buf.length) throw new Error('truncated');
      const b = buf[at++];
      if (shift > 0 && b === 0) throw new Error('non-canonical varint');
      value += (b & 0x7f) * 2 ** shift;
      if (!(b & 0x80)) return [value, at];
      shift += 7;
      if (shift > 63) throw new Error('varint too long');
    }
  }

  function take(buf, at, n) {
    if (at + n > buf.length) throw new Error('truncated');
    return [buf.slice(at, at + n), at + n];
  }

  // Status = genesis[32] || Tip(varint height || block_hash[32] || filter_header[32]) || Fees(3 varints)
  function parseStatus(buf) {
    let at = 0, genesis, height, blockHash;
    [genesis, at] = take(buf, at, 32);
    [height, at] = varint(buf, at);
    [blockHash, at] = take(buf, at, 32);
    [, at] = take(buf, at, 32); // the tip's filter header
    const fees = [];
    for (let i = 0; i < 3; i++) { let f; [f, at] = varint(buf, at); fees.push(f); }
    if (at !== buf.length) throw new Error('trailing bytes');
    return { genesis: hex(genesis), height, blockHash: hex(blockHash), fees: { minimum: fees[0], normal: fees[1], priority: fees[2] } };
  }

  async function get(url, signal) {
    const r = await fetch(url, { signal, cache: 'no-store', credentials: 'omit', referrerPolicy: 'no-referrer' });
    return { status: r.status, ok: r.ok, r };
  }

  const base = (server) => server.url.replace(/\/+$/, '');

  async function probe(server) {
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), DEADLINE_MS);
    const started = performance.now();
    const out = { server, state: 'unreachable' };
    try {
      const health = await get(base(server) + '/health', ctl.signal);
      out.ms = Math.round(performance.now() - started);
      let body = {};
      try { body = await health.r.json(); } catch { out.state = 'bad answer'; return out; }
      out.version = typeof body.version === 'string' ? body.version : '';
      const healthy = body.healthy === true;
      const status = await get(base(server) + '/v1/status', ctl.signal);
      if (status.status === 503) { out.state = 'starting'; return out; }
      if (!status.ok) { out.state = 'bad answer'; return out; }
      let parsed;
      try { parsed = parseStatus(new Uint8Array(await status.r.arrayBuffer())); } catch { out.state = 'bad answer'; return out; }
      Object.assign(out, parsed);
      out.state = parsed.genesis !== MAINNET_GENESIS ? 'wrong network' : healthy ? 'healthy' : 'no node';
    } catch {
      out.state = 'unreachable';
    } finally {
      clearTimeout(timer);
    }
    return out;
  }

  // The check a wallet makes: the block hash and filter header at the highest height the
  // healthy servers share. Servers far behind the others are left out and marked behind.
  async function compare(results) {
    let live = results.filter((r) => r.state === 'healthy');
    if (live.length) {
      const top = Math.max(...live.map((r) => r.height));
      live.forEach((r) => { if (r.height < top - LAG_BLOCKS) r.state = 'behind'; });
      live = live.filter((r) => r.state === 'healthy');
    }
    if (live.length < 2) return { kind: live.length ? 'single' : 'none', height: live[0] && live[0].height };
    const height = Math.min(...live.map((r) => r.height));
    const answers = await Promise.all(live.map(async (r) => {
      const ctl = new AbortController();
      const timer = setTimeout(() => ctl.abort(), DEADLINE_MS);
      try {
        const res = await get(base(r.server) + '/v1/filter-header/' + height, ctl.signal);
        if (!res.ok) return null;
        const body = new Uint8Array(await res.r.arrayBuffer());
        return body.length === 64 ? hex(body) : null;
      } catch { return null; } finally { clearTimeout(timer); }
    }));
    const distinct = new Set(answers.filter(Boolean));
    const missed = answers.filter((a) => a === null).length;
    const compared = answers.length - missed;
    if (distinct.size > 1) return { kind: 'differ', height };
    if (compared < 2) return { kind: 'single', height };
    return { kind: 'agree', height, count: compared, missed };
  }

  const fmt = (n) => (typeof n === 'number' ? n.toLocaleString('en-US') : '');
  const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };
  const label = (s) => s.url.replace(/^https?:\/\//, '').replace(/\/+$/, '');
  const stateText = {
    checking: 'Checking', healthy: 'Healthy', behind: 'Behind', 'no node': 'Node not answering', starting: 'Starting',
    unreachable: 'Unreachable', 'wrong network': 'Wrong network', 'bad answer': 'Bad answer',
  };

  // The listed servers, keeping only well-formed https entries (plain http only on a local preview).
  async function loadServers() {
    let list = [];
    try { list = await (await fetch('servers.json', { cache: 'no-store' })).json(); } catch { return []; }
    if (!Array.isArray(list)) return [];
    const local = location.protocol === 'http:';
    return list.filter((s) => s && typeof s.url === 'string' && (s.url.startsWith('https://') || (local && s.url.startsWith('http://'))))
      .map((s) => ({
        url: s.url,
        operator: typeof s.operator === 'string' ? s.operator : '',
        nip05: typeof s.nip05 === 'string' && /^[a-z0-9._-]+@[a-z0-9.-]+\.[a-z]+$/.test(s.nip05) ? s.nip05 : '',
        npub: typeof s.npub === 'string' && /^npub1[02-9ac-hj-np-z]{58}$/.test(s.npub) ? s.npub : '',
        via: typeof s.via === 'string' && /^[A-Za-z0-9][A-Za-z0-9 .-]{0,29}$/.test(s.via) ? s.via : '',
      }));
  }

  // Two overlapping sheets, drawn in the text colour.
  function copyIcon() {
    const ns = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(ns, 'svg');
    svg.setAttribute('viewBox', '0 0 16 16');
    svg.setAttribute('aria-hidden', 'true');
    for (const [x, y] of [[5, 5], [2, 2]]) {
      const r = document.createElementNS(ns, 'rect');
      for (const [k, v] of Object.entries({ x, y, width: 9, height: 9, rx: 1 })) r.setAttribute(k, v);
      svg.append(r);
    }
    return svg;
  }

  // Who runs it: the NIP-05 address if listed (`_@domain` shown as the domain), else the name.
  const who = (s) => (s.nip05 ? s.nip05.replace(/^_@/, '') : s.operator);

  function row(r) {
    const tr = el('tr');
    const name = el('td', 'board__server');
    name.append(el('span', 'board__host', label(r.server)));
    if (r.server.via) name.append(el('span', 'board__operator', 'via ' + r.server.via));
    // Narrow screens hide the operator column, so a copy sits under the host for them alone.
    if (who(r.server)) {
      const stacked = el('span', 'board__operator board__operator--stacked', who(r.server));
      stacked.setAttribute('aria-hidden', 'true');
      name.append(stacked);
    }
    tr.append(name);
    // Who runs it, plus a button that copies their npub.
    const op = el('td', 'board__operator-cell', who(r.server));
    if (who(r.server) && r.server.npub && navigator.clipboard) {
      const btn = el('button', 'board__npub');
      btn.type = 'button';
      btn.title = 'Copy npub';
      btn.dataset.icon = '';
      btn.append(copyIcon());
      btn.dataset.copy = r.server.npub;
      btn.setAttribute('aria-label', 'Copy ' + who(r.server) + '’s Nostr key');
      op.append(' ', btn);
    }
    tr.append(op);
    tr.append(el('td', 'board__state is-' + r.state.replace(' ', '-'), stateText[r.state] || r.state));
    tr.append(el('td', 'num board__fig', r.height != null ? fmt(r.height) : ''));
    tr.append(el('td', 'num board__hash', r.blockHash ? r.blockHash.slice(0, 12) : ''));
    tr.append(el('td', 'num', r.fees ? `${r.fees.minimum} / ${r.fees.normal} / ${r.fees.priority}` : ''));
    tr.append(el('td', 'num', r.version || ''));
    tr.append(el('td', 'num', r.ms != null ? r.ms + ' ms' : ''));
    return tr;
  }

  function verdictText(v) {
    if (v.kind === 'agree') {
      const extra = v.missed ? ` ${v.missed === 1 ? 'One other' : v.missed + ' others'} couldn’t be compared this time.` : '';
      return `${v.count} servers agree on block ${fmt(v.height)} and its filters.${extra}`;
    }
    if (v.kind === 'differ') return `The servers give different answers at block ${fmt(v.height)}. Wallets check which one is right.`;
    if (v.kind === 'single') return v.height != null ? `One server is answering, at block ${fmt(v.height)}.` : 'One server is answering.';
    return 'No server is answering right now.';
  }

  async function run(board) {
    const verdict = document.querySelector('[data-verdict]');
    const stamp = document.querySelector('[data-updated]');
    const body = board.querySelector('tbody');
    const servers = await loadServers();
    if (!servers.length) {
      board.querySelector('[data-empty]').hidden = false;
      return;
    }
    document.querySelector('[data-via]').hidden = !servers.some((s) => s.via);
    verdict.textContent = 'Checking the servers';
    verdict.hidden = false;
    let running = false;
    const tick = async () => {
      if (running || document.hidden) return;
      running = true;
      board.setAttribute('aria-busy', 'true');
      if (!body.querySelector('tr:not([data-empty])')) body.replaceChildren(...servers.map((server) => row({ server, state: 'checking' })));
      const results = await Promise.all(servers.map(async (server, i) => {
        const r = await probe(server);
        body.children[i].replaceWith(row(r));
        return r;
      }));
      const v = await compare(results);
      results.forEach((r, i) => body.children[i].replaceWith(row(r)));
      const text = verdictText(v);
      if (verdict.textContent !== text) verdict.textContent = text;
      verdict.dataset.kind = v.kind;
      stamp.textContent = ', last at ' + new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
      board.removeAttribute('aria-busy');
      running = false;
    };
    await tick();
    setInterval(tick, REFRESH_MS);
    document.addEventListener('visibilitychange', () => { if (!document.hidden) tick(); });
  }

  // Shared with site.js, which lists the same servers in the home page's picker, and blocks.js.
  window.ElectuaryStatus = { loadServers, label, who, parseStatus, varint, take, get, base, fmt, el, MAINNET_GENESIS };
  document.querySelectorAll('[data-board]').forEach(run);
})();
