# scruple-donate

A donation box for Scruple (XSL) that any website can add with two lines of HTML. It shows a QR code that visitors' wallets can scan, an "Open in wallet" link, your address if you want it shown and, with a goal, progress toward it. It's one file of plain JavaScript with no dependencies, about 13 KB compressed, and it loads nothing else.

The easiest way to make your snippet is the maker on the [donation widget page](https://electuary.xyz/donation-widget.html). By hand, it looks like this:

```html
<script src="https://electuary.xyz/widget/0.1.0/scruple-donate.js" integrity="sha384-…" crossorigin="anonymous" defer></script>
<scruple-donate address="xsl1…" label="Help keep the lights on" goal="1000" amounts="5,10,25"></scruple-donate>
```

Use an address only for donations. The widget counts every payment the address receives, and it can't tell a gift from any other payment.

## Attributes

| Attribute | What it does |
| --- | --- |
| `address` | Your Scruple address. Required. Testnet and devnet addresses work too. |
| `label` | The heading, up to 80 characters. It also goes into the payment link, where wallets show it as the link's own words. Without one, the heading is "Donate with Scruple (XSL)" and the link says "Donate with Scruple". |
| `goal` | Optional. Shows how much has been given and a progress bar toward this amount, counted by the tally server. Without a goal, the widget contacts no server at all. |
| `amounts` | Optional. Up to 6 suggested amounts, separated by commas, shown as buttons that set the QR code's amount. |
| `unit` | `xsl` (the default) or `grains`. How `goal` and `amounts` are read and how totals are shown. Grains can be written short, as in `10k` or `1.5M`, and show that way when it stays exact. Payment links always carry XSL. |
| `layout` | `card` (the default), `compact` for one row, or `button` for a small button that opens the QR code. |
| `show-address` | Optional, with no value. Shows the address as text under the QR code, for visitors who want to check it. Without it, the QR code, "Open in wallet" and "Copy address" still carry the address. |
| `theme` | `auto` (the default) follows the visitor's light or dark setting, or choose `light` or `dark`. |
| `server` | The tally server that counts progress toward the goal. The default is `https://tally.electuary.xyz`. `none` turns progress off. |

A mistake in `address`, `goal`, `amounts`, `unit` or `layout` replaces the box with a message saying what's wrong, so a typo never shows a QR code for the wrong address.

## Styling

The widget draws inside a shadow root, so your site's CSS can't break it and it can't break your site. To restyle it, set CSS variables on the element:

```css
scruple-donate {
  --donate-accent: #b5401c;   /* progress bar and chosen amount */
  --donate-radius: 0;         /* corners of the card */
  --donate-font: Georgia, serif;
}
```

The others are `--donate-accent-text`, `--donate-bg`, `--donate-fg`, `--donate-muted`, `--donate-line`, `--donate-soft`, `--donate-track`, `--donate-strong`, `--donate-strong-text` and `--donate-mono`. For more control, style its parts with `::part()`: `card`, `logo`, `title`, `tally`, `bar`, `fill`, `amounts`, `amount`, `qr`, `address`, `open`, `copy`, `button`, `panel` and `error`.

It uses constructed stylesheets rather than `<style>` elements, so it works under a strict Content Security Policy. Your policy needs to allow the script itself and, for totals, a connection to the tally server.

## Payment links

The QR code and "Open in wallet" use `scruple:` payment links as the draft payment URI SIP describes, for example `scruple:xsl1…?amount=10&label=Help%20keep%20the%20lights%20on`. In the QR code the scheme and address go in uppercase, which packs them tighter. Opening a link only fills in a payment in the visitor's wallet. The wallet still asks them to check it, and picks the fee itself.

## Tally servers

The widget asks its tally server for `GET /v1/tally/<address>` and expects JSON like this:

```json
{ "address": "xsl1…", "received": "41250000000", "gifts": 38, "latest": 1765800000 }
```

`received` is the total in grains, as a string, counting confirmed payments only, and leaving out payments the owner makes to themselves (outputs to the address in a transaction that also spends from it). `gifts` is how many transactions paid it, which the card shows in its footer, and `latest` is the Unix time of the newest, or `null`. The answer must allow any origin with `Access-Control-Allow-Origin: *`.

A server counting an address for the first time can answer `503` with a `Retry-After` of up to 30 seconds, which it should expose with `Access-Control-Expose-Headers: retry-after`. The widget asks once more after that long. It sends no `Referer`, so the server learns the address but not the page it's on.

The tally server only ever supplies that number. The address, QR code and link come from your page, so a tally server that was hacked or lied could show a wrong total but never redirect a donation. If it doesn't answer, the widget leaves the totals out and works as before.

The total is only as honest as the address's owner. Payments from their other addresses count like anyone's, so an owner could send coins round in a loop to make the total look bigger. Visitors should read it as what the owner's address has received, not as proof of support.

To run your own, see [`electuary-tally`](../crates/electuary-tally/README.md).

## Hosting your own copy

Copy `scruple-donate.js` to your site and load it from there. Each release is also published at `https://electuary.xyz/widget/<version>/scruple-donate.js` and never changes, which is what lets the snippet pin it with `integrity`.

## Developing

`demo.html` shows every layout and state. Serve the folder with any static server and open `demo.html?server=<a tally server>` to see totals. The tests run in Node.js:

```sh
node --test "widget/test/*.test.mjs"
```

They check addresses, amounts and payment links against the SIP's test vectors, and QR codes against matrices checked module by module with a reference encoder. They also check that `site/widget/<version>/` holds this exact file, and that the maker on the donation widget page uses its integrity hash. To release a change, bump `VERSION` and the banner, copy the file to `site/widget/<version>/`, and update the hash in `site/donation-widget.js`. Never change a version that's already published, because sites pin its hash.
