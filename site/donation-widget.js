// The donation widget's maker, on its own page: the form sets the preview's attributes and
// writes the snippet to paste. The widget itself checks every value and shows what's wrong.
(() => {
  'use strict';

  // The published widget. The integrity hash pins this exact file; widget/test checks it.
  const WIDGET = {
    src: 'https://electuary.xyz/widget/0.1.0/scruple-donate.js',
    integrity: 'sha384-Nr30mYiPwBPUFu/UXkUZfe8X6RPVsVozW+kkM0mfqs9E7aQcx5RUCsWAKfeVU+NO',
  };
  // Electuary's own donation address, shown until the visitor adds theirs.
  const EXAMPLE = 'xsl1p6kz4kcr9msg72lkkxzvhtfzs5uuehrvszcjag9tgl9mced32xqkqrrw5r0';
  const EXAMPLE_LABEL = 'Support Electuary';

  const form = document.querySelector('[data-maker-form]');
  const preview = document.querySelector('[data-preview]');
  if (!form || !preview) return;
  const stage = document.querySelector('[data-stage]');
  const scriptCode = document.querySelector('[data-snippet-script]');
  const boxCode = document.querySelector('[data-snippet-box]');
  const copyBoth = document.querySelector('[data-snippet-both]');
  const ready = document.querySelectorAll('[data-snippet-ready]');
  const wait = document.querySelector('[data-snippet-wait]');
  const exampleNote = document.querySelector('[data-example-note]');
  const ownServer = document.querySelector('[data-own-server]');
  const serverHelp = document.getElementById('m-server-help');

  const addressHelp = document.getElementById('m-address-help');
  const ADDRESS_HELP = addressHelp.textContent;

  const value = (name) => form.elements[name].value.trim();

  // Scruple's desktop wallet and node sometimes show an address in its older hex form,
  // xsl1:<64 hex>. That's the same address, so it's rewritten in Bech32m, which has a
  // checksum and is what payment links must use. Hex carries no network: it's taken as mainnet.
  const CHARSET = 'qpzry9x8gf2tvdw0s3jn54khce6mua7l';
  function polymod(values) {
    const gen = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
    let chk = 1;
    for (const v of values) {
      const top = chk >>> 25;
      chk = ((chk & 0x1ffffff) << 5) ^ v;
      for (let i = 0; i < 5; i++) if ((top >>> i) & 1) chk ^= gen[i];
    }
    return chk >>> 0;
  }
  function fromHex(version, hex) {
    const data = [version];
    let acc = 0, bits = 0;
    for (let i = 0; i < 64; i += 2) {
      acc = (acc << 8) | parseInt(hex.slice(i, i + 2), 16);
      bits += 8;
      while (bits >= 5) { bits -= 5; data.push((acc >>> bits) & 31); }
      acc &= (1 << bits) - 1;
    }
    if (bits) data.push((acc << (5 - bits)) & 31);
    const hrp = 'xsl';
    const pm = polymod([...[...hrp].map((c) => c.charCodeAt(0) >> 5), 0, ...[...hrp].map((c) => c.charCodeAt(0) & 31), ...data, 0, 0, 0, 0, 0, 0]) ^ 0x2bc830a3;
    for (let i = 0; i < 6; i++) data.push((pm >>> (5 * (5 - i))) & 31);
    return hrp + '1' + data.map((d) => CHARSET[d]).join('');
  }
  // Takes what was pasted (a hex address, or a whole scruple: payment link) and returns the
  // address to use.
  function tidyAddress(raw) {
    let s = raw.trim();
    const link = /^scruple:(?:\/\/)?([^?#]+)/i.exec(s);
    if (link) s = link[1];
    const hex = /^xsl([12]):([0-9a-f]{64})$/i.exec(s);
    if (hex) s = fromHex(Number(hex[1]), hex[2].toLowerCase());
    return s;
  }
  const list = (text) => text.split(',').map((s) => s.trim()).filter(Boolean).join(',');
  const attr = (s) => s.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;');

  // Exact conversions for the unit switch, in whole grains. Anything unreadable is left alone
  // for the widget to point out.
  const SUFFIXES = [['T', 1000000000000n], ['B', 1000000000n], ['M', 1000000n], ['k', 1000n]];
  const toGrains = (s) => {
    const m = /^(\d+)(?:\.(\d{1,8}))?$/.exec(s);
    if (!m) return s;
    const g = BigInt(m[1]) * 100000000n + BigInt((m[2] || '').padEnd(8, '0'));
    const fit = SUFFIXES.find(([, size]) => g >= size && g % size === 0n);
    return fit ? `${g / fit[1]}${fit[0]}` : g.toString();
  };
  const toXsl = (s) => {
    const m = /^(\d+)\s*([kmbt])?$/i.exec(s);
    if (!m) return s;
    const g = BigInt(m[1]) * (m[2] ? SUFFIXES.find(([x]) => x.toLowerCase() === m[2].toLowerCase())[1] : 1n);
    const frac = (g % 100000000n).toString().padStart(8, '0').replace(/0+$/, '');
    return `${g / 100000000n}${frac ? '.' + frac : ''}`;
  };

  // The tally server as the widget will use it, or what's wrong with what was typed.
  const SERVER_HELP = 'The address your tally server answers on, without /v1/tally.';
  function checkServer(text) {
    let url;
    try {
      url = new URL(text);
    } catch {
      return { problem: 'That isn’t a web address. It should look like https://tally.example.org.' };
    }
    if (url.protocol !== 'https:') return { problem: 'Use an https:// address: sites served over https can’t reach an http:// one.' };
    if (url.search || url.hash || url.username || url.password || /\.html?$/i.test(url.pathname)) {
      return { problem: 'Enter only the tally server’s address, such as https://tally.example.org, not a page or a link with ? in it.' };
    }
    return { server: (url.origin + url.pathname).replace(/\/+$/, '') };
  }

  function settings() {
    // Progress needs a goal; the widget asks a tally server only when it has one.
    const goal = value('goal');
    const server = goal && value('tally') === 'own' ? value('server') : null;
    return {
      address: value('address'),
      label: value('label'),
      goal: value('goal'),
      amounts: list(value('amounts')),
      unit: value('unit'),
      layout: value('layout'),
      theme: value('theme'),
      showAddress: form.elements.showaddress.checked,
      server,
    };
  }

  function update() {
    const tidy = tidyAddress(form.elements.address.value);
    if (tidy !== form.elements.address.value.trim()) form.elements.address.value = tidy;
    const s = settings();
    const checked = s.server ? checkServer(s.server) : null;
    const serverProblem = checked?.problem || '';
    serverHelp.textContent = serverProblem || SERVER_HELP;
    form.elements.server.setAttribute('aria-invalid', String(Boolean(serverProblem)));
    const counted = Boolean(s.goal);
    document.querySelector('[data-tally]').disabled = !counted;
    document.getElementById('m-tally-help').hidden = counted;
    ownServer.hidden = !counted || value('tally') !== 'own';
    const shown = {
      address: s.address || EXAMPLE,
      label: s.label || (s.address ? '' : EXAMPLE_LABEL),
      goal: s.goal,
      amounts: s.amounts,
      unit: s.unit === 'xsl' ? '' : s.unit,
      layout: s.layout === 'card' ? '' : s.layout,
      theme: s.theme === 'auto' ? '' : s.theme,
      'show-address': s.showAddress ? 'show-address' : '',
      server: checked?.server || '',
    };
    for (const [name, v] of Object.entries(shown)) {
      if (v) preview.setAttribute(name, v);
      else preview.removeAttribute(name);
    }
    stage.dataset.theme = s.theme;
    exampleNote.hidden = Boolean(s.address);

    const problem = preview.shadowRoot?.querySelector('.error');
    const needsServer = counted && value('tally') === 'own' && (!s.server || Boolean(serverProblem));
    const ok = s.address && !problem && !needsServer;
    ready.forEach((el) => { el.hidden = !ok; });
    wait.hidden = Boolean(ok);
    wait.textContent = !s.address ? 'Add your address to get your snippet.' : needsServer ? (serverProblem ? 'Fix your tally server’s address to get your snippet.' : 'Add your tally server’s address to get your snippet.') : 'Fix the problem the preview shows to get your snippet.';
    // The widget explains a bad address in the preview, which is off screen on a phone, so the
    // form says it beside the field too.
    const addressProblem = s.address && problem && /address/i.test(problem.textContent) ? problem.lastChild.textContent : '';
    form.elements.address.setAttribute('aria-invalid', String(Boolean(addressProblem)));
    addressHelp.textContent = addressProblem || ADDRESS_HELP;
    addressHelp.classList.toggle('is-error', Boolean(addressProblem));
    if (!ok) return;

    const parts = [['address', s.address]];
    if (s.label) parts.push(['label', s.label]);
    if (s.goal) parts.push(['goal', s.goal]);
    if (s.amounts) parts.push(['amounts', s.amounts]);
    if (s.unit !== 'xsl') parts.push(['unit', s.unit]);
    if (s.layout !== 'card') parts.push(['layout', s.layout]);
    if (s.theme !== 'auto') parts.push(['theme', s.theme]);
    if (s.showAddress) parts.push(['show-address', null]);
    if (checked?.server) parts.push(['server', checked.server]);
    // One attribute a line, so each is easy to find and change.
    scriptCode.textContent = `<script src="${WIDGET.src}"\n  integrity="${WIDGET.integrity}"\n  crossorigin="anonymous" defer></script>`;
    boxCode.textContent = `<scruple-donate\n${parts.map(([k, v]) => `  ${v === null ? k : `${k}="${attr(v)}"`}`).join('\n')}>\n</scruple-donate>`;
    copyBoth.dataset.copy = `${scriptCode.textContent}\n${boxCode.textContent}`;
  }

  let unit = value('unit');
  form.addEventListener('input', (e) => {
    if (e.target.name === 'unit' && e.target.value !== unit) {
      const convert = e.target.value === 'grains' ? toGrains : toXsl;
      form.elements.goal.value = value('goal') && convert(value('goal'));
      form.elements.amounts.value = list(value('amounts')).split(',').filter(Boolean).map(convert).join(', ');
      unit = e.target.value;
    }
    update();
  });
  form.addEventListener('submit', (e) => e.preventDefault());
  customElements.whenDefined('scruple-donate').then(() => {
    update();
    // The button layout's panel hangs below the button. While it's open, centre the two together in
    // the preview, when there's room, rather than leave the panel hanging out of it.
    const centre = () => {
      const panel = preview.shadowRoot.querySelector('[data-panel]');
      stage.style.paddingTop = '';
      stage.style.paddingBottom = '';
      stage.style.paddingRight = '';
      if (!panel || panel.hidden) return;
      const hang = panel.offsetHeight + 10;
      if (stage.clientHeight < preview.offsetHeight + hang + 32) return;
      stage.style.paddingTop = '0px';
      stage.style.paddingBottom = `${hang}px`;
      // The panel opens from the button's left edge, so move the button left by half the difference.
      const side = parseFloat(getComputedStyle(stage).paddingLeft);
      stage.style.paddingRight = `${side + Math.max(0, panel.offsetWidth - preview.offsetWidth)}px`;
    };
    new MutationObserver(centre).observe(preview.shadowRoot, { subtree: true, childList: true, attributes: true, attributeFilter: ['hidden'] });
  });
})();
