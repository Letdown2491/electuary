// The pulse page: how the Scruple chain is doing, drawn from what an Electuary server sends every
// wallet. chain.js does the following; this does the sums and draws them.
(() => {
  'use strict';

  const root = document.querySelector('[data-pulse]');
  if (!root) return;
  const { loadServers, label, fmt, el } = window.ElectuaryServers;
  const { follow, ago, EXPLORER } = window.ElectuaryChain;

  const TARGET = 300; // seconds between blocks, on average
  const DAY = 288; // blocks in a day, at the target
  const SPAN = 2 * DAY; // blocks in the mining power chart
  const BARS = 60;
  const ROWS = 6;
  const QUIET_MIN = 60; // at the target pace, a gap this long comes along about once in 160,000 blocks
  const OFF_PACE = 0.2; // how far a day's average can be from the target before the page says so

  const find = (name) => root.querySelector(`[data-${name}]`);
  const set = (name, text) => { const e = find(name); if (e.textContent !== text) e.textContent = text; };
  const plural = (n, one, many = one + 's') => `${fmt(n)} ${n === 1 ? one : many}`;
  const clock = (time, options) => new Date(time * 1000).toLocaleString([], options);
  const HOUR = { hour: '2-digit', minute: '2-digit' };

  let blocks = []; // oldest first, each with the gap in seconds since the one before

  function duration(seconds) {
    const s = Math.round(seconds), m = Math.floor(s / 60);
    return m ? `${m}m ${String(s % 60).padStart(2, '0')}s` : `${s}s`;
  }

  // The smallest round number that `parts` steps of cover `max` with.
  function step(max, parts) {
    for (let scale = 10 ** Math.floor(Math.log10(max / parts)); ; scale *= 10) {
      for (const n of [1, 2, 3, 5]) if (n * scale * parts >= max) return n * scale;
    }
  }

  // Gridlines and their labels, from zero up. Returns the value at the top of the chart.
  function scale(plot, max, parts) {
    const by = step(max, parts);
    plot.querySelector('.plot__grid').replaceChildren(...Array.from({ length: parts + 1 }, (_, i) => {
      const line = el('span', '', fmt(Number((by * i).toPrecision(6))));
      line.style.bottom = (i / parts) * 100 + '%';
      return line;
    }));
    return by * parts;
  }

  // Point at a chart, or use the arrow keys on it, to read one block at a time. `charts` move
  // together. With nothing picked, the newest block is shown.
  function reader(charts, count, show) {
    let picked = null; // a height, so it stays on its block when a new one arrives
    const draw = () => {
      const list = blocks.slice(-count);
      if (!list.length) return;
      let i = picked === null ? -1 : list.findIndex((b) => b.height === picked);
      if (i < 0) picked = null;
      charts.forEach((chart) => {
        const mark = chart.querySelector('.plot__mark');
        mark.hidden = i < 0;
        mark.style.left = (i / list.length) * 100 + '%';
        mark.style.width = 100 / list.length + '%';
      });
      if (i < 0) i = list.length - 1;
      show(list[i]);
    };
    const pick = (i) => {
      const list = blocks.slice(-count);
      if (!list.length) return;
      picked = list[Math.min(list.length - 1, Math.max(0, i))].height;
      draw();
    };
    charts.forEach((chart) => {
      const point = (e) => {
        const box = chart.getBoundingClientRect();
        pick(Math.floor(((e.clientX - box.left) / box.width) * Math.min(count, blocks.length)));
      };
      const clear = () => { picked = null; draw(); };
      chart.addEventListener('pointermove', point);
      chart.addEventListener('pointerdown', point);
      chart.addEventListener('pointerleave', (e) => { if (e.pointerType === 'mouse') clear(); });
      chart.addEventListener('blur', clear);
      chart.addEventListener('keydown', (e) => {
        const list = blocks.slice(-count);
        const at = picked === null ? list.length - 1 : list.findIndex((b) => b.height === picked);
        const to = { ArrowLeft: at - 1, ArrowRight: at + 1, Home: 0, End: list.length - 1 }[e.key];
        if (e.key === 'Escape') clear();
        else if (to !== undefined) { e.preventDefault(); pick(to); }
      });
    });
    return draw;
  }

  function bars(plot, list, value, max) {
    plot.querySelector('.plot__bars').replaceChildren(...list.map((b) => {
      const bar = el('span');
      bar.style.height = (value(b) / max) * 100 + '%';
      return bar;
    }));
  }

  const ends = (name, list, text) => { set(name + '-from', text(list[0])); set(name + '-to', text(list[list.length - 1])); };

  // Mining power in the largest unit that keeps the newest figure at 1 or more.
  const UNITS = ['H/s', 'kH/s', 'MH/s', 'GH/s', 'TH/s', 'PH/s'];
  let unit = 0;
  const power = (b) => b.work / TARGET / 1000 ** unit;
  const powerText = (b) => `${power(b).toFixed(1)} ${UNITS[unit]}`;

  const drawRecent = reader([find('gaps'), find('addresses')], BARS, (b) => {
    set('recent', `Block ${fmt(b.height)}, ${clock(b.time, HOUR)}: ${duration(b.gap)} after the last, ${plural(b.addresses, 'address', 'addresses')}`);
  });
  const drawPower = reader([find('power')], SPAN, (b) => {
    set('power-at', `${clock(b.time, { weekday: 'short', ...HOUR })}: ${powerText(b)}`);
  });

  // The headline, from the last day's pace and how long ago the newest block was.
  function headline() {
    if (!blocks.length) return;
    const last = blocks[blocks.length - 1];
    const day = blocks.slice(-DAY);
    const average = day.reduce((sum, b) => sum + b.gap, 0) / day.length;
    const quiet = Math.floor((Date.now() / 1000 - last.time) / 60);
    let title = 'Scruple is healthy', text = 'Blocks are close to their five-minute pace.', kind = 'agree';
    if (quiet >= QUIET_MIN) {
      [title, text, kind] = ['Scruple has gone quiet', `The newest block here is ${quiet} minutes old. The chain may have stalled, or this server may have.`, 'none'];
    } else if (average > TARGET * (1 + OFF_PACE)) {
      [title, text, kind] = ['Blocks are slow', 'They’re taking longer than the five-minute target, so payments take longer to confirm.', 'differ'];
    } else if (average < TARGET * (1 - OFF_PACE)) {
      [title, text] = ['Blocks are fast', 'They’re coming quicker than the five-minute target. The difficulty adjusts to slow them down.'];
    }
    set('title', title);
    set('verdict', text);
    find('verdict').dataset.kind = kind;
    set('average', duration(average));
    set('age', ago(last.time));
    root.querySelectorAll('tbody time').forEach((t) => { t.textContent = ago(Number(t.dataset.time)); });
  }

  function row(b) {
    const tr = el('tr');
    const height = el('td', 'board__fig');
    const link = el('a', '', fmt(b.height));
    link.href = EXPLORER + b.hash;
    link.title = 'See this block on the Scruple explorer';
    height.append(link);
    const found = el('td');
    const time = el('time', '', ago(b.time));
    time.dataset.time = b.time;
    time.dateTime = new Date(b.time * 1000).toISOString();
    time.title = new Date(b.time * 1000).toLocaleString();
    found.append(time);
    tr.append(height, found, el('td', 'num', duration(b.gap)), el('td', 'num', fmt(b.addresses)));
    return tr;
  }

  function show(server, latest) {
    // One more block than is drawn, so that the oldest has a gap too. Miners set block times, and
    // one can be earlier than the block before it.
    const list = latest.blocks.slice().reverse();
    blocks = list.slice(1).map((b, i) => ({ ...b, gap: Math.max(0, b.time - list[i].time) }));
    if (!blocks.length) return;
    const last = blocks[blocks.length - 1];
    const day = blocks.slice(-DAY);
    const recent = blocks.slice(-BARS);

    unit = Math.min(UNITS.length - 1, Math.max(0, Math.floor(Math.log10(last.work / TARGET) / 3)));
    set('height', fmt(last.height));
    set('hashrate', powerText(last));
    // Every block pays its miner. In practice one address means that was all it did.
    const paying = day.filter((b) => b.addresses > 1).length;
    set('paying', `${fmt(paying)} of ${fmt(day.length)}`);
    set('paying-note', `${Math.round((paying / day.length) * 100)}%. The rest only pay the miner.`);
    showFees(latest.fees);
    const n = latest.doubleSpends;
    set('alerts', n === null ? '' : n ? `${plural(n, 'double-spend attempt')} reported.` : 'No double-spend alerts.');

    const minutes = (b) => b.gap / 60;
    const gapTop = scale(find('gaps'), Math.max(30, ...recent.map(minutes)), 3);
    bars(find('gaps'), recent, minutes, gapTop);
    find('target').style.bottom = (TARGET / 60 / gapTop) * 100 + '%';
    bars(find('addresses'), recent, (b) => b.addresses, scale(find('addresses'), Math.max(20, ...recent.map((b) => b.addresses)), 2));
    ends('gaps', recent, (b) => fmt(b.height));
    ends('addresses', recent, (b) => fmt(b.height));

    const powerTop = scale(find('power'), Math.max(...blocks.map(power)), 3);
    const points = blocks.map((b, i) => `${(((i + 0.5) / blocks.length) * 100).toFixed(2)},${(100 - (power(b) / powerTop) * 100).toFixed(2)}`).join(' ');
    find('power-line').setAttribute('points', points);
    find('power-area').setAttribute('points', `${(50 / blocks.length).toFixed(2)},100 ${points} ${(100 - 50 / blocks.length).toFixed(2)},100`);
    set('power-unit', UNITS[unit]);
    ends('power', blocks, (b) => clock(b.time, { month: 'short', day: 'numeric', ...HOUR }));

    root.querySelector('tbody').replaceChildren(...blocks.slice(-ROWS).reverse().map(row));
    set('source', 'As reported by ' + label(server));
    root.classList.add('is-loaded');
    headline();
    drawRecent();
    drawPower();
  }

  function showFees(f) {
    set('fee', `The fee to confirm soon: ${plural(f.normal, 'grain')} per byte.`);
  }

  function showState(text) {
    const chip = find('state');
    chip.textContent = text;
    chip.dataset.state = text.toLowerCase();
    if (text === 'Reconnecting' && !blocks.length) set('verdict', 'No server has answered yet. Trying again.');
  }

  async function start() {
    const servers = await loadServers();
    if (!servers.length) { set('verdict', 'The server list didn’t load. Try again in a moment.'); return; }
    follow(servers, { count: SPAN + 1, alerts: true }, {
      show,
      waiting: (n) => set('waiting', n === null ? 'Unknown' : plural(n, 'payment')),
      fees: showFees,
      state: showState,
    });
    setInterval(headline, 15000);
  }

  start();
})();
