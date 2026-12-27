use crate::http::Transport;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_TUNNEL: &str = "socks5h://127.0.0.1:1080";
pub const DEFAULT_WAIT: Duration = Duration::from_secs(20);
pub const DEFAULT_ROUNDS: usize = 3;

#[derive(Clone)]
pub struct Options {
  pub url: String,
  pub wait: Duration,
  pub machine: Option<PathBuf>,
  pub proxy: Option<String>,
  pub v8_flags: Option<String>,
  pub seed: Option<u64>,
  pub country: Option<String>,
  pub detect_country: bool,
  pub synthetic: bool,
  pub allow_gpu_swap: bool,
  pub transport: Option<Arc<dyn Transport>>,
  pub max_rounds: usize,
  pub request_timeout: Option<Duration>,
  pub document_wait: Option<Duration>,
  pub traffic: Option<Arc<Traffic>>,
  pub cancel: Option<Arc<AtomicBool>>,
  pub page: Option<String>,
  pub hold_navigation: bool,
  pub cookies: Vec<(String, String)>,
}

impl fmt::Debug for Options {
  fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    out.debug_struct("Options")
      .field("url", &self.url)
      .field("wait", &self.wait)
      .field("machine", &self.machine)
      .field("proxy", &self.proxy)
      .field("v8_flags", &self.v8_flags)
      .field("seed", &self.seed)
      .field("country", &self.country)
      .field("detect_country", &self.detect_country)
      .field("synthetic", &self.synthetic)
      .field("allow_gpu_swap", &self.allow_gpu_swap)
      .field("max_rounds", &self.max_rounds)
      .field("request_timeout", &self.request_timeout)
      .field("document_wait", &self.document_wait)
      .field("traffic", &self.traffic.is_some())
      .field("cancel", &self.cancel.is_some())
      .field("transport", &self.transport.is_some())
      .field("page", &self.page.as_ref().map(String::len))
      .field("hold_navigation", &self.hold_navigation)
      .field("cookies", &self.cookies.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>())
      .finish()
  }
}

impl Options {
  pub fn new(url: impl Into<String>) -> Self {
    Options { url: url.into(), wait: DEFAULT_WAIT, machine: None, proxy: None, v8_flags: None, seed: None, country: None, detect_country: false, synthetic: false, allow_gpu_swap: false, transport: None, max_rounds: DEFAULT_ROUNDS, request_timeout: None, document_wait: None, traffic: None, cancel: None, page: None, hold_navigation: false, cookies: Vec::new() }
  }

  /// Cookies the challenged client already holds for the target host, `__cf_bm` above all. The
  /// challenge token in the page was minted for the session that cookie names, so a solve that
  /// starts without it presents a different session and strict challenges fail it.
  pub fn with_cookies(mut self, cookies: Vec<(String, String)>) -> Self {
    self.cookies = cookies;
    self
  }

  /// The cookies from a `Cookie` header, `name=value` pairs separated by `;`.
  pub fn with_cookie_header(self, header: &str) -> Self {
    let cookies = header
      .split(';')
      .filter_map(|pair| pair.split_once('='))
      .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
      .filter(|(name, _)| !name.is_empty())
      .collect();
    self.with_cookies(cookies)
  }

  /// Solves this challenge page instead of fetching `url` first: the HTML a client was served at
  /// `url`. Its tokens were issued to that client's address, so solve through the same exit.
  pub fn with_page(mut self, html: impl Into<String>) -> Self {
    self.page = Some(html.into());
    self
  }

  /// Stops when the solved challenge leaves its page (form submission or script navigation) and
  /// returns that request unsent as `Outcome::navigation`, instead of sending and following it.
  pub fn with_held_navigation(mut self) -> Self {
    self.hold_navigation = true;
    self
  }

  pub fn with_wait(mut self, wait: Duration) -> Self {
    self.wait = wait;
    self
  }

  pub fn with_machine(mut self, directory: impl AsRef<Path>) -> Self {
    self.machine = Some(directory.as_ref().to_path_buf());
    self
  }

  pub fn with_proxy(mut self, proxy: impl Into<String>) -> Self {
    self.proxy = Some(proxy.into());
    self
  }

  pub fn with_tunnel(self) -> Self {
    self.with_proxy(DEFAULT_TUNNEL)
  }

  pub fn with_v8_flags(mut self, flags: impl Into<String>) -> Self {
    self.v8_flags = Some(flags.into());
    self
  }

  pub fn with_seed(mut self, seed: u64) -> Self {
    self.seed = Some(seed);
    self
  }

  pub fn with_country(mut self, country: impl Into<String>) -> Self {
    self.country = Some(country.into());
    self
  }

  pub fn with_detected_country(mut self) -> Self {
    self.detect_country = true;
    self
  }

  pub fn with_synthetic_identity(mut self) -> Self {
    self.synthetic = true;
    self
  }

  pub fn with_max_rounds(mut self, rounds: usize) -> Self {
    self.max_rounds = rounds.max(1);
    self
  }

  /// Any one live request that takes longer than this stops the whole solve: a slow exit fails
  /// fast instead of using the full wait.
  pub fn with_request_timeout(mut self, limit: Duration) -> Self {
    self.request_timeout = Some(limit);
    self
  }

  /// How long the first page request may take before the solve gives up on the exit.
  pub fn with_document_wait(mut self, wait: Duration) -> Self {
    self.document_wait = Some(wait);
    self
  }

  /// Adds this solve's estimated wire bytes to a counter shared across solves.
  pub fn with_traffic(mut self, traffic: Arc<Traffic>) -> Self {
    self.traffic = Some(traffic);
    self
  }

  /// Setting the flag stops the solve at its next checkpoint with `Error::Cancelled`.
  pub fn with_cancel(mut self, flag: Arc<AtomicBool>) -> Self {
    self.cancel = Some(flag);
    self
  }

  pub fn with_transport(mut self, transport: Arc<dyn Transport>) -> Self {
    self.transport = Some(transport);
    self
  }

  pub fn with_unsafe_gpu(mut self) -> Self {
    self.synthetic = true;
    self.allow_gpu_swap = true;
    self
  }
}

/// Estimated wire bytes, both directions. Bodies are counted as received (compressed); headers,
/// framing and TLS handshakes are added as fixed estimates.
#[derive(Debug, Default)]
pub struct Traffic {
  up: AtomicU64,
  down: AtomicU64,
}

impl Traffic {
  pub fn add(&self, up: u64, down: u64) {
    self.up.fetch_add(up, Ordering::Relaxed);
    self.down.fetch_add(down, Ordering::Relaxed);
  }

  pub fn up(&self) -> u64 {
    self.up.load(Ordering::Relaxed)
  }

  pub fn down(&self) -> u64 {
    self.down.load(Ordering::Relaxed)
  }

  pub fn total(&self) -> u64 {
    self.up() + self.down()
  }
}
