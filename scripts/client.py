#!/usr/bin/env python3
"""Fetches a page behind a Cloudflare challenge through cf-server.

This script is the client. It requests the page, and when Cloudflare answers with a challenge it
POSTs that page to cf-server and sends the request the server returns (the solved page's form
submission or reload). It repeats while the answer is another challenge. The page behind the
challenge goes to stdout and progress goes to stderr.

    ./target/release/cf-server &
    python3 scripts/client.py stackoverflow.com/questions > page.html
    python3 scripts/client.py https://example.com/ --proxy socks5h://127.0.0.1:1080 -o page.html

The client's own TLS fingerprint decides whether a challenge can be solved at all. Cloudflare
scores the request that gets challenged, and a host set to challenge non-browser clients issues
one whose verdict is already decided: the widget answers `fail` however well it is solved. So this
uses curl_cffi (`pip install curl_cffi`) to request as Chrome does, and warns when it falls back
to curl. The challenge is bound to the address that fetched it and the clearance to the address
that solved it, so --proxy goes to both the client and the server.
"""

import argparse
import json
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

try:
    from curl_cffi import requests as browser
except ImportError:
    browser = None

IMPERSONATE = "chrome"
CURL_USER_AGENT = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36"
BLOCK_MARKS = (b"Attention Required! | Cloudflare", b"Sorry, you have been blocked", b"error code: 1020")
REQUEST_TIMEOUT = 30


def log(message):
    print(message, file=sys.stderr, flush=True)


def is_challenge(page):
    return b"_cf_chl_opt" in page


class Browser:
    """Requests as Chrome does, down to the TLS fingerprint, keeping one cookie jar."""

    def __init__(self, proxy):
        self.session = browser.Session(impersonate=IMPERSONATE, proxy=proxy)

    def request(self, method, url, headers, body):
        # The server's headers already carry every cookie, so the jar must not add its own.
        if headers:
            self.session.cookies.clear()
        try:
            response = self.session.request(method, url, headers=dict(headers) if headers else None, data=body, timeout=REQUEST_TIMEOUT, allow_redirects=True)
        except Exception as error:
            raise RuntimeError(f"{method} {url}: {error}") from None
        return response.status_code, str(response.url), response.content

    def cookie_header(self, host):
        return "; ".join(f"{name}={value}" for name, value in self.session.cookies.get_dict().items())


class Curl:
    """Fallback: curl's fingerprint is not a browser's, so strict hosts issue unsolvable challenges."""

    def __init__(self, proxy):
        self.proxy = proxy
        self.cookies = {}

    def request(self, method, url, headers, body):
        with tempfile.TemporaryDirectory() as directory:
            output, dump = Path(directory) / "body", Path(directory) / "headers"
            args = ["curl", "-sS", "-L", "--compressed", "--max-time", str(REQUEST_TIMEOUT), "-o", str(output), "-D", str(dump), "-w", "%{http_code} %{url_effective}", "-X", method]
            if self.proxy:
                args += ["-x", self.proxy]
            for name, value in headers or [("user-agent", CURL_USER_AGENT), ("cookie", self.cookie_header(""))]:
                if value:
                    args += ["-H", f"{name}: {value}"]
            if body is not None:
                data = Path(directory) / "data"
                data.write_bytes(body.encode())
                args += ["--data-binary", f"@{data}"]
            args.append(url)
            result = subprocess.run(args, capture_output=True, text=True)
            if result.returncode != 0:
                raise RuntimeError(f"curl {url}: {result.stderr.strip() or f'exit {result.returncode}'}")
            self.store(dump)
            status, final_url = result.stdout.split(" ", 1)
            return int(status), final_url, output.read_bytes() if output.exists() else b""

    def store(self, dump):
        """Keeps every cookie set across the redirect chain."""
        for line in dump.read_text(errors="replace").splitlines():
            name, _, value = line.partition(":")
            if name.strip().lower() == "set-cookie":
                pair = value.split(";", 1)[0].strip()
                if "=" in pair:
                    key, _, cookie = pair.partition("=")
                    self.cookies[key.strip()] = cookie.strip()

    def cookie_header(self, host):
        return "; ".join(f"{name}={value}" for name, value in self.cookies.items())


def solve(server, page, url, cookies, proxy, wait):
    """POSTs a challenge page to cf-server and returns the request it answers with."""
    job = {"html": page.decode("utf-8", errors="replace"), "url": url}
    if cookies:
        job["cookies"] = cookies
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


def fetch(target, server, proxy, wait, rounds, client):
    """Returns (status, url, page) of the page behind the challenge."""
    status, url, page = client.request("GET", target, None, None)
    log(f"GET {url} -> {status}{', challenge' if is_challenge(page) else ''}")
    solved = 0
    while is_challenge(page):
        if solved == rounds:
            raise RuntimeError(f"still challenged after {solved} solves")
        # The challenge token was minted for the session __cf_bm names, so the solve needs it.
        cookies = client.cookie_header(urllib.parse.urlparse(url).hostname or "")
        navigation = solve(server, page, url, cookies, proxy, wait)
        solved += 1
        log(f"solve {solved}: send {navigation['method']} {navigation['url']}")
        headers = [(name, value) for name, value in navigation["headers"] if name != "accept-encoding"]
        body = navigation["body"]
        if body is None and navigation["method"] != "GET":
            body = ""
        status, url, page = client.request(navigation["method"], navigation["url"], headers, body)
        log(f"{navigation['method']} {navigation['url']} -> {status}{', challenge' if is_challenge(page) else ''}")
    if any(mark in page for mark in BLOCK_MARKS):
        raise RuntimeError(f"Cloudflare blocked the request ({status})")
    return status, url, page


def main():
    parser = argparse.ArgumentParser(description="Fetch a page behind a Cloudflare challenge through cf-server.")
    parser.add_argument("target", help="host or URL, e.g. stackoverflow.com or https://stackoverflow.com/questions")
    parser.add_argument("--server", default="http://127.0.0.1:8080", help="cf-server address (default %(default)s)")
    parser.add_argument("--proxy", help="exit for the client and the solve, e.g. socks5h://127.0.0.1:1080")
    parser.add_argument("--wait", type=float, help="time limit per solve in seconds")
    parser.add_argument("--rounds", type=int, default=3, help="challenges to solve before giving up (default %(default)s)")
    parser.add_argument("--curl", action="store_true", help="request with curl even if curl_cffi is installed")
    parser.add_argument("-o", "--output", help="write the page to this file instead of stdout")
    arguments = parser.parse_args()
    target = arguments.target if "://" in arguments.target else "https://" + arguments.target
    if browser is None and not arguments.curl:
        log("warning: curl_cffi is not installed, requesting with curl. Its fingerprint is not a browser's, so a host")
        log("warning: set to challenge non-browser clients will issue a challenge that no solve can pass. pip install curl_cffi")
    client = Curl(arguments.proxy) if arguments.curl or browser is None else Browser(arguments.proxy)
    try:
        status, url, page = fetch(target, arguments.server, arguments.proxy, arguments.wait, arguments.rounds, client)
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
