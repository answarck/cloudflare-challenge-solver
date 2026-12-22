#!/usr/bin/env python3
"""Fetches a page behind a Cloudflare challenge through cf-server.

This script is the client. It requests the page with curl. When Cloudflare answers with a
challenge, it POSTs that page to cf-server and sends the request the server returns (the solved
page's form submission or reload). It repeats while the answer is another challenge. The page
behind the challenge goes to stdout and progress goes to stderr.

    ./target/release/cf-server &
    python3 scripts/client.py stackoverflow.com/questions > page.html
    python3 scripts/client.py https://example.com/ --proxy socks5h://127.0.0.1:1080 -o page.html

Needs only the standard library and curl. The challenge is bound to the address that fetched it,
and the clearance to the address that solved it, so --proxy goes to both curl and the server.
The user agent is the one in cf-server's default profile, so the client and the solve agree on it.
"""

import argparse
import json
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path

USER_AGENT = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36"
BLOCK_MARKS = (b"Attention Required! | Cloudflare", b"Sorry, you have been blocked", b"error code: 1020")
REQUEST_TIMEOUT = 30


def log(message):
    print(message, file=sys.stderr, flush=True)


def is_challenge(page):
    return b"_cf_chl_opt" in page


def curl(url, headers, body, proxy):
    """Sends one request as the client, following redirects. Returns (status, final url, body)."""
    with tempfile.TemporaryDirectory() as directory:
        output = Path(directory) / "body"
        args = ["curl", "-sS", "-L", "--compressed", "--max-time", str(REQUEST_TIMEOUT), "-o", str(output), "-w", "%{http_code} %{url_effective}"]
        if proxy:
            args += ["-x", proxy]
        for name, value in headers:
            args += ["-H", f"{name}: {value}"]
        if body is not None:
            data = Path(directory) / "data"
            data.write_bytes(body.encode())
            args += ["--data-binary", f"@{data}"]
        args.append(url)
        result = subprocess.run(args, capture_output=True, text=True)
        if result.returncode != 0:
            raise RuntimeError(f"curl {url}: {result.stderr.strip() or f'exit {result.returncode}'}")
        status, final_url = result.stdout.split(" ", 1)
        return int(status), final_url, output.read_bytes() if output.exists() else b""


def solve(server, page, url, proxy, wait):
    """POSTs a challenge page to cf-server and returns the request it answers with."""
    job = {"html": page.decode("utf-8", errors="replace"), "url": url}
    if proxy:
        job["proxy"] = proxy
    if wait:
        job["wait"] = wait
    request = urllib.request.Request(server.rstrip("/") + "/solve", data=json.dumps(job).encode(), headers={"content-type": "application/json"}, method="POST")
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(request, timeout=(wait or 20) + 60) as response:
            return json.loads(response.read())
    except urllib.error.HTTPError as error:
        text = error.read().decode(errors="replace")
        try:
            text = json.loads(text).get("error", text)
        except ValueError:
            pass
        raise RuntimeError(f"cf-server answered {error.code}: {text}") from None
    except urllib.error.URLError as error:
        raise RuntimeError(f"cannot reach cf-server at {server} ({error.reason}), start it with ./target/release/cf-server") from None


def fetch(target, server, proxy, wait, rounds):
    """Returns (status, url, page) of the page behind the challenge."""
    status, url, page = curl(target, [("user-agent", USER_AGENT)], None, proxy)
    log(f"GET {url} -> {status}{', challenge' if is_challenge(page) else ''}")
    solved = 0
    while is_challenge(page):
        if solved == rounds:
            raise RuntimeError(f"still challenged after {solved} solves")
        navigation = solve(server, page, url, proxy, wait)
        solved += 1
        log(f"solve {solved}: send {navigation['method']} {navigation['url']}")
        headers = [(name, value) for name, value in navigation["headers"] if name != "accept-encoding"]
        body = navigation["body"]
        if body is None and navigation["method"] != "GET":
            body = ""
        status, url, page = curl(navigation["url"], headers, body, proxy)
        log(f"{navigation['method']} {navigation['url']} -> {status}{', challenge' if is_challenge(page) else ''}")
    if any(mark in page for mark in BLOCK_MARKS):
        raise RuntimeError(f"Cloudflare blocked the request ({status})")
    return status, url, page


def main():
    parser = argparse.ArgumentParser(description="Fetch a page behind a Cloudflare challenge through cf-server.")
    parser.add_argument("target", help="host or URL, e.g. stackoverflow.com or https://stackoverflow.com/questions")
    parser.add_argument("--server", default="http://127.0.0.1:8080", help="cf-server address (default %(default)s)")
    parser.add_argument("--proxy", help="exit for curl and the solve, e.g. socks5h://127.0.0.1:1080")
    parser.add_argument("--wait", type=float, help="time limit per solve in seconds")
    parser.add_argument("--rounds", type=int, default=3, help="challenges to solve before giving up (default %(default)s)")
    parser.add_argument("-o", "--output", help="write the page to this file instead of stdout")
    arguments = parser.parse_args()
    target = arguments.target if "://" in arguments.target else "https://" + arguments.target
    try:
        status, url, page = fetch(target, arguments.server, arguments.proxy, arguments.wait, arguments.rounds)
    except RuntimeError as error:
        log(f"error {error}")
        return 1
    log(f"done {status} {url}, {len(page)} bytes")
    if arguments.output:
        Path(arguments.output).write_bytes(page)
    else:
        sys.stdout.buffer.write(page)
    return 0


if __name__ == "__main__":
    sys.exit(main())
