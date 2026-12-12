#!/usr/bin/env python3
"""Recursively mirror the IBKR TWS API docs as clean Markdown.

IBKR publishes every docs page as Markdown (append `.md` to the page URL) and
exposes `llms.txt` indexes that list child pages / sub-indexes. This script
crawls the index tree starting from the TWS API root, collects every leaf
`.md` page, and writes it to `docs/IBKR/` preserving the remote path structure.

Usage:
    python3 scripts/fetch_ibkr_docs.py            # download everything
    python3 scripts/fetch_ibkr_docs.py --dry-run  # just count pages
"""

from __future__ import annotations

import argparse
import http.client
import os
import re
import sys
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from urllib.parse import urljoin, urlparse

ROOT_INDEX = "https://interactivebrokers.com/docs/tws-api/llms.txt"
DOCS_PREFIX = "/docs/"
OUT_ROOT = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "docs", "IBKR")
LINK_RE = re.compile(r"\[[^\]]*\]\((https?://[^)\s]+)\)")
UA = {"User-Agent": "Mozilla/5.0 (compatible; fire-docs-mirror/1.0)"}
MAX_RETRIES = 3
RETRY_DELAY_S = 1.5


def _https_get(url: str, timeout: int) -> tuple[int, str, dict[str, str]]:
    """One HTTPS GET via http.client — HTTPS-only by construction."""
    parsed = urlparse(url)
    path = parsed.path or "/"
    if parsed.query:
        path += "?" + parsed.query
    conn = http.client.HTTPSConnection(parsed.netloc, timeout=timeout)
    try:
        conn.request("GET", path, headers={**UA, "Accept-Encoding": "identity"})
        resp = conn.getresponse()
        body = resp.read().decode("utf-8", errors="replace")
        headers = {key.lower(): value for key, value in resp.getheaders()}
        return resp.status, body, headers
    finally:
        conn.close()


def fetch(url: str, timeout: int = 30) -> str:
    last_err: Exception | None = None
    for attempt in range(1, MAX_RETRIES + 1):
        try:
            current = url
            for _hop in range(10):  # bound any redirect chain
                parsed = urlparse(current)
                if parsed.scheme != "https":
                    raise ValueError(f"refusing non-https URL: {current}")
                status, body, headers = _https_get(current, timeout)
                if status in (301, 302, 303, 307, 308):
                    location = headers.get("location")
                    if not location:
                        raise RuntimeError(f"redirect with no Location: {current}")
                    current = urljoin(current, location)
                    continue
                if status != 200:
                    raise RuntimeError(f"HTTP {status} for {current}")
                return body
            raise RuntimeError(f"too many redirects: {url}")
        except Exception as err:  # noqa: BLE001 - record and retry
            last_err = err
            if attempt < MAX_RETRIES:
                time.sleep(RETRY_DELAY_S * attempt)
    raise RuntimeError(f"failed after {MAX_RETRIES} attempts: {last_err}")


def crawl_index(index_url: str, leaves: set[str], visited: set[str], errors: list[tuple[str, str]]) -> None:
    if index_url in visited:
        return
    visited.add(index_url)
    try:
        text = fetch(index_url)
    except Exception as err:  # noqa: BLE001
        errors.append((index_url, str(err)))
        return
    for match in LINK_RE.finditer(text):
        url = match.group(1).split("#")[0].strip()
        if url.endswith("llms.txt"):
            crawl_index(url, leaves, visited, errors)
        elif url.endswith(".md"):
            leaves.add(url)


def remote_relpath(md_url: str) -> str:
    path = urlparse(md_url).path
    if path.startswith(DOCS_PREFIX):
        path = path[len(DOCS_PREFIX):]
    return path.lstrip("/")


def download_page(md_url: str, errors: list[tuple[str, str]]) -> bool:
    out_root = os.path.realpath(OUT_ROOT)
    dest = os.path.realpath(os.path.join(OUT_ROOT, remote_relpath(md_url)))
    if dest != out_root and not dest.startswith(out_root + os.sep):
        errors.append((md_url, "rejected: path escapes output root"))
        return False
    os.makedirs(os.path.dirname(dest), exist_ok=True)
    try:
        content = fetch(md_url)
    except Exception as err:  # noqa: BLE001
        errors.append((md_url, str(err)))
        return False
    with open(dest, "w", encoding="utf-8") as handle:
        handle.write(content)
    return True


def main() -> int:
    parser = argparse.ArgumentParser(description="Mirror IBKR TWS API docs as Markdown.")
    parser.add_argument("--dry-run", action="store_true", help="Count pages without downloading.")
    parser.add_argument("--workers", type=int, default=6, help="Concurrent download workers.")
    args = parser.parse_args()

    print(f"Root index : {ROOT_INDEX}")
    print(f"Output root: {OUT_ROOT}")
    print("Crawling index tree ...")

    leaves: set[str] = set()
    visited: set[str] = set()
    errors: list[tuple[str, str]] = []
    crawl_index(ROOT_INDEX, leaves, visited, errors)

    print(f"  visited {len(visited)} index files")
    print(f"  found   {len(leaves)} leaf .md pages")

    if errors:
        print(f"  !! {len(errors)} index errors:")
        for url, err in errors[:10]:
            print(f"     - {url}: {err}")

    if args.dry_run:
        # Show a breakdown by top-level section.
        sections: dict[str, int] = {}
        for url in sorted(leaves):
            rel = remote_relpath(url)
            top = rel.split("/")[1] if rel.startswith("tws-api/") and len(rel.split("/")) > 1 else "(root)"
            sections[top] = sections.get(top, 0) + 1
        print("\nDry-run breakdown by section:")
        for name, count in sorted(sections.items(), key=lambda kv: -kv[1]):
            print(f"  {count:4d}  tws-api/{name}")
        print(f"\nTotal pages to download: {len(leaves)}")
        return 0

    os.makedirs(OUT_ROOT, exist_ok=True)
    print(f"\nDownloading {len(leaves)} pages with {args.workers} workers ...")
    done = 0
    ok = 0
    with ThreadPoolExecutor(max_workers=args.workers) as pool:
        futures = {pool.submit(download_page, url, errors): url for url in sorted(leaves)}
        for future in as_completed(futures):
            done += 1
            if future.result():
                ok += 1
            if done % 25 == 0 or done == len(leaves):
                print(f"  {done}/{len(leaves)} processed ({ok} ok, {len(errors)} errors)")

    print(f"\nDone. {ok} pages written under {OUT_ROOT}")
    if errors:
        print(f"!! {len(errors)} pages failed:")
        for url, err in errors[:20]:
            print(f"   - {url}: {err}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
