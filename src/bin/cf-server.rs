//! HTTP front end for clients that meet a challenge themselves: POST the challenge page the client
//! was served, get back the request the solved page makes next, unsent, and the clearance for it.

use research_cf::{Error, Navigation, Options, DEFAULT_TUNNEL};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::Read;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: cf-server [--listen address] [--concurrency n] [--proxy url] [--tunnel] [--wait seconds] [--machine directory] [--synthetic]";
const DEFAULT_LISTEN: &str = "127.0.0.1:8080";
const MAX_BODY: u64 = 4 << 20;
const MAX_WAIT: Duration = Duration::from_secs(120);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SolveRequest {
  html: Option<String>,
  url: Option<String>,
  cookies: Option<String>,
  proxy: Option<String>,
  wait: Option<f64>,
  seed: Option<u64>,
}

struct Config {
  listen: String,
  concurrency: usize,
  proxy: Option<String>,
  wait: Option<Duration>,
  machine: Option<String>,
  synthetic: bool,
}

fn main() -> ExitCode {
  let arguments: Vec<String> = std::env::args().skip(1).collect();
  let config = match parse(&arguments) {
    Ok(config) => config,
    Err(reason) => {
      eprintln!("error {reason}");
      eprintln!("{USAGE}");
      return ExitCode::from(2);
    }
  };
  let server = match tiny_http::Server::http(&config.listen) {
    Ok(server) => Arc::new(server),
    Err(error) => {
      eprintln!("error cannot listen on {}: {error}", config.listen);
      return ExitCode::FAILURE;
    }
  };
  eprintln!("listening on http://{}/solve, {} solves at once", config.listen, config.concurrency);
  let config = Arc::new(config);
  let workers: Vec<_> = (0..config.concurrency)
    .map(|index| {
      let server = server.clone();
      let config = config.clone();
      std::thread::Builder::new()
        .name(format!("cf-server-{index}"))
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
          while let Ok(request) = server.recv() {
            handle(&config, request);
          }
        })
        .expect("server thread")
    })
    .collect();
  for worker in workers {
    let _ = worker.join();
  }
  ExitCode::SUCCESS
}

fn handle(config: &Config, mut request: tiny_http::Request) {
  let started = Instant::now();
  let method = request.method().clone();
  let path = request.url().split('?').next().unwrap_or("").to_string();
  let (status, body) = match (&method, path.as_str()) {
    (tiny_http::Method::Post, "/solve") => solve(config, &mut request),
    (_, "/solve") => (405, json!({ "error": "POST a JSON body to /solve" })),
    _ => (404, json!({ "error": "not found: POST /solve" })),
  };
  let summary = match body.get("error").and_then(Value::as_str) {
    Some(error) => error.to_string(),
    None => format!("{} {}", body.get("method").and_then(Value::as_str).unwrap_or(""), body.get("url").and_then(Value::as_str).unwrap_or("")),
  };
  eprintln!("{method} {path} {status} in {:.0} ms, {summary}", started.elapsed().as_secs_f64() * 1000.0);
  let header = tiny_http::Header::from_bytes("content-type", "application/json").expect("header");
  let _ = request.respond(tiny_http::Response::from_string(body.to_string()).with_status_code(status).with_header(header));
}

fn solve(config: &Config, request: &mut tiny_http::Request) -> (u16, Value) {
  let mut text = String::new();
  if request.as_reader().take(MAX_BODY + 1).read_to_string(&mut text).is_err() {
    return (400, json!({ "error": "body is not UTF-8" }));
  }
  if text.len() as u64 > MAX_BODY {
    return (413, json!({ "error": format!("body is over {} MB", MAX_BODY >> 20) }));
  }
  let job: SolveRequest = match serde_json::from_str(&text) {
    Ok(job) => job,
    Err(error) => return (400, json!({ "error": format!("body is not a solve request: {error}") })),
  };
  let url = match job.url.or_else(|| job.html.as_deref().and_then(research_cf::challenge_url)) {
    Some(url) => url,
    None if job.html.is_some() => return (400, json!({ "error": "the page's address could not be read from it, pass \"url\"" })),
    None => return (400, json!({ "error": "pass \"html\", the challenge page your client was served, or a \"url\" to fetch" })),
  };
  let wait = match job.wait.map(Duration::try_from_secs_f64) {
    None => config.wait,
    Some(Ok(wait)) if wait <= MAX_WAIT => Some(wait),
    Some(_) => return (400, json!({ "error": format!("\"wait\" must be seconds, at most {}", MAX_WAIT.as_secs()) })),
  };
  let mut options = Options::new(url).with_held_navigation().with_seed(job.seed.unwrap_or_else(random_seed));
  if let Some(html) = job.html {
    options = options.with_page(html);
  }
  if let Some(cookies) = &job.cookies {
    options = options.with_cookie_header(cookies);
  }
  if let Some(proxy) = job.proxy.or_else(|| config.proxy.clone()) {
    options = options.with_proxy(proxy);
  }
  if let Some(wait) = wait {
    options = options.with_wait(wait);
  }
  if let Some(machine) = &config.machine {
    options = options.with_machine(machine);
  }
  if config.synthetic {
    options = options.with_synthetic_identity();
  }
  match research_cf::solve(&options) {
    Ok(outcome) => match &outcome.navigation {
      Some(navigation) => (200, answer(navigation)),
      None => (502, json!({ "error": format!("no request to send, {}", outcome.verdict) })),
    },
    Err(error) => (failure_status(&error), json!({ "error": error.to_string() })),
  }
}

/// The request to send, and nothing else: its headers carry the clearance cookie and the user
/// agent the solve used, so they are sent as they come back, in order.
fn answer(navigation: &Navigation) -> Value {
  json!({
    "method": navigation.method,
    "url": navigation.url,
    "headers": navigation.headers,
    "body": navigation.body.as_ref().map(|body| String::from_utf8_lossy(body).into_owned()),
  })
}

fn failure_status(error: &Error) -> u16 {
  match error {
    Error::Target(_) | Error::Country(_) | Error::Proxy(_) | Error::Page(_) => 400,
    Error::Machine(_) => 500,
    _ => 502,
  }
}

fn random_seed() -> u64 {
  getrandom::u64().unwrap_or_else(|_| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|since| since.as_nanos() as u64).unwrap_or(1))
}

fn parse(arguments: &[String]) -> Result<Config, String> {
  let cores = std::thread::available_parallelism().map(|count| count.get()).unwrap_or(4);
  let mut config = Config { listen: DEFAULT_LISTEN.into(), concurrency: cores, proxy: None, wait: None, machine: None, synthetic: false };
  let mut index = 0;
  while index < arguments.len() {
    let argument = arguments[index].as_str();
    match argument {
      "--listen" | "--concurrency" | "--proxy" | "--wait" | "--machine" => {
        let value = arguments.get(index + 1).cloned().ok_or_else(|| format!("{argument} needs a value"))?;
        match argument {
          "--listen" => config.listen = value,
          "--concurrency" => config.concurrency = value.parse().ok().filter(|count| *count > 0).ok_or("--concurrency needs a positive number")?,
          "--proxy" => config.proxy = Some(value),
          "--wait" => config.wait = Some(value.parse().ok().and_then(|seconds| Duration::try_from_secs_f64(seconds).ok()).ok_or("--wait needs seconds")?),
          _ => config.machine = Some(value),
        }
        index += 2;
      }
      "--tunnel" => {
        config.proxy = Some(DEFAULT_TUNNEL.into());
        index += 1;
      }
      "--synthetic" => {
        config.synthetic = true;
        index += 1;
      }
      "--help" | "-h" => return Err("help".into()),
      _ => return Err(format!("unexpected argument {argument}")),
    }
  }
  Ok(config)
}
