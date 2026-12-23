#!/usr/bin/env python3
"""Render the static website, including the whitepaper, into site/.

Requires the `markdown` Python package (`python3 -m pip install markdown`).
"""
from __future__ import annotations

import shutil
from pathlib import Path

import markdown

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "docs" / "WHITEPAPER.md"
OUT = ROOT / "site" / "whitepaper" / "index.html"
RAW = ROOT / "site" / "whitepaper.md"

TEMPLATE = """<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>SaveCoins Whitepaper — Protocol 5.0.0</title>
  <meta name="description" content="SaveCoins svc-v2 protocol 5.0.0 whitepaper: P-521/SHA-512 proof-of-work cash with SPV, onion and clearnet peers.">
  <link rel="icon" href="/favicon.svg" type="image/svg+xml">
  <link rel="stylesheet" href="/style.css">
</head>
<body>
  <header class="site-header">
    <div class="wrap bar">
      <a class="brand" href="/">SaveCoins <span>SVC</span></a>
      <nav>
        <a href="/">Overview</a>
        <a class="active" href="/whitepaper/">Whitepaper</a>
        <a href="/#network">Network</a>
        <a href="https://github.com/excal1bur-bit/SaveCoins">GitHub</a>
      </nav>
    </div>
  </header>

  <main class="wrap paper">
    <div class="paper-tools">
      <a href="/">← Back to overview</a>
      <span>
        <a href="/whitepaper.md">Download Markdown</a>
        <button type="button" onclick="window.print()">Print / PDF</button>
      </span>
    </div>
    <p class="paper-note">
      Generated from <code>docs/WHITEPAPER.md</code> in the SaveCoins repository.
      The source Markdown and <code>docs/PROTOCOL.md</code> remain authoritative.
    </p>
    <article class="markdown">
{content}
    </article>
  </main>

  <footer class="site-footer">
    <div class="wrap">SaveCoins · experimental public early-beta network · no value, no warranty</div>
  </footer>
</body>
</html>
"""


def main() -> None:
    text = SOURCE.read_text(encoding="utf-8")
    content = markdown.markdown(
        text,
        extensions=["tables", "fenced_code", "toc", "sane_lists"],
        extension_configs={"toc": {"permalink": False}},
    )
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(TEMPLATE.format(content=content), encoding="utf-8")
    shutil.copyfile(SOURCE, RAW)
    print(f"wrote {OUT.relative_to(ROOT)} and {RAW.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
