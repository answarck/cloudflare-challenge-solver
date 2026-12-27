<h1 align="center">cloudflare challenge solver</h1>


## Build

```sh
cargo build --release
```

## Server

`cf-server` is for clients that meet the challenge themselves. The client POSTs the challenge page it was served. The server solves it, stops at the request the solved page makes next (its form submission or reload), and returns that request unsent, with the clearance for it. The client then sends the request itself.

```sh
./target/release/cf-server --listen 127.0.0.1:8080 --tunnel
curl -s localhost:8080/solve -H 'content-type: application/json' -d "$(jq -n --rawfile html page.html '{html: $html}')"
```

`scripts/client.py` does the whole client side. It fetches the page, POSTs each challenge page it gets to the server, and sends the returned request. It prints the page behind the challenge:

```sh
python3 scripts/client.py example.com/ -o page.html
# GET https://example.com/ -> 403, challenge
# solve 1: not escalated: passed without checkbox in 1197 ms, exit 203.0.113.7 (FI)
# POST https://example.com/ -> 200
# done 200 https://example.com/, 221382 bytes
```

It takes `--server` (default `http://127.0.0.1:8080`), `--proxy` (used for the client and the solve), `--wait`, `--rounds`, `--curl` and `-o`.

### The client's own fingerprint decides whether a challenge is solvable

Cloudflare scores the request that gets challenged. A host set to challenge non-browser clients issues a challenge whose verdict is already decided: the widget answers `fail` however well it is solved, and the clearance it hands out does not clear. No solver can pass that, so the client has to request as a browser does, TLS fingerprint included. `scripts/client.py` uses [curl_cffi](https://pypi.org/project/curl_cffi/) for that:

```sh
pip install curl_cffi
```

Without it the script falls back to curl and says so. Plain curl is fine against a host that challenges browsers too, and hopeless against one that only challenges non-browsers:

| | plain curl | curl_cffi impersonating Chrome |
|---|---|---|
| `stackoverflow.com/questions` | 403 challenge, solved, 200 | 403 challenge, solved, 200 |
| `www.coinbase.com` | 403 challenge, widget fails, never clears | 200, not challenged at all |

A client in another language needs the same thing: utls in Go, `wreq` or `rquest` in Rust, impersonation in whatever stack it uses.

The answer is that request and nothing else:

```json
{
  "method": "POST",
  "url": "https://example.com/",
  "headers": [["pragma", "no-cache"], ["user-agent", "Mozilla/5.0 ..."], ["cookie", "cf_clearance=...; __cf_bm=..."], ...],
  "body": "2c206264b6..."
}
```

Send it as it comes back: the headers are Chrome's list in Chrome's order and already carry the clearance cookie and the user agent the solve used, so nothing has to be added or reordered. `body` is `null` for a `GET`.

Anything that did not end in a request to send is an error instead, with no other field:

```json
{ "error": "no request to send, blocked: Cloudflare refused the request" }
```

A 4xx means the request was wrong (not a challenge page, bad JSON, no address), a 502 that the solve did not finish. The server's stderr carries the detail.

| request field | meaning |
|---|---|
| `html` | the challenge page as served |
| `url` | the address it was served at; read from the page's `cZone` and path when left out, so pass it for subdomains |
| `cookies` | a `Cookie` header of what the client holds for that host; the challenge token is tied to the session `__cf_bm` names, so forward it |
| `proxy` | exit for this solve, overriding the server's `--proxy` |
| `wait` | time limit in seconds, at most 120 |
| `seed` | pins the machine state and identity; random per request otherwise |

Without `html` the server fetches `url` itself and holds the request the same way; a `url` that is not challenged then has nothing to send and is an error.

The page's tokens were issued to the client's address, and `cf_clearance` is bound to the address that solved. So solve through the client's exit (`proxy`) and send the request from that same address. If it is answered with another challenge, POST that page again.

Server flags: `--listen` (default `127.0.0.1:8080`), `--concurrency` (solves at once, default the core count), `--proxy`, `--tunnel`, `--wait`, `--machine`, `--synthetic`. The server fetches whatever `url` and `proxy` a request names, so keep it on a private address.

In the library this is `Options::with_page(html)`, `Options::with_held_navigation()`, `Options::with_cookie_header(header)` and `Outcome::navigation`, plus `research_cf::challenge_url(html)` for the address.

`CF_LOG=1` prints each solve's timeline to the server's stderr.

## Library

```toml
[dependencies]
cloudflare-challenge-solver = { path = "../cloudflare-challenge-solver" }
```

Solve and read the response:

```rust
let options = research_cf::Options::new("https://graph.vshield.pro/").with_tunnel();
let outcome = research_cf::solve(&options)?;
println!("{} {}", outcome.status, outcome.body);
```

Let the library solve, then make the requests yourself:

```rust
let outcome = research_cf::solve(&research_cf::Options::new(url))?;
let clearance = &outcome.clearance;

let cookie = clearance.cookie("cf_clearance").expect("clearance cookie");
let cookie_line = clearance.cookie_header().unwrap();
let user_agent = &clearance.user_agent;

let mut request = ureq::get("https://graph.vshield.pro/");
for (name, value) in &clearance.headers {
    request = request.set(name, value);
}
let body = request.call()?.into_string()?;
```

`clearance.headers` is the exact header list, in Chrome's order, that the library would send for a document request to that host, cookie included. The cookie is bound to the exit address, so send it from the same address (`clearance.exit_address`), and keep the user agent identical.

Bring your own HTTP stack:

```rust
use research_cf::{HttpRequest, HttpResponse, Reply, Transport};

struct MyStack;

impl Transport for MyStack {
    fn dispatch(&self, request: HttpRequest, reply: Reply) {
        std::thread::spawn(move || match my_https_call(&request) {
            Ok((status, headers, body)) => reply.respond(HttpResponse::new(status, headers, body)),
            Err(error) => reply.fail(error.to_string()),
        });
    }
}

let options = research_cf::Options::new(url).with_transport(std::sync::Arc::new(MyStack));
let outcome = research_cf::solve(&options)?;
```

A working one is in `examples/curl_transport.rs`, which drives the whole challenge through `curl` subprocesses:

```sh
CF_CURL_PROXY=socks5h://127.0.0.1:1080 cargo run --release --example curl_transport -- https://graph.vshield.pro/
```

## Concurrency

State is per solve, not per process. Each solve runs on its own thread with its own V8 isolate, cookie jar, seed, identity and exit, so a process can run many at once.

```rust
let jobs: Vec<_> = (0..200).map(|index| Options::new(url).with_seed(index).with_synthetic_identity()).collect();
let results = research_cf::solve_many(jobs, 20);
```

`solve_many` keeps at most `concurrency` solves in flight and returns results in job order. `solve` itself is safe to call from any thread if you would rather drive it yourself, as `cf-server` does with `--concurrency` worker threads. The network runtime is shared; everything else is per solve, including the machine directory and the time zone.

Machine directories and time zones can differ between concurrent solves:

- Each machine directory (`--machine`) is loaded once and kept for the life of the process, and the tables derived from it (canvas, WebGL, fonts, layout, the realm shape) are parsed once per directory, so switching between directories costs nothing after the first solve on each.
- ICU keeps one default time zone per process, and V8 reads it for the Date cache, `Intl.DateTimeFormat` without a `timeZone` and `toLocale*String`. The build links with `-Wl,--wrap=_ZN6icu_788TimeZone13createDefaultEv` (see `build.rs`), which sends those reads to the zone of the solve running on the calling thread. A program that links this library itself, for example as part of a static library linked by a C toolchain, has to pass the same flag to its final link. Without it the zone falls back to process wide: the first zone wins and a solve asking for another fails instead of reporting an incoherent one. The symbol name carries the ICU major version, so a `v8` upgrade that moves ICU needs the name updated in `build.rs` and `src/session.rs` (the link then fails on the old `__real_` symbol until it is).

Synthetic identities are drawn from the locales of each solve's time zone.

Measured on 20 cores, through the tunnel and direct, 40 solves per run:

| | passed without PoW | escalated to checkbox |
|---|---|---|
| CPU per solve | 4.6 s | 7.8 s |
| wall per solve, uncontended | 3.1 s | 3.1 s |
| throughput ceiling | about 4 solves per second | about 2.5 solves per second |

Most of that CPU is Cloudflare's proof of work, which runs in six worker threads per solve, so throughput is bounded by cores, not by the library. Concurrency above the core count only adds latency: at 20 concurrent, p50 was 8.7 s and 16 of 20 cores were busy; at 40 concurrent, p50 was 14.2 s and throughput did not move.

Peak resident memory is about 140 MB per concurrent solve. `CF_HEAP_MB` (default 192) caps each isolate's heap; 96 still works, 64 crashes V8. `CF_NET_THREADS` sizes the shared network runtime, which defaults to the core count.

## Machine state

Battery and connection come from the seed and the wall clock, so runs minutes apart agree and runs hours apart differ like one laptop would, with no state on disk. The shapes are taken from measured Chrome-on-macOS telemetry: plugged in about 77 percent of the time and at exactly 100 percent in two thirds of samples, 8 to 12 hour discharges, a CC/CV recharge, and the two connection clusters that population shows (4g at 10 Mbps, 3g at 1.4 Mbps, RTT quantised to 50 ms). `storageQuota` and `jsHeapSizeLimit` are the constants Chrome reports there, so they never move.

`--synthetic` (`Options::with_synthetic_identity`) composes the reported display, window, cores, memory, colour depth, time zone and languages from corpus (`data/mac-corpus.json`), keeps them coherent, and keeps the GPU the profile was recorded on so canvas, WebGL, audio and font data still match the reported hardware. `Options::with_unsafe_gpu` also swaps the GPU class and the WebGL renderer strings, which leaves the rendered output disagreeing with the reported hardware. The corpus is mined offline by scripts outside this repository; nothing here reads telemetry at build or run time.
