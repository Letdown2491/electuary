#!/usr/bin/env python3
"""Builds the website's server guide from docs/running-a-server.md, so there's one guide to keep.

Run it after editing the guide. It rewrites the marked parts of site/run-a-server.html; the
header and footer around them are edited by hand. With --check it changes nothing and fails if
the page is out of date. It reads only the Markdown the guide uses, and stops on anything else.
"""

import html
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SOURCE = ROOT / "docs" / "running-a-server.md"
PAGE = ROOT / "site" / "run-a-server.html"
REPO = "https://github.com/Letdown2491/electuary"
SITE = "https://electuary.xyz/"


def slug(text):
    """The anchor GitHub gives a heading, so links to either copy work on both."""
    return re.sub(r"[^\w\- ]", "", text.lower()).replace(" ", "-")


def link(url):
    if url.startswith("../"):
        path = url[3:]
        target = ROOT / path
        if not target.exists():
            sys.exit(f"the guide links to {url}, which doesn't exist")
        return f"{REPO}/{'tree' if target.is_dir() else 'blob'}/main/{path.rstrip('/')}"
    if url.startswith(SITE):
        return url[len(SITE):] or "./"
    if url.startswith(("https://", "#")):
        return url
    sys.exit(f"don't know how to link to {url}")


def inline(text):
    # Code first: nothing inside it is Markdown.
    parts = re.split(r"(`[^`]+`)", text)
    codes = []
    for i, part in enumerate(parts):
        if len(part) > 2 and part.startswith("`"):
            codes.append(f"<code>{html.escape(part[1:-1], quote=False)}</code>")
            parts[i] = f"\x00{len(codes) - 1}\x00"
        else:
            parts[i] = html.escape(part, quote=False).replace("'", "’")
            parts[i] = re.sub(r'"([^"]*)"', r"“\1”", parts[i])
    out = "".join(parts)
    out = re.sub(r"\[([^\]]+)\]\(([^)\s]+)\)", lambda m: f'<a href="{html.escape(link(m[2]))}">{m[1]}</a>', out)
    out = re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", out)
    return re.sub(r"\x00(\d+)\x00", lambda m: codes[int(m[1])], out)


def row(line):
    return [cell.strip() for cell in line.strip().strip("|").split("|")]


def convert(text):
    lines = text.split("\n")
    lead, body, contents = None, [], []
    i = 0
    while i < len(lines):
        line = lines[i]
        if not line.strip():
            i += 1
        elif line.startswith("```"):
            end = lines.index("```", i + 1)
            code = html.escape("\n".join(lines[i + 1:end]), quote=False)
            copy = "" if "$ electuary status" in code else '\n  <button class="btn btn--quiet cmd__copy" type="button" data-copy hidden>Copy</button>'
            body.append(f'<div class="cmd">\n  <pre tabindex="0"><code>{code}</code></pre>{copy}\n</div>')
            i = end + 1
        elif line.startswith("# "):
            i += 1
        elif line.startswith("## "):
            title = line[3:].strip()
            contents.append(f'<li><a href="#{slug(title)}">{inline(title)}</a></li>')
            body.append(f'<h2 id="{slug(title)}">{inline(title)}</h2>')
            i += 1
        elif line.startswith("- "):
            items = []
            while i < len(lines) and lines[i].startswith("- "):
                items.append(f"  <li>{inline(lines[i][2:])}</li>")
                i += 1
            body.append('<ul class="ticks">\n' + "\n".join(items) + "\n</ul>")
        elif line.startswith("|"):
            head, rows = row(line), []
            i += 2
            while i < len(lines) and lines[i].startswith("|"):
                rows.append(row(lines[i]))
                i += 1
            th = "".join(f'<th scope="col">{inline(c)}</th>' for c in head)
            trs = "\n".join("    <tr>" + "".join(f"<td>{inline(c)}</td>" for c in r) + "</tr>" for r in rows)
            body.append(f'<div class="table-scroll" tabindex="0" role="region" aria-label="{html.escape(head[0])} table"><table class="board">\n  <thead><tr>{th}</tr></thead>\n  <tbody>\n{trs}\n  </tbody>\n</table></div>')
        elif re.match(r"(#{3,}|>|\* |\d+\. |\s|!\[|<)", line):
            sys.exit(f"line {i + 1}: this script can't convert: {line[:60]}")
        else:
            paragraph = []
            while i < len(lines) and lines[i].strip() and not re.match(r"(```|#|- |\|)", lines[i]):
                paragraph.append(lines[i])
                i += 1
            out = inline(" ".join(paragraph))
            if lead is None:
                lead = f'<p class="lead">{out}</p>'
            else:
                body.append(f"<p>{out}</p>")
    return {"lead": lead, "contents": "\n".join(contents), "guide": "\n".join(body)}


def main():
    page = old = PAGE.read_text(encoding="utf-8")
    for name, content in convert(SOURCE.read_text(encoding="utf-8")).items():
        start, end = f"<!-- {name}:start -->", f"<!-- {name}:end -->"
        if page.count(start) != 1 or page.count(end) != 1:
            sys.exit(f"{PAGE.name} should have one {start} and one {end}")
        before, rest = page.split(start)
        page = f"{before}{start}\n{content}\n{end}{rest.split(end)[1]}"
    if "--check" in sys.argv[1:]:
        if page != old:
            sys.exit("site/run-a-server.html is out of date: run python3 tools/build_server_guide.py")
        print("The website's server guide matches docs/running-a-server.md.")
    elif page != old:
        PAGE.write_text(page, encoding="utf-8")
        print("Updated site/run-a-server.html.")


if __name__ == "__main__":
    main()
