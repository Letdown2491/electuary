/*! scruple-donate 0.1.0 | MIT License | https://electuary.xyz/showcase.html */
// A donation widget for Scruple (XSL). Add it to a page with:
//
//   <script src="https://electuary.xyz/widget/0.1.0/scruple-donate.js"></script>
//   <scruple-donate address="xsl1..." goal="1000" amounts="5,10,25"></scruple-donate>
//
// It needs no build step and loads nothing else. The payment links follow the draft
// payment URI SIP (scruple:<address>?amount=...&label=...). Totals come from a tally
// server; without one, the widget shows the address, QR code and link alone.
(() => {
  'use strict';

  const VERSION = '0.1.0';
  const DEFAULT_SERVER = 'https://tally.electuary.xyz';
  const GRAINS_PER_XSL = 100000000n;
  const MAX_GRAINS = 18446744073709551615n; // u64::MAX
  const LABEL_MAX = 80; // SIP section 3.5: wallets show at most 80 characters

  // ---------------------------------------------------------------- Bech32m addresses

  const CHARSET = 'qpzry9x8gf2tvdw0s3jn54khce6mua7l';
  const BECH32M_CONST = 0x2bc830a3;
  const NETWORKS = { xsl: 'mainnet', txsl: 'testnet', dxsl: 'devnet' };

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

  // Checks a Scruple address as the node does and returns its network, or throws with a
  // reason a site owner can act on. Legacy hex addresses are refused (SIP section 3.2).
  function parseAddress(input) {
    const s = String(input ?? '').trim();
    if (!s) throw new Error('The address attribute is missing.');
    if (/^[a-z]*xsl[12]:/i.test(s)) {
      throw new Error("This is the address in Scruple's older hex format, with a colon after xsl1. Use the same address in its newer form, which has no colon and catches typos. The maker at electuary.xyz/showcase.html converts it.");
    }
    if (/[a-z]/.test(s) && /[A-Z]/.test(s)) {
      throw new Error('The address mixes uppercase and lowercase letters, so it probably has a typo.');
    }
    const lower = s.toLowerCase();
    const sep = lower.lastIndexOf('1');
    const hrp = sep > 0 ? lower.slice(0, sep) : '';
    if (!NETWORKS[hrp]) throw new Error('This is not a Scruple address. It should start with xsl1.');
    const data = [];
    for (const ch of lower.slice(sep + 1)) {
      const v = CHARSET.indexOf(ch);
      if (v < 0) throw new Error(`The address contains "${ch}", which no Scruple address has.`);
      data.push(v);
    }
    const expanded = [...hrp].map((c) => c.charCodeAt(0) >> 5);
    expanded.push(0, ...[...hrp].map((c) => c.charCodeAt(0) & 31));
    if (data.length < 7 || polymod([...expanded, ...data]) !== BECH32M_CONST) {
      throw new Error("The address's checksum doesn't match, so it probably has a typo.");
    }
    const payload = data.slice(0, -6);
    if (payload[0] !== 1 && payload[0] !== 2) throw new Error('This address uses a version Scruple does not know.');
    // 32-byte hash: 52 five-bit groups with 4 padding bits.
    if (payload.length !== 53) throw new Error('This address is the wrong length.');
    return { address: lower, network: NETWORKS[hrp] };
  }

  // ---------------------------------------------------------------- Amounts, exactly

  // Reads an amount as grains (BigInt), in XSL or grains. Never uses floating point.
  function parseAmount(text, unit) {
    const s = String(text).trim();
    let grains;
    if (unit === 'grains') {
      grains = parseGrains(s);
      if (grains === null) throw new Error(`"${s}" is not a whole number of grains. Write it like 5000, 10k or 1.5M.`);
    } else {
      const m = /^(\d+)(?:\.(\d{1,8}))?$/.exec(s);
      if (!m) throw new Error(`"${s}" is not an amount in XSL. Use digits and a dot, with at most 8 decimal places.`);
      grains = BigInt(m[1]) * GRAINS_PER_XSL + BigInt((m[2] ?? '').padEnd(8, '0'));
    }
    if (grains <= 0n) throw new Error('Amounts must be more than zero.');
    if (grains > MAX_GRAINS) throw new Error(`"${s}" is more than all the XSL there could ever be.`);
    return grains;
  }

  const SUFFIXES = [['T', 1000000000000n], ['B', 1000000000n], ['M', 1000000n], ['k', 1000n]];

  // Grains, written out (5000) or short (10k, 1.5M, 2B), or null if that isn't a whole number.
  function parseGrains(text) {
    const m = /^(\d+)(?:\.(\d+))?\s*([kmbt])?$/i.exec(String(text).trim());
    if (!m) return null;
    const scale = m[3] ? SUFFIXES.find(([s]) => s.toLowerCase() === m[3].toLowerCase())[1] : 1n;
    const frac = m[2] ?? '';
    const tenths = 10n ** BigInt(frac.length);
    const total = (BigInt(m[1]) * tenths + BigInt(frac || '0')) * scale;
    return total % tenths === 0n ? total / tenths : null;
  }

  // The short form when it's exact (10k, 1.5M), else the number in full (12,345).
  function shortGrains(grains) {
    for (const [suffix, size] of SUFFIXES) {
      if (grains >= size && (grains * 100n) % size === 0n) {
        const whole = grains / size;
        const cents = ((grains % size) * 100n) / size;
        const frac = cents ? '.' + cents.toString().padStart(2, '0').replace(/0$/, '') : '';
        return `${group(whole)}${frac}${suffix}`;
      }
    }
    return group(grains);
  }

  // XSL as the payment URI writes it: no separators, no trailing zeros (SIP section 3.4).
  function xslString(grains) {
    const whole = grains / GRAINS_PER_XSL;
    const frac = (grains % GRAINS_PER_XSL).toString().padStart(8, '0').replace(/0+$/, '');
    return frac ? `${whole}.${frac}` : `${whole}`;
  }

  function group(n) {
    return n.toString().replace(/\B(?=(\d{3})+(?!\d))/g, ',');
  }

  // For people: thousands separators, and grains or XSL as the site chose.
  function formatAmount(grains, unit) {
    if (unit === 'grains') return `${shortGrains(grains)} grains`;
    const [whole, frac] = xslString(grains).split('.');
    return `${group(BigInt(whole))}${frac ? '.' + frac : ''} XSL`;
  }

  // ---------------------------------------------------------------- Payment links (SIP)

  // RFC 3986 unreserved characters stay; everything else is percent-encoded UTF-8, so a
  // space is %20, never +.
  function encodeValue(s) {
    return encodeURIComponent(s).replace(/[!'()*]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
  }

  function cleanLabel(label) {
    const s = String(label ?? '')
      .replace(/[\p{Cc}\p{Cf}]/gu, '')
      .replace(/\s+/g, ' ')
      .trim();
    return [...s].slice(0, LABEL_MAX).join('');
  }

  function paymentQuery(grains, label) {
    const params = [];
    if (grains) params.push('amount=' + xslString(grains));
    const l = cleanLabel(label);
    if (l) params.push('label=' + encodeValue(l));
    return params.length ? '?' + params.join('&') : '';
  }

  // The canonical link, for an href.
  function paymentUri(address, grains, label) {
    return 'scruple:' + address.toLowerCase() + paymentQuery(grains, label);
  }

  // ---------------------------------------------------------------- QR codes

  // A small QR encoder (ISO/IEC 18004, model 2), after Project Nayuki's MIT-licensed design.
  // SIP section 3.7: the scheme and address go in uppercase in an alphanumeric segment,
  // which packs them tighter, and the parameters follow in a byte segment.
  const QR = (() => {
    const ECL = { L: [0, 1], M: [1, 0], Q: [2, 3], H: [3, 2] }; // [table row, format bits]
    const ECC_PER_BLOCK = [
      [-1, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28, 28, 28, 30, 30, 26, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30],
      [-1, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28],
      [-1, 13, 22, 18, 26, 18, 24, 18, 22, 20, 24, 28, 26, 24, 20, 30, 24, 28, 28, 26, 30, 28, 30, 30, 30, 30, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30],
      [-1, 17, 28, 22, 16, 22, 28, 26, 26, 24, 28, 24, 28, 22, 24, 24, 30, 28, 28, 26, 28, 30, 24, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30],
    ];
    const NUM_BLOCKS = [
      [-1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8, 8, 9, 9, 10, 12, 12, 12, 13, 14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 24, 25],
      [-1, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21, 23, 25, 26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49],
      [-1, 1, 1, 2, 2, 4, 4, 6, 6, 8, 8, 8, 10, 12, 16, 12, 17, 16, 18, 21, 20, 23, 23, 25, 27, 29, 34, 34, 35, 38, 40, 43, 45, 48, 51, 53, 56, 59, 62, 65, 68],
      [-1, 1, 1, 2, 4, 4, 4, 5, 6, 8, 8, 11, 11, 16, 16, 18, 16, 19, 21, 25, 25, 25, 34, 30, 32, 35, 37, 40, 42, 45, 48, 51, 54, 57, 60, 63, 66, 70, 74, 77, 81],
    ];
    const ALNUM = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:';

    function pushBits(bits, value, len) {
      for (let i = len - 1; i >= 0; i--) bits.push((value >>> i) & 1);
    }

    function alnumSegment(text) {
      const bits = [];
      let i = 0;
      for (; i + 1 < text.length; i += 2) pushBits(bits, ALNUM.indexOf(text[i]) * 45 + ALNUM.indexOf(text[i + 1]), 11);
      if (i < text.length) pushBits(bits, ALNUM.indexOf(text[i]), 6);
      return { mode: 2, count: text.length, countBits: [9, 11, 13], bits };
    }

    function byteSegment(text) {
      const bytes = new TextEncoder().encode(text);
      const bits = [];
      for (const b of bytes) pushBits(bits, b, 8);
      return { mode: 4, count: bytes.length, countBits: [8, 16, 16], bits };
    }

    function isAlnum(text) {
      return [...text].every((c) => ALNUM.includes(c));
    }

    function rawModules(ver) {
      let r = (16 * ver + 128) * ver + 64;
      if (ver >= 2) {
        const n = Math.floor(ver / 7) + 2;
        r -= (25 * n - 10) * n - 55;
        if (ver >= 7) r -= 36;
      }
      return r;
    }

    function dataCodewords(ver, ecl) {
      return Math.floor(rawModules(ver) / 8) - ECC_PER_BLOCK[ecl[0]][ver] * NUM_BLOCKS[ecl[0]][ver];
    }

    function gfMul(x, y) {
      let z = 0;
      for (let i = 7; i >= 0; i--) {
        z = (z << 1) ^ ((z >>> 7) * 0x11d);
        z ^= ((y >>> i) & 1) * x;
      }
      return z;
    }

    function rsDivisor(degree) {
      const result = new Array(degree).fill(0);
      result[degree - 1] = 1;
      let root = 1;
      for (let i = 0; i < degree; i++) {
        for (let j = 0; j < degree; j++) {
          result[j] = gfMul(result[j], root);
          if (j + 1 < degree) result[j] ^= result[j + 1];
        }
        root = gfMul(root, 2);
      }
      return result;
    }

    function rsRemainder(data, divisor) {
      const result = new Array(divisor.length).fill(0);
      for (const b of data) {
        const factor = b ^ result.shift();
        result.push(0);
        divisor.forEach((c, i) => (result[i] ^= gfMul(c, factor)));
      }
      return result;
    }

    function addEcc(data, ver, ecl) {
      const numBlocks = NUM_BLOCKS[ecl[0]][ver];
      const eccLen = ECC_PER_BLOCK[ecl[0]][ver];
      const raw = Math.floor(rawModules(ver) / 8);
      const numShort = numBlocks - (raw % numBlocks);
      const shortLen = Math.floor(raw / numBlocks);
      const div = rsDivisor(eccLen);
      const blocks = [];
      for (let i = 0, k = 0; i < numBlocks; i++) {
        const dat = data.slice(k, k + shortLen - eccLen + (i < numShort ? 0 : 1));
        k += dat.length;
        const ecc = rsRemainder(dat, div);
        if (i < numShort) dat.push(0);
        blocks.push(dat.concat(ecc));
      }
      const out = [];
      for (let i = 0; i < blocks[0].length; i++) {
        blocks.forEach((block, j) => {
          if (i !== shortLen - eccLen || j >= numShort) out.push(block[i]);
        });
      }
      return out;
    }

    function alignmentPositions(ver) {
      if (ver === 1) return [];
      const n = Math.floor(ver / 7) + 2;
      const size = ver * 4 + 17;
      const step = ver === 32 ? 26 : Math.ceil((ver * 4 + 4) / (n * 2 - 2)) * 2;
      const result = [6];
      for (let pos = size - 7; result.length < n; pos -= step) result.splice(1, 0, pos);
      return result;
    }

    const MASKS = [
      (x, y) => (x + y) % 2 === 0,
      (x, y) => y % 2 === 0,
      (x) => x % 3 === 0,
      (x, y) => (x + y) % 3 === 0,
      (x, y) => (Math.floor(x / 3) + Math.floor(y / 2)) % 2 === 0,
      (x, y) => ((x * y) % 2) + ((x * y) % 3) === 0,
      (x, y) => (((x * y) % 2) + ((x * y) % 3)) % 2 === 0,
      (x, y) => (((x + y) % 2) + ((x * y) % 3)) % 2 === 0,
    ];

    function build(ver, ecl, codewords, mask) {
      const size = ver * 4 + 17;
      const m = Array.from({ length: size }, () => new Array(size).fill(false));
      const fn = Array.from({ length: size }, () => new Array(size).fill(false));
      const set = (x, y, dark) => {
        m[y][x] = dark;
        fn[y][x] = true;
      };
      for (let i = 0; i < size; i++) {
        set(6, i, i % 2 === 0);
        set(i, 6, i % 2 === 0);
      }
      for (const [cx, cy] of [[3, 3], [size - 4, 3], [3, size - 4]]) {
        for (let dy = -4; dy <= 4; dy++) {
          for (let dx = -4; dx <= 4; dx++) {
            const x = cx + dx, y = cy + dy;
            const d = Math.max(Math.abs(dx), Math.abs(dy));
            if (x >= 0 && x < size && y >= 0 && y < size) set(x, y, d !== 2 && d !== 4);
          }
        }
      }
      const align = alignmentPositions(ver);
      align.forEach((ay, i) => {
        align.forEach((ax, j) => {
          const last = align.length - 1;
          if ((i === 0 && j === 0) || (i === 0 && j === last) || (i === last && j === 0)) return;
          for (let dy = -2; dy <= 2; dy++) {
            for (let dx = -2; dx <= 2; dx++) set(ax + dx, ay + dy, Math.max(Math.abs(dx), Math.abs(dy)) !== 1);
          }
        });
      });
      const drawFormat = (msk) => {
        const data = (ecl[1] << 3) | msk;
        let rem = data;
        for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
        const bits = ((data << 10) | rem) ^ 0x5412;
        const bit = (i) => ((bits >>> i) & 1) !== 0;
        for (let i = 0; i <= 5; i++) set(8, i, bit(i));
        set(8, 7, bit(6));
        set(8, 8, bit(7));
        set(7, 8, bit(8));
        for (let i = 9; i < 15; i++) set(14 - i, 8, bit(i));
        for (let i = 0; i < 8; i++) set(size - 1 - i, 8, bit(i));
        for (let i = 8; i < 15; i++) set(8, size - 15 + i, bit(i));
        set(8, size - 8, true);
      };
      drawFormat(0); // reserves the area; drawn again once the mask is known
      if (ver >= 7) {
        let rem = ver;
        for (let i = 0; i < 12; i++) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
        const bits = (ver << 12) | rem;
        for (let i = 0; i < 18; i++) {
          const dark = ((bits >>> i) & 1) !== 0;
          const a = size - 11 + (i % 3), b = Math.floor(i / 3);
          set(a, b, dark);
          set(b, a, dark);
        }
      }
      let i = 0;
      for (let right = size - 1; right >= 1; right -= 2) {
        if (right === 6) right = 5;
        for (let vert = 0; vert < size; vert++) {
          for (let j = 0; j < 2; j++) {
            const x = right - j;
            const y = ((right + 1) & 2) === 0 ? size - 1 - vert : vert;
            if (!fn[y][x] && i < codewords.length * 8) {
              m[y][x] = ((codewords[i >>> 3] >>> (7 - (i & 7))) & 1) !== 0;
              i++;
            }
          }
        }
      }
      const masked = (msk) => {
        const out = m.map((row) => row.slice());
        for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) if (!fn[y][x] && MASKS[msk](x, y)) out[y][x] = !out[y][x];
        return out;
      };
      let chosen = mask;
      if (chosen === undefined) {
        let best = Infinity;
        for (let k = 0; k < 8; k++) {
          drawFormat(k);
          const p = penalty(masked(k));
          if (p < best) {
            best = p;
            chosen = k;
          }
        }
      }
      drawFormat(chosen);
      const result = masked(chosen);
      // The format bits sit on function modules, so copy them across unmasked.
      for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) if (fn[y][x]) result[y][x] = m[y][x];
      return { size, modules: result, version: ver, mask: chosen };
    }

    function penalty(m) {
      const size = m.length;
      let score = 0;
      const lines = [];
      for (let y = 0; y < size; y++) lines.push(m[y]);
      for (let x = 0; x < size; x++) lines.push(m.map((row) => row[x]));
      const pattern = [true, false, true, true, true, false, true];
      for (const line of lines) {
        let run = 1;
        for (let i = 1; i <= size; i++) {
          if (i < size && line[i] === line[i - 1]) run++;
          else {
            if (run >= 5) score += run - 2;
            run = 1;
          }
        }
        // Finder-like runs, with light modules (or the border) on either side.
        for (let i = 0; i + 7 <= size; i++) {
          if (!pattern.every((v, k) => line[i + k] === v)) continue;
          const lightBefore = [1, 2, 3, 4].every((k) => i - k < 0 || !line[i - k]);
          const lightAfter = [0, 1, 2, 3].every((k) => i + 7 + k >= size || !line[i + 7 + k]);
          if (lightBefore) score += 40;
          if (lightAfter) score += 40;
        }
      }
      for (let y = 0; y + 1 < size; y++) {
        for (let x = 0; x + 1 < size; x++) {
          const c = m[y][x];
          if (c === m[y][x + 1] && c === m[y + 1][x] && c === m[y + 1][x + 1]) score += 3;
        }
      }
      let dark = 0;
      for (const row of m) for (const v of row) if (v) dark++;
      const total = size * size;
      score += (Math.ceil(Math.abs(dark * 20 - total * 10) / total) - 1) * 10;
      return score;
    }

    // segments: texts, each encoded alphanumerically when it can be, else as bytes.
    function encode(texts, eclName = 'Q', opts = {}) {
      const ecl = ECL[eclName];
      const segs = texts.filter((t) => t.length).map((t) => (isAlnum(t) ? alnumSegment(t) : byteSegment(t)));
      for (let ver = opts.version ?? 1; ver <= (opts.version ?? 40); ver++) {
        const cb = ver <= 9 ? 0 : ver <= 26 ? 1 : 2;
        if (segs.some((s) => s.count >= 1 << s.countBits[cb])) continue;
        const used = segs.reduce((n, s) => n + 4 + s.countBits[cb] + s.bits.length, 0);
        const capacity = dataCodewords(ver, ecl) * 8;
        if (used > capacity) continue;
        const bits = [];
        for (const s of segs) {
          pushBits(bits, s.mode, 4);
          pushBits(bits, s.count, s.countBits[cb]);
          bits.push(...s.bits);
        }
        pushBits(bits, 0, Math.min(4, capacity - bits.length));
        pushBits(bits, 0, (8 - (bits.length % 8)) % 8);
        for (let pad = 0xec; bits.length < capacity; pad ^= 0xec ^ 0x11) pushBits(bits, pad, 8);
        const bytes = [];
        for (let i = 0; i < bits.length; i += 8) bytes.push(bits.slice(i, i + 8).reduce((a, b) => (a << 1) | b, 0));
        return build(ver, ecl, addEcc(bytes, ver, ecl), opts.mask);
      }
      throw new Error('Too much data for a QR code.');
    }

    return { encode };
  })();

  // The QR code for a payment: uppercase scheme and address, then the parameters.
  function paymentQr(address, grains, label) {
    return QR.encode(['SCRUPLE:' + address.toUpperCase(), paymentQuery(grains, label)], 'Q');
  }

  function qrSvg(qr) {
    const border = 4;
    const n = qr.size + border * 2;
    let d = '';
    qr.modules.forEach((row, y) => {
      row.forEach((dark, x) => {
        if (dark) d += `M${x + border} ${y + border}h1v1h-1z`;
      });
    });
    return `<svg viewBox="0 0 ${n} ${n}" shape-rendering="crispEdges" aria-hidden="true" focusable="false"><rect width="${n}" height="${n}" fill="#fff"/><path d="${d}" fill="#111"/></svg>`;
  }

  // ---------------------------------------------------------------- The element

  const LOGO = '<svg viewBox="0 0 256 256" aria-hidden="true" focusable="false"><circle cx="128" cy="128" r="128" fill="#78A47B"/><path fill="#fff" d="M114.28 200Q96.23 200 85.64 195.88Q75.04 191.76 70.33 185.29Q65.63 178.81 65.63 171.36Q65.63 162.92 71.02 158.11Q76.42 153.31 85.64 153.31Q86.81 168.02 93.78 177.73Q100.74 187.44 114.87 187.44Q126.05 187.44 133.31 180.48Q140.57 173.51 144.3 161.45Q148.02 149.38 148.42 133.69L102.31 133.69L102.31 121.92L148.42 121.92Q147.83 96.22 141.35 82.39Q134.88 68.56 118.99 68.56Q109.57 68.56 104.08 72.97Q98.58 77.38 96.23 83.96Q93.88 90.53 93.88 97.2Q82.69 97.2 75.83 93.57Q68.96 89.94 68.96 81.31Q68.96 75.03 73.77 69.24Q78.57 63.46 89.17 59.73Q99.76 56 117.22 56Q139.19 56 153.42 64.53Q167.64 73.07 174.51 88.37Q181.37 103.67 181.37 124.27Q181.37 147.81 173.43 164.78Q165.48 181.75 150.48 190.88Q135.47 200 114.28 200Z"/></svg>';

  const STYLE = `
:host{--donate-accent:#4f8455;--donate-accent-text:#fff;--donate-bg:#fff;--donate-fg:#1a1a17;--donate-muted:#6a675e;--donate-line:#e2e0d9;--donate-soft:#f6f5f1;--donate-track:#ecebe5;--donate-strong:#1a1a17;--donate-strong-text:#fff;--donate-radius:16px;--donate-font:system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;--donate-mono:ui-monospace,"SF Mono",Menlo,Consolas,monospace;display:block;max-width:400px;font-family:var(--donate-font);color:var(--donate-fg);line-height:1.4}
:host([layout=compact]){max-width:640px;container-type:inline-size}
:host([layout=button]){display:inline-block;max-width:none}
:host([hidden]){display:none}
@media (prefers-color-scheme:dark){:host(:not([theme=light])){--donate-accent:#8fbf92;--donate-accent-text:#13200f;--donate-bg:#1c1e1b;--donate-fg:#eceee8;--donate-muted:#a5aa9f;--donate-line:#2e322d;--donate-soft:#262925;--donate-track:#2e322d;--donate-strong:#8fbf92;--donate-strong-text:#13200f}}
:host([theme=dark]){--donate-accent:#8fbf92;--donate-accent-text:#13200f;--donate-bg:#1c1e1b;--donate-fg:#eceee8;--donate-muted:#a5aa9f;--donate-line:#2e322d;--donate-soft:#262925;--donate-track:#2e322d;--donate-strong:#8fbf92;--donate-strong-text:#13200f}
*{box-sizing:border-box}
[hidden]{display:none!important}
button,a{font:inherit}
button:focus-visible,a:focus-visible{outline:2px solid var(--donate-accent);outline-offset:2px}
.card{background:var(--donate-bg);border:1px solid var(--donate-line);border-radius:var(--donate-radius);padding:24px;display:flex;flex-direction:column;gap:20px}
.head{display:flex;align-items:center;gap:12px}
.logo{width:36px;height:36px;flex:none;display:block}
.logo svg,.mark svg{width:100%;height:100%;display:block}
.title{font-size:17px;font-weight:600;margin:0}
.sub,.small,.goal,.equiv,.foot{font-size:13px;color:var(--donate-muted)}
.tally{display:flex;flex-direction:column;gap:8px}
.row{display:flex;justify-content:space-between;align-items:baseline;gap:12px}
.raised{font-size:22px;font-weight:700}
.raised span{font-size:14px;font-weight:500;color:var(--donate-muted)}
.bar{height:8px;background:var(--donate-track);border-radius:999px;overflow:hidden}
.fill{height:100%;background:var(--donate-accent);border-radius:999px}
.pay{display:flex;flex-direction:column;gap:20px}
.amounts{display:flex;flex-direction:column;gap:8px}
.chips{display:flex;gap:8px;flex-wrap:wrap}
.chip{height:36px;padding:0 14px;border-radius:999px;border:1px solid var(--donate-line);background:transparent;color:var(--donate-fg);font-size:14px;font-weight:500;cursor:pointer}
.chip[aria-pressed=true]{background:var(--donate-accent);border-color:var(--donate-accent);color:var(--donate-accent-text)}
.qr{position:relative;width:220px;max-width:100%;align-self:center;background:#fff;border-radius:12px;padding:4px}
.qr svg{display:block;width:100%;height:auto}
.mark{position:absolute;left:50%;top:50%;width:18%;height:18%;transform:translate(-50%,-50%);border:4px solid #fff;border-radius:50%;background:#fff}
.addrbox{display:flex;flex-direction:column;gap:6px}
.addr{font-family:var(--donate-mono);font-size:13px;line-height:1.5;word-break:break-all;background:var(--donate-soft);padding:10px 12px;border-radius:8px;user-select:all}
.actions{display:flex;gap:10px}
.open{flex:1;min-height:44px;display:flex;align-items:center;justify-content:center;background:var(--donate-strong);color:var(--donate-strong-text);border-radius:10px;font-size:15px;font-weight:600;text-decoration:none;padding:0 12px}
.copy{min-height:44px;padding:0 16px;border:1px solid var(--donate-line);background:transparent;color:var(--donate-fg);border-radius:10px;font-size:15px;font-weight:500;cursor:pointer}
.foot{text-align:center;font-size:12px}
.compact{background:var(--donate-bg);border:1px solid var(--donate-line);border-radius:14px;padding:16px 20px;display:flex;align-items:center;gap:20px;position:relative}
.compact .logo{width:40px;height:40px}
.cmid{flex:1;min-width:0;display:flex;flex-direction:column;gap:8px}
.cmid .title{font-size:15px}
.cmid .bar{height:6px}
.donate{min-height:44px;padding:0 20px;border:0;background:var(--donate-strong);color:var(--donate-strong-text);border-radius:10px;font-size:15px;font-weight:600;cursor:pointer;flex:none}
.wrap{position:relative;display:inline-block}
.pill{min-height:44px;padding:0 18px 0 7px;border:0;background:var(--donate-accent);color:var(--donate-accent-text);border-radius:999px;font-size:15px;font-weight:600;display:inline-flex;align-items:center;gap:10px;cursor:pointer}
.pill .logo{width:30px;height:30px;border:2px solid #fff;border-radius:50%}
.panel{position:absolute;z-index:1000;top:calc(100% + 10px);left:0;width:300px;max-width:calc(100vw - 24px);background:var(--donate-bg);color:var(--donate-fg);border:1px solid var(--donate-line);border-radius:14px;padding:18px;box-shadow:0 18px 40px -18px rgba(0,0,0,.45)}
.compact .panel{left:auto;right:0}
@container (max-width:460px){.compact{gap:14px;padding:14px 16px}.compact .row{flex-direction:column;align-items:flex-start;gap:2px}}
.panel .pay{gap:14px}
.panel .qr{width:200px}
.panel .addr{font-size:12px}
.phead{display:flex;justify-content:space-between;align-items:center;margin-bottom:14px}
.phead .title{font-size:15px}
.close{width:36px;height:36px;border:0;background:var(--donate-soft);color:var(--donate-fg);border-radius:8px;display:flex;align-items:center;justify-content:center;cursor:pointer}
.error{border:1px solid #e9c9bf;background:#fff;color:#1a1a17;border-radius:14px;padding:16px 18px;font-size:14px;line-height:1.5}
.error strong{display:block;color:#8a2c14;margin-bottom:4px}
`;

  let sheet = null;
  function adoptStyle(root) {
    if (!sheet) {
      sheet = new CSSStyleSheet();
      sheet.replaceSync(STYLE);
    }
    root.adoptedStyleSheets = [sheet];
  }

  const esc = (s) => String(s).replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

  // Reads the attributes, or throws with a reason for the site owner.
  function readConfig(el) {
    const { address, network } = parseAddress(el.getAttribute('address'));
    const unit = (el.getAttribute('unit') || 'xsl').toLowerCase();
    if (unit !== 'xsl' && unit !== 'grains') throw new Error('unit must be "xsl" or "grains".');
    const goalText = el.getAttribute('goal');
    const goal = goalText ? parseAmount(goalText, unit) : null;
    const amountsText = el.getAttribute('amounts');
    const amounts = amountsText ? amountsText.split(',').filter((s) => s.trim()).map((s) => parseAmount(s, unit)) : [];
    if (amounts.length > 6) throw new Error('Give at most 6 suggested amounts.');
    const layout = (el.getAttribute('layout') || 'card').toLowerCase();
    if (!['card', 'compact', 'button'].includes(layout)) throw new Error('layout must be "card", "compact" or "button".');
    let server = el.getAttribute('server');
    if (server === null) server = DEFAULT_SERVER;
    server = server.trim().replace(/\/+$/, '');
    if (server === 'none') server = '';
    if (server && !/^https?:\/\//.test(server)) throw new Error('server must be a web address starting with https://, or "none".');
    if (/[?#@\s]/.test(server)) throw new Error('server must be the tally server\'s address alone, such as https://tally.example.org.');
    const given = cleanLabel(el.getAttribute('label'));
    const label = given || 'Donate with Scruple';
    const showAddress = el.hasAttribute('show-address');
    return { address, network, unit, goal, amounts, layout, server, label, titled: Boolean(given), showAddress };
  }

  const Base = typeof HTMLElement === 'undefined' ? class {} : HTMLElement;

  class ScrupleDonate extends Base {
    static observedAttributes = ['address', 'label', 'goal', 'amounts', 'unit', 'layout', 'server', 'theme', 'show-address'];

    constructor() {
      super();
      this.attachShadow({ mode: 'open' });
      adoptStyle(this.shadowRoot);
      this._selected = null; // index into amounts, or null for "any"
      this._tally = null;
      this._open = false;
      this.shadowRoot.addEventListener('click', (e) => this._click(e));
      this.shadowRoot.addEventListener('keydown', (e) => {
        if (e.key === 'Escape' && this._open) this._toggle(false, true);
      });
      this._outside = (e) => {
        if (this._open && !e.composedPath().includes(this)) this._toggle(false);
      };
    }

    connectedCallback() {
      document.addEventListener('click', this._outside);
      this._render();
    }

    disconnectedCallback() {
      document.removeEventListener('click', this._outside);
      this._abort?.abort();
    }

    attributeChangedCallback(name, before, after) {
      if (before === after || !this.isConnected) return;
      if (name !== 'theme') this._render();
    }

    _render() {
      let cfg;
      try {
        cfg = readConfig(this);
      } catch (err) {
        this._cfg = null;
        this.shadowRoot.innerHTML = `<div class="error" role="alert" part="error"><strong>This donation box has a problem</strong>${esc(err.message)}</div>`;
        return;
      }
      const tallyKey = cfg.goal ? cfg.server + '|' + cfg.address + '|' + cfg.goal : '';
      if (this._tallyKey !== tallyKey) {
        this._tallyKey = tallyKey;
        this._tally = null;
        this._fetchTally(cfg);
      }
      if (this._selected !== null && this._selected >= cfg.amounts.length) this._selected = null;
      this._cfg = cfg;
      const body = cfg.layout === 'card' ? this._card(cfg) : cfg.layout === 'compact' ? this._compact(cfg) : this._button(cfg);
      this.shadowRoot.innerHTML = body;
      this._update();
    }

    _logo() {
      return `<span class="logo" part="logo">${LOGO}</span>`;
    }

    _subtitle(cfg) {
      return cfg.network === 'mainnet' ? 'Donate with Scruple (XSL)' : `Donate with Scruple (${cfg.network})`;
    }

    // The heading, and the line under it. Without a label of its own, the line under it would
    // only say the heading again, so it becomes the heading instead.
    _heading(cfg) {
      return cfg.titled ? [esc(cfg.label), this._subtitle(cfg)] : [this._subtitle(cfg), ''];
    }

    _pay(cfg, short) {
      const copy = short ? 'Copy' : 'Copy address';
      const chips = cfg.amounts.length
        ? `<div class="amounts" part="amounts"><span class="small" id="amount-label">Amount in ${cfg.unit === 'grains' ? 'grains' : 'XSL'}</span><div class="chips" role="group" aria-labelledby="amount-label">${cfg.amounts
            .map((g, i) => `<button type="button" class="chip" part="amount" data-amount="${i}">${esc(formatAmount(g, cfg.unit).replace(/ (XSL|grains)$/, ''))}</button>`)
            .join('')}<button type="button" class="chip" part="amount" data-amount="any">Any</button></div><div class="equiv" data-equiv hidden></div></div>`
        : '';
      return `<div class="pay">${chips}
<div class="qr" part="qr"><div data-qr></div><span class="mark">${LOGO}</span></div>
${cfg.showAddress ? `<div class="addrbox"><span class="small">Address</span><code class="addr" part="address">${esc(cfg.address)}</code></div>` : ''}
<div class="actions"><a class="open" part="open" data-open>Open in wallet</a><button type="button" class="copy" part="copy" data-copy="${copy}">${copy}</button></div></div>`;
    }

    _tallyBlock() {
      return '<div class="tally" part="tally" data-tally hidden></div>';
    }

    _card(cfg) {
      const host = cfg.server ? new URL(cfg.server).host : '';
      const [title, sub] = this._heading(cfg);
      return `<div class="card" part="card">
<div class="head">${this._logo()}<div><p class="title" part="title">${title}</p>${sub ? `<div class="sub">${sub}</div>` : ''}</div></div>
${this._tallyBlock()}
${this._pay(cfg)}
${host ? `<div class="foot" data-foot data-host="${esc(host)}" hidden></div>` : ''}</div>`;
    }

    _panel(cfg) {
      return `<div class="panel" part="panel" role="dialog" aria-label="Donate with Scruple" data-panel hidden>
<div class="phead"><p class="title">Scan to donate</p><button type="button" class="close" aria-label="Close" data-close><svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18"/></svg></button></div>
${this._pay(cfg, true)}</div>`;
    }

    _compact(cfg) {
      const [title, sub] = this._heading(cfg);
      return `<div class="compact" part="card">${this._logo()}
<div class="cmid"><div class="row"><span class="title" part="title">${title}</span><span class="goal" data-short>${sub}</span></div><div class="bar" part="bar" data-cbar hidden><div class="fill" part="fill"></div></div></div>
<button type="button" class="donate" part="button" aria-expanded="false" data-toggle>Donate</button>${this._panel(cfg)}</div>`;
    }

    _button(cfg) {
      return `<div class="wrap"><button type="button" class="pill" part="button" aria-expanded="false" data-toggle>${this._logo()}Donate XSL</button>${this._panel(cfg)}</div>`;
    }

    // Refreshes the parts that change with the chosen amount and the tally.
    _update() {
      const cfg = this._cfg;
      if (!cfg) return;
      const root = this.shadowRoot;
      const grains = this._selected === null ? null : cfg.amounts[this._selected];
      root.querySelectorAll('[data-amount]').forEach((b) => {
        const on = b.dataset.amount === 'any' ? this._selected === null : Number(b.dataset.amount) === this._selected;
        b.setAttribute('aria-pressed', String(on));
      });
      const equiv = root.querySelector('[data-equiv]');
      if (equiv) {
        equiv.hidden = !(grains && cfg.unit === 'grains');
        if (grains) equiv.textContent = `= ${formatAmount(grains, 'xsl')}, as your wallet will show it`;
      }
      const qr = root.querySelector('[data-qr]');
      if (qr) qr.innerHTML = qrSvg(paymentQr(cfg.address, grains, cfg.label));
      const open = root.querySelector('[data-open]');
      if (open) open.href = paymentUri(cfg.address, grains, cfg.label);
      const qrBox = root.querySelector('.qr');
      if (qrBox) qrBox.setAttribute('aria-label', `QR code to pay ${grains ? formatAmount(grains, cfg.unit) : 'any amount'} to this address`);
      qrBox?.setAttribute('role', 'img');
      this._showTally();
    }

    _showTally() {
      const cfg = this._cfg;
      const t = this._tally;
      const root = this.shadowRoot;
      const block = root.querySelector('[data-tally]');
      const foot = root.querySelector('[data-foot]');
      const short = root.querySelector('[data-short]');
      const cbar = root.querySelector('[data-cbar]');
      if (!t) {
        if (block) block.hidden = true;
        if (foot) foot.hidden = true;
        if (cbar) cbar.hidden = true;
        return;
      }
      const pct = cfg.goal ? Number((t.received * 1000n) / cfg.goal) / 10 : 0;
      const width = `${Math.min(100, pct)}%`;
      if (block) {
        const raised = formatAmount(t.received, cfg.unit).split(' ');
        const unitWord = raised.pop();
        block.innerHTML = `<div class="row"><span class="raised">${esc(raised.join(' '))} <span>${esc(unitWord)} raised</span></span>${cfg.goal ? `<span class="goal">of ${esc(formatAmount(cfg.goal, cfg.unit))}</span>` : ''}</div>${
          cfg.goal ? `<div class="bar" part="bar" role="progressbar" aria-label="Raised so far" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${Math.min(100, Math.round(pct))}"><div class="fill" part="fill"></div></div>` : ''
        }`;
        const fill = block.querySelector('.fill');
        if (fill) fill.style.width = width;
        block.hidden = false;
      }
      if (foot) {
        const gifts = t.gifts === 1 ? '1 gift' : `${group(t.gifts)} gifts`;
        foot.textContent = `${gifts} · counted by ${foot.dataset.host}`;
        foot.hidden = false;
      }
      if (short) short.textContent = cfg.goal ? `${formatAmount(t.received, cfg.unit).replace(/ (XSL|grains)$/, '')} of ${formatAmount(cfg.goal, cfg.unit)}` : `${formatAmount(t.received, cfg.unit)} raised`;
      if (cbar && cfg.goal) {
        cbar.hidden = false;
        cbar.firstElementChild.style.width = width;
      }
    }

    async _fetchTally(cfg) {
      this._abort?.abort();
      if (!cfg.server || !cfg.goal) return;
      const abort = (this._abort = new AbortController());
      // Canceled because the settings changed or the widget left the page: nothing to report.
      // Only a server that took too long is worth a warning.
      let slow = false;
      let timer;
      const ask = () => {
        clearTimeout(timer);
        timer = setTimeout(() => {
          slow = true;
          abort.abort();
        }, 10000);
        // No referrer: the server needs the address, not the page it's on.
        return fetch(`${cfg.server}/v1/tally/${cfg.address}`, { signal: abort.signal, credentials: 'omit', referrerPolicy: 'no-referrer' });
      };
      try {
        let res = await ask();
        // A server counting an address for the first time asks to be asked again shortly. Do,
        // once, while the visitor is still likely to be looking.
        if (res.status === 503) {
          const wait = Math.min(30, Number(res.headers.get('retry-after')) || 15);
          clearTimeout(timer);
          await new Promise((resolve, reject) => {
            const t = setTimeout(resolve, wait * 1000);
            abort.signal.addEventListener('abort', () => { clearTimeout(t); reject(new Error('canceled')); }, { once: true });
          });
          res = await ask();
        }
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const j = await res.json();
        if (j.address !== cfg.address || !/^\d+$/.test(String(j.received))) throw new Error('unexpected answer');
        this._tally = { received: BigInt(j.received), gifts: Math.max(0, Math.floor(Number(j.gifts))) || 0 };
        this._showTally();
      } catch (err) {
        if (!abort.signal.aborted || slow) {
          console.warn(`scruple-donate: no total from ${cfg.server} (${err.message}). Showing the address alone.`);
        }
      } finally {
        clearTimeout(timer);
      }
    }

    _toggle(open, refocus) {
      const panel = this.shadowRoot.querySelector('[data-panel]');
      const toggle = this.shadowRoot.querySelector('[data-toggle]');
      if (!panel) return;
      this._open = open;
      panel.hidden = !open;
      toggle.setAttribute('aria-expanded', String(open));
      if (open) {
        // It opens from the button's edge; near the side of a small screen, move it back in.
        panel.style.transform = '';
        const r = panel.getBoundingClientRect();
        const room = document.documentElement.clientWidth;
        const shift = r.right > room - 12 ? room - 12 - r.right : r.left < 12 ? 12 - r.left : 0;
        if (shift) panel.style.transform = `translateX(${Math.round(Math.max(shift, 12 - r.left))}px)`;
        panel.querySelector('[data-close]').focus();
      }
      else if (refocus) toggle.focus();
    }

    async _click(e) {
      const t = e.target.closest('button');
      if (!t) return;
      if (t.dataset.amount !== undefined) {
        this._selected = t.dataset.amount === 'any' ? null : Number(t.dataset.amount);
        this._update();
      } else if (t.hasAttribute('data-copy')) {
        try {
          await navigator.clipboard.writeText(this._cfg.address);
          t.textContent = 'Copied';
        } catch {
          t.textContent = 'Select and copy';
        }
        setTimeout(() => (t.textContent = t.dataset.copy), 2000);
      } else if (t.hasAttribute('data-toggle')) {
        this._toggle(!this._open);
      } else if (t.hasAttribute('data-close')) {
        this._toggle(false, true);
      }
    }
  }

  const internals = { VERSION, parseAddress, parseAmount, shortGrains, xslString, formatAmount, paymentUri, paymentQuery, paymentQr, encodeQr: QR.encode, cleanLabel };
  if (typeof customElements !== 'undefined') {
    if (!customElements.get('scruple-donate')) customElements.define('scruple-donate', ScrupleDonate);
  } else {
    globalThis.scrupleDonateInternals = internals; // for the tests, outside a browser
  }
})();
