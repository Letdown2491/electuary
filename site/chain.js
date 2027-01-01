// Follows the chain from one Electuary server at a time, over /v1/page and /v1/stream, for the
// pulse page (pulse.js). The stream says when something changed,
// and the page then asks for the newest blocks and what's still waiting. If the stream drops, it
// tries the next server, and checks again every 30 seconds until one is back.
(() => {
  'use strict';

  const { parseStatus, varint, take, get, base, MAINNET_GENESIS } = window.ElectuaryServers;

  const PAGE_BLOCKS = 100; // blocks in each /v1/page
  const HEADER_BYTES = 85;
  const DEADLINE_MS = 10000;
  const RETRY_MS = 30000;
  const FIRST_RETRY_MS = 3000; // while there's nothing to show yet
  const SETTLE_MS = 1000; // let a burst of messages settle before asking for blocks
  // Stream message kinds used here. The rest are for wallets.
  const BLOCK = 0x02, REORG = 0x03, MEMPOOL = 0x04, EVICT = 0x05, FEES = 0x08, ALERT = 0x09;

  const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');

  // The hashes a block takes to find, on average, from its compact target: 2^256 / target.
  function work(bits) {
    const mantissa = bits & 0xffffff;
    if (!mantissa) throw new Error('bad target');
    return 2 ** (256 - 8 * ((bits >>> 24) - 3)) / mantissa;
  }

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
      let header, len, filter;
      [header, at] = take(buf, at, HEADER_BYTES);
      [len, at] = varint(buf, at);
      [filter, at] = take(buf, at, len);
      const view = new DataView(header.buffer);
      blocks.push({
        height: page * PAGE_BLOCKS + i,
        prev: hex(header.slice(1, 33)),
        time: Number(view.getBigUint64(65, true)),
        work: work(view.getUint32(73, true)),
        addresses: varint(filter, 0)[0], // a filter starts with how many addresses it holds
      });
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

  // The newest `count` blocks, newest first, with the fees and what's waiting. `full` keeps pages
  // that are complete, so each refresh asks only for the newest.
  async function fetchLatest(server, { count, alerts }, full) {
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), DEADLINE_MS);
    try {
      const status = parseStatus(await bytes(server, '/v1/status', ctl.signal));
      if (status.genesis !== MAINNET_GENESIS) throw new Error('wrong network');
      const first = Math.max(0, status.height - count + 1);
      const pages = [];
      for (let p = Math.floor(first / PAGE_BLOCKS); p <= Math.floor(status.height / PAGE_BLOCKS); p++) pages.push(p);
      const parts = await Promise.all(pages.map(async (p) => {
        if (full.has(p)) return full.get(p);
        const page = parsePage(await bytes(server, '/v1/page/' + p, ctl.signal), p);
        if (page.length === PAGE_BLOCKS) full.set(p, page);
        return page;
      }));
      for (const p of full.keys()) if (p < pages[0]) full.delete(p);
      const blocks = parts.flat().filter((b) => b.height >= first && b.height <= status.height).reverse();
      if (blocks.length !== status.height - first + 1) throw new Error('missing blocks');
      // A header doesn't hold its own hash, but the next one does. The status has the tip's.
      blocks.forEach((b, i) => { b.hash = i ? blocks[i - 1].prev : status.blockHash; });
      // The blocks are still worth showing if these parts fail.
      const [waiting, doubleSpends] = await Promise.all([
        bytes(server, '/v1/mempool', ctl.signal).then(parseMempool).catch(() => null),
        alerts ? bytes(server, '/v1/dsproofs', ctl.signal).then((buf) => varint(buf, 0)[0]).catch(() => null) : null,
      ]);
      return { blocks, fees: status.fees, waiting, doubleSpends };
    } finally {
      clearTimeout(timer);
    }
  }

  // Keep a page up to date. `want` is { count, alerts }: how many blocks, and whether to ask for
  // double-spend alerts. `on` has show(server, latest), waiting(number or null), fees(fees) and
  // state('Connecting', 'Live' or 'Reconnecting').
  function follow(servers, want, on) {
    let current = 0, socket = null, retry = 0, settle = 0, session = 0, shown = false;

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
      let waiting = null, full = new Map();
      const arrived = new Map(); // batches streamed since the last refresh began
      const refresh = async () => {
        arrived.clear();
        const latest = await fetchLatest(server, want, full);
        if (mine !== session) return;
        shown = true;
        on.show(server, latest);
        waiting = latest.waiting && new Map([...arrived, ...latest.waiting]);
        on.waiting(total(waiting));
      };
      const next = () => {
        if (mine !== session) return;
        on.state('Reconnecting');
        current = (current + 1) % servers.length;
        if (tried + 1 < servers.length) { connect(tried + 1); return; }
        stop();
        // A random extra delay stops every visitor returning at once after a server restart.
        retry = setTimeout(connect, (shown ? RETRY_MS : FIRST_RETRY_MS) + Math.random() * 5000);
      };

      // The stream opens first, so a block found while the page loads isn't missed.
      const ws = new WebSocket(base(server).replace(/^http/, 'ws') + '/v1/stream');
      socket = ws;
      ws.binaryType = 'arraybuffer';
      let live = false, loaded = false;
      const showState = () => { if (mine === session && loaded) on.state(live ? 'Live' : 'Connecting'); };
      ws.onopen = () => { live = true; showState(); };
      ws.onmessage = ({ data }) => {
        if (mine !== session || !(data instanceof ArrayBuffer)) return;
        const msg = new Uint8Array(data);
        if (msg[0] !== 1) return; // a version this page doesn't know
        if (msg[1] === REORG) full = new Map(); // a page kept before it may hold replaced blocks
        if (msg[1] === BLOCK || msg[1] === REORG || msg[1] === EVICT || (want.alerts && msg[1] === ALERT)) {
          clearTimeout(settle);
          settle = setTimeout(() => refresh().catch(next), SETTLE_MS);
        } else if (msg[1] === MEMPOOL) {
          try {
            const [id, txs] = parseBatch(msg, 2);
            arrived.set(id, txs);
            if (waiting) { waiting.set(id, txs); on.waiting(total(waiting)); }
          } catch { /* the next refresh brings the count */ }
        } else if (msg[1] === FEES) {
          try {
            let at = 2, minimum, normal, priority;
            [minimum, at] = varint(msg, at);
            [normal, at] = varint(msg, at);
            [priority, at] = varint(msg, at);
            on.fees({ minimum, normal, priority });
          } catch { /* the next refresh brings the fees */ }
        }
      };
      const loading = refresh().then(() => { loaded = true; showState(); });
      // Without the stream, the blocks still load, and again at each reconnection.
      ws.onclose = () => loading.then(next, next);
      loading.catch(next);
    }

    if (!document.hidden) connect();
    // A hidden tab drops its connection, and catches up when it's shown again.
    document.addEventListener('visibilitychange', () => { if (document.hidden) stop(); else connect(); });
  }

  const total = (batches) => batches && [...batches.values()].reduce((a, b) => a + b, 0);

  // Miners set block times, so one can be slightly in the future.
  function ago(time) {
    const minutes = Math.floor((Date.now() / 1000 - time) / 60);
    if (minutes < 1) return 'just now';
    if (minutes < 60) return `${minutes} min ago`;
    const hours = Math.floor(minutes / 60);
    return hours < 48 ? `${hours} hr ago` : `${Math.floor(hours / 24)} days ago`;
  }

  window.ElectuaryChain = { follow, ago, EXPLORER: 'https://explorer.scruple.money/block/' };
})();
