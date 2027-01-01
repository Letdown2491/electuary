// The latest blocks, waiting transactions and current fees, live from one Electuary server: a small example of
// following /v1/stream. The stream says when something changed, and the page then asks for
// the newest blocks and what's still waiting. If the stream drops, it checks every 30 seconds until it's back.
(() => {
  'use strict';

  const section = document.querySelector('[data-latest]');
  if (!section) return;
  const { loadServers, label, parseStatus, varint, take, get, base, fmt, el, MAINNET_GENESIS } = window.ElectuaryStatus;

  const SHOWN = 5;
  const PAGE_BLOCKS = 100; // blocks in each /v1/page
  const HEADER_BYTES = 85;
  const DEADLINE_MS = 10000;
  const RETRY_MS = 30000;
  const FIRST_RETRY_MS = 3000; // while there's nothing to show yet
  const SETTLE_MS = 1000; // let a burst of messages settle before asking for blocks
  const EXPLORER = 'https://explorer.scruple.money/block/';
  // Stream message kinds used here. The rest are for wallets.
  const BLOCK = 0x02, REORG = 0x03, MEMPOOL = 0x04, EVICT = 0x05, FEES = 0x08;

  const body = section.querySelector('tbody');
  const state = section.querySelector('[data-latest-state]');
  const feeLine = section.querySelector('[data-latest-fees]');
  const waitLine = section.querySelector('[data-latest-mempool]');
  const source = section.querySelector('[data-latest-source]');
  const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');

  // Page = varint(page) || varint(count) || count × (header[85] || varint(len) || filter[len])
  // Header = version[1] || prev_hash[32] || merkle_root[32] || timestamp u64_le || bits[4] || nonce[8]
  function parsePage(buf, wanted) {
    let at = 0, page, count;
    [page, at] = varint(buf, at);
    if (page !== wanted) throw new Error('wrong page');
    [count, at] = varint(buf, at);
    if (count > PAGE_BLOCKS) throw new Error('too many blocks');
    const blocks = [];
    for (let i = 0; i < count; i++) {
      let header, len;
      [header, at] = take(buf, at, HEADER_BYTES);
      [len, at] = varint(buf, at);
      [, at] = take(buf, at, len); // the block's filter, which only wallets need
      const time = Number(new DataView(header.buffer).getBigUint64(65, true));
      blocks.push({ height: page * PAGE_BLOCKS + i, prev: hex(header.slice(1, 33)), time });
    }
    if (at !== buf.length) throw new Error('trailing bytes');
    return blocks;
  }

  // MempoolBatch = id u64_le || form u8 || body. Form 0 holds the transactions; form 1 holds
  // only their count and a filter. Returns [id, transactions, next offset].
  function parseBatch(buf, at) {
    let id, form, count, len;
    [id, at] = take(buf, at, 8);
    [form, at] = take(buf, at, 1);
    if (form[0] > 1) throw new Error('unknown batch form');
    [count, at] = varint(buf, at);
    for (let i = form[0] === 0 ? count : 1; i > 0; i--) {
      [len, at] = varint(buf, at);
      [, at] = take(buf, at, len);
    }
    return [hex(id), count, at];
  }

  // Every batch still waiting, as a map from its id to its number of transactions.
  function parseMempool(buf) {
    const batches = new Map();
    let count, at, id, txs;
    [count, at] = varint(buf, 0);
    for (let i = 0; i < count; i++) { [id, txs, at] = parseBatch(buf, at); batches.set(id, txs); }
    if (at !== buf.length) throw new Error('trailing bytes');
    return batches;
  }

  async function bytes(server, path, signal) {
    const res = await get(base(server) + path, signal);
    if (!res.ok) throw new Error('HTTP ' + res.status);
    return new Uint8Array(await res.r.arrayBuffer());
  }

  // The newest blocks, newest first, and the current fees.
  async function fetchLatest(server) {
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), DEADLINE_MS);
    try {
      const status = parseStatus(await bytes(server, '/v1/status', ctl.signal));
      if (status.genesis !== MAINNET_GENESIS) throw new Error('wrong network');
      const first = Math.max(0, status.height - SHOWN + 1);
      const pages = new Set([first, status.height].map((h) => Math.floor(h / PAGE_BLOCKS)));
      const parts = await Promise.all([...pages].map(async (p) => parsePage(await bytes(server, '/v1/page/' + p, ctl.signal), p)));
      const blocks = parts.flat().filter((b) => b.height >= first && b.height <= status.height).reverse();
      if (blocks.length !== status.height - first + 1) throw new Error('missing blocks');
      // A header doesn't hold its own hash, but the next one does. The status has the tip's.
      blocks.forEach((b, i) => { b.hash = i ? blocks[i - 1].prev : status.blockHash; });
      // The blocks are still worth showing if this part fails.
      const waiting = await bytes(server, '/v1/mempool', ctl.signal).then(parseMempool).catch(() => null);
      return { blocks, fees: status.fees, waiting };
    } finally {
      clearTimeout(timer);
    }
  }

  // Miners set block times, so one can be slightly in the future.
  function ago(time) {
    const minutes = Math.floor((Date.now() / 1000 - time) / 60);
    if (minutes < 1) return 'just now';
    if (minutes < 60) return `${minutes} min ago`;
    const hours = Math.floor(minutes / 60);
    return hours < 48 ? `${hours} hr ago` : `${Math.floor(hours / 24)} days ago`;
  }

  // The chip's color follows data-state.
  function setState(text) {
    state.textContent = text;
    state.dataset.state = text.toLowerCase();
  }

  function showFees(f) {
    const same = f.minimum === f.normal && f.normal === f.priority;
    feeLine.textContent = same
      ? `Fee now: ${fmt(f.normal)} ${f.normal === 1 ? 'grain' : 'grains'} per byte`
      : `Fees now, in grains per byte: ${fmt(f.minimum)} minimum, ${fmt(f.normal)} normal, ${fmt(f.priority)} priority`;
  }

  function showWaiting(batches) {
    waitLine.hidden = !batches;
    if (batches) waitLine.textContent = `Payments waiting to confirm: ${fmt([...batches.values()].reduce((a, b) => a + b, 0))}`;
  }

  function showAges() {
    body.querySelectorAll('time').forEach((t) => { t.textContent = ago(Number(t.dataset.time)); });
  }

  function show(server, { blocks, fees }) {
    body.replaceChildren(...blocks.map((b) => {
      const tr = el('tr');
      const hash = el('td', 'board__hash');
      const link = el('a', '', b.hash);
      link.href = EXPLORER + b.hash;
      link.title = 'See this block on the Scruple explorer';
      hash.append(link);
      const found = el('td', 'num');
      const time = el('time', '', ago(b.time));
      time.dataset.time = b.time;
      const date = new Date(b.time * 1000);
      if (!Number.isNaN(date.getTime())) { time.dateTime = date.toISOString(); time.title = date.toLocaleString(); }
      found.append(time);
      tr.append(el('td', 'board__fig', fmt(b.height)), hash, found);
      return tr;
    }));
    showFees(fees);
    source.textContent = 'As reported by ' + label(server);
    section.hidden = false;
  }

  async function start() {
    const servers = await loadServers();
    if (!servers.length) return;
    let current = 0, socket = null, retry = 0, settle = 0, session = 0;

    function stop() {
      session++;
      clearTimeout(retry);
      clearTimeout(settle);
      if (socket) socket.close();
      socket = null;
    }

    // Show the newest blocks, then follow the stream. Any failure tries the next server:
    // at once until each has had a turn, then after a pause.
    function connect(tried = 0) {
      stop();
      const mine = session;
      const server = servers[current];
      let waiting = null;
      const arrived = new Map(); // batches streamed since the last refresh began
      const refresh = async () => {
        arrived.clear();
        const latest = await fetchLatest(server);
        if (mine !== session) return;
        show(server, latest);
        waiting = latest.waiting && new Map([...arrived, ...latest.waiting]);
        showWaiting(waiting);
      };
      const next = () => {
        if (mine !== session) return;
        setState('Reconnecting');
        current = (current + 1) % servers.length;
        if (tried + 1 < servers.length) { connect(tried + 1); return; }
        stop();
        // A random extra delay stops every visitor returning at once after a server restart.
        retry = setTimeout(connect, (section.hidden ? FIRST_RETRY_MS : RETRY_MS) + Math.random() * 5000);
      };

      // The stream opens first, so a block found while the page loads isn't missed.
      const ws = new WebSocket(base(server).replace(/^http/, 'ws') + '/v1/stream');
      socket = ws;
      ws.binaryType = 'arraybuffer';
      let live = false, loaded = false;
      const showState = () => { if (mine === session && loaded) setState(live ? 'Live' : 'Connecting'); };
      ws.onopen = () => { live = true; showState(); };
      ws.onmessage = ({ data }) => {
        if (mine !== session || !(data instanceof ArrayBuffer)) return;
        const msg = new Uint8Array(data);
        if (msg[0] !== 1) return; // a version this page doesn't know
        if (msg[1] === BLOCK || msg[1] === REORG || msg[1] === EVICT) {
          clearTimeout(settle);
          settle = setTimeout(() => refresh().catch(next), SETTLE_MS);
        } else if (msg[1] === MEMPOOL) {
          try {
            const [id, txs] = parseBatch(msg, 2);
            arrived.set(id, txs);
            if (waiting) { waiting.set(id, txs); showWaiting(waiting); }
          } catch { /* the next refresh brings the count */ }
        } else if (msg[1] === FEES) {
          try {
            let at = 2, minimum, normal, priority;
            [minimum, at] = varint(msg, at);
            [normal, at] = varint(msg, at);
            [priority, at] = varint(msg, at);
            showFees({ minimum, normal, priority });
          } catch { /* the next refresh brings the fees */ }
        }
      };
      const loading = refresh().then(() => { loaded = true; showState(); });
      // Without the stream, the blocks still load, and again at each reconnection.
      ws.onclose = () => loading.then(next, next);
      loading.catch(next);
    }

    if (!document.hidden) connect();
    setInterval(showAges, 15000);
    // A hidden tab drops its connection, and catches up when it's shown again.
    document.addEventListener('visibilitychange', () => { if (document.hidden) stop(); else connect(); });
  }

  start();
})();
