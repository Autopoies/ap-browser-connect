//! Site-adapter system: load YAML adapters from ~/.ap-browser/sites/, expand templates,
//! dispatch as batch RPC. Pipe composition via NDJSON.

pub mod lint;

use anyhow::{anyhow, bail, Context, Result};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// ── Reserved names that can never be site folders ─────────────────────────
/// Global flags `parse_args` consumes before adapter args are matched. An
/// adapter arg with one of these names can never receive a value.
pub const RESERVED_ARG_NAMES: &[&str] = &[
    "format",
    "tab",
    "profile",
    "window",
    "map",
    "timeout",
    "wait",
    "wait-online",
    "raw",
    "json",
    "human",
    "read-stdin",
    "keep-tab",
    "no-keep-tab",
];

pub const RESERVED: &[&str] = &[
    "record",
    "bind",
    "unbind",
    "bindings",
    "reply",
    "ping",
    "info",
    "status",
    "profiles",
    "use",
    "current",
    "tabs",
    "goto",
    "text",
    "screenshot",
    "click",
    "fill",
    "back",
    "forward",
    "reload",
    "html",
    "press",
    "wait",
    "cdp",
    "eval",
    "batch",
    "sites",
    "dev",
    "update",
];

// ── YAML schemas ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize)]
pub struct SiteMeta {
    pub description: Option<String>,
    /// Canonical domain from site.yml (`domain:`). Adapter commands use it to
    /// decide whether the operated tab matches the site (auto-tab).
    pub domain: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Adapter {
    pub site: String,
    pub description: Option<String>,
    #[serde(default)]
    /// Declaration order is significant: positionals map onto required args
    /// in the order the adapter YAML lists them. A HashMap here made that
    /// order random per process (`replace <find> <with>` could swap).
    pub args: IndexMap<String, ArgDef>,
    pub input: Option<InputDef>,
    pub output: Option<OutputDef>,
    pub steps: Vec<HashMap<String, Value>>,
    /// Optional max seconds for the batch request. Overrides the default
    /// estimate (30s floor); the host caps hints at 3600.
    #[serde(default)]
    pub timeout: Option<u64>,
    #[serde(default)]
    pub long_running: Option<bool>,
    #[serde(default)]
    pub keep_tab: Option<bool>,
    #[serde(default)]
    pub wait_strategy: Option<HashMap<String, Value>>,
    #[serde(default)]
    pub hints: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ArgDef {
    #[serde(rename = "type")]
    pub arg_type: String,
    #[serde(default)]
    pub required: bool,
    pub default: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InputDef {
    pub field: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OutputDef {}

// ── Registry ───────────────────────────────────────────────────────────────

#[derive(Debug)]
pub struct Registry {
    pub sites: HashMap<String, SiteEntry>,
}

#[derive(Debug)]
pub struct SiteEntry {
    pub meta: Option<SiteMeta>,
    pub adapters: HashMap<String, Adapter>,
}

impl Registry {
    pub fn load() -> Self {
        Self::load_from_home(dirs::home_dir())
    }

    fn load_from_home(home: Option<PathBuf>) -> Self {
        let mut sites = HashMap::new();
        let Some(root) = home.map(|path| path.join(".ap-browser").join("sites")) else {
            return Registry { sites };
        };
        if root.is_dir() {
            for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
                if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                let site_name = entry.file_name().to_string_lossy().to_string();
                if RESERVED.contains(&site_name.as_str()) {
                    eprintln!(
                        "[warn] site folder '{}' is a reserved name, skipping",
                        site_name
                    );
                    continue;
                }
                let (meta, adapters) = load_site_dir(&entry.path(), &site_name);
                sites.insert(site_name, SiteEntry { meta, adapters });
            }
        }
        Registry { sites }
    }

    pub fn match_site(&self, name: &str) -> Option<&SiteEntry> {
        self.sites.get(name)
    }

    pub fn total_adapters(&self) -> usize {
        self.sites.values().map(|e| e.adapters.len()).sum()
    }

    pub fn recent_sites(&self, n: usize) -> Vec<(String, usize)> {
        let hist_path = dirs::home_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join(".ap-browser")
            .join("sites.history");
        let mut seen = std::collections::HashSet::new();
        let mut out: Vec<(String, usize)> = Vec::new();
        if let Ok(content) = std::fs::read_to_string(&hist_path) {
            for line in content.lines().rev() {
                let name = line.split_whitespace().last().unwrap_or("").trim();
                if name.is_empty() || seen.contains(name) || !self.sites.contains_key(name) {
                    continue;
                }
                seen.insert(name.to_string());
                let count = self.sites[name].adapters.len();
                out.push((name.to_string(), count));
                if out.len() >= n {
                    break;
                }
            }
        }
        out
    }

    pub fn record_use(&self, site: &str) {
        let dir = dirs::home_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join(".ap-browser");
        let _ = std::fs::create_dir_all(&dir);
        let hist_path = dir.join("sites.history");
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&hist_path)
        {
            use std::io::Write;
            let _ = writeln!(f, "{} {}", ts, site);
        }
    }

    pub fn search(&self, query: &str) -> Vec<(String, Vec<(String, String)>)> {
        let q = query.to_lowercase();
        let mut hits: Vec<(String, Vec<(String, String)>)> = Vec::new();
        let mut site_names: Vec<&String> = self.sites.keys().collect();
        site_names.sort();
        for site in site_names {
            let entry = &self.sites[site];
            let site_desc = entry
                .meta
                .as_ref()
                .and_then(|m| m.description.as_deref())
                .unwrap_or("");
            let site_matches =
                site.to_lowercase().contains(&q) || site_desc.to_lowercase().contains(&q);
            let mut cmd_hits: Vec<(String, String)> = Vec::new();
            let mut cmd_names: Vec<&String> = entry.adapters.keys().collect();
            cmd_names.sort();
            for cmd in cmd_names {
                let adapter = &entry.adapters[cmd];
                let desc = adapter.description.clone().unwrap_or_default();
                if site_matches
                    || cmd.to_lowercase().contains(&q)
                    || desc.to_lowercase().contains(&q)
                {
                    cmd_hits.push((cmd.clone(), desc));
                }
            }
            if site_matches || !cmd_hits.is_empty() {
                hits.push((site.clone(), cmd_hits));
            }
        }
        hits
    }
}

fn load_site_dir(dir: &Path, site_name: &str) -> (Option<SiteMeta>, HashMap<String, Adapter>) {
    // Load site.yml
    let meta = ["site.yml", "site.yaml"].iter().find_map(|f| {
        let p = dir.join(f);
        std::fs::read_to_string(&p)
            .ok()
            .and_then(|s| match serde_yaml::from_str::<SiteMeta>(&s) {
                Ok(m) => Some(m),
                Err(e) => {
                    eprintln!("[warn] parse {}: {}", p.display(), e);
                    None
                }
            })
    });
    // Load adapters
    let mut adapters = HashMap::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            if fname.starts_with("site.") {
                continue;
            }
            let stem = match fname
                .strip_suffix(".yaml")
                .or_else(|| fname.strip_suffix(".yml"))
            {
                Some(s) => s.to_string(),
                None => continue,
            };
            let path = entry.path();
            let src = match std::fs::read_to_string(&path) {
                Ok(s) => s,
                Err(_) => continue,
            };
            match serde_yaml::from_str::<Adapter>(&src) {
                Ok(mut a) => {
                    if let Err(e) = resolve_js_refs(&mut a, dir) {
                        eprintln!("[warn] {}: {}", path.display(), e);
                    }
                    adapters.insert(stem, a);
                }
                Err(e) => eprintln!("[warn] parse {}: {}", path.display(), e),
            }
        }
    }
    let _ = site_name;
    (meta, adapters)
}

fn resolve_js_refs(adapter: &mut Adapter, site_dir: &Path) -> Result<()> {
    for step in &mut adapter.steps {
        resolve_js_refs_in_step(step, site_dir)?;
    }
    if let Some(ref mut ws) = adapter.wait_strategy {
        if let Some(val) = ws.get_mut("eval") {
            resolve_one_js_val(val, site_dir)?;
        }
        if let Some(val) = ws.get_mut("until_eval") {
            resolve_one_js_val(val, site_dir)?;
        }
    }
    Ok(())
}

fn resolve_js_refs_in_step(step: &mut HashMap<String, Value>, site_dir: &Path) -> Result<()> {
    if let Some(val) = step.get_mut("eval") {
        resolve_one_js_val(val, site_dir)?;
    }
    if let Some(wait_val) = step.get_mut("wait") {
        if let Some(obj) = wait_val.as_object_mut() {
            if let Some(val) = obj.get_mut("eval") {
                resolve_one_js_val(val, site_dir)?;
            }
            if let Some(val) = obj.get_mut("until_eval") {
                resolve_one_js_val(val, site_dir)?;
            }
        }
    }
    if let Some(foreach_val) = step.get_mut("foreach") {
        if let Some(obj) = foreach_val.as_object_mut() {
            if let Some(Value::Array(items)) = obj.get_mut("steps") {
                for item in items {
                    if let Some(map) = item.as_object_mut() {
                        // Nested foreach steps use serde_json maps; mirror the
                        // same resolution rules as top-level adapter steps.
                        for (method, val) in map.iter_mut() {
                            match method.as_str() {
                                "eval" => resolve_one_js_val(val, site_dir)?,
                                "wait" => {
                                    if let Some(wait_obj) = val.as_object_mut() {
                                        for key in ["eval", "until_eval"] {
                                            if let Some(v) = wait_obj.get_mut(key) {
                                                resolve_one_js_val(v, site_dir)?;
                                            }
                                        }
                                    }
                                }
                                "foreach" => resolve_js_refs_in_foreach_value(val, site_dir)?,
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn resolve_js_refs_in_foreach_value(val: &mut Value, site_dir: &Path) -> Result<()> {
    let Some(obj) = val.as_object_mut() else {
        return Ok(());
    };
    let Some(Value::Array(items)) = obj.get_mut("steps") else {
        return Ok(());
    };
    for item in items {
        let Some(map) = item.as_object_mut() else {
            continue;
        };
        for (method, step_val) in map.iter_mut() {
            match method.as_str() {
                "eval" => resolve_one_js_val(step_val, site_dir)?,
                "wait" => {
                    if let Some(wait_obj) = step_val.as_object_mut() {
                        for key in ["eval", "until_eval"] {
                            if let Some(v) = wait_obj.get_mut(key) {
                                resolve_one_js_val(v, site_dir)?;
                            }
                        }
                    }
                }
                "foreach" => resolve_js_refs_in_foreach_value(step_val, site_dir)?,
                _ => {}
            }
        }
    }
    Ok(())
}

fn resolve_one_js_val(val: &mut Value, site_dir: &Path) -> Result<()> {
    if let Some(s) = val.as_str() {
        if s.ends_with(".js") && !s.contains('\n') && s.len() < 200 {
            let p = site_dir.join(s);
            let content = std::fs::read_to_string(&p)
                .with_context(|| format!("eval references .js file not found: {}", p.display()))?;
            *val = Value::String(content);
        }
    }
    Ok(())
}

// ── Dispatch: the main entry point for `ap-browser <site> <cmd> [args]` ────

pub fn dispatch_site(
    registry: &Registry,
    site: &str,
    cmd: &str,
    raw_args: &[String],
) -> Result<()> {
    let entry = registry
        .match_site(site)
        .ok_or_else(|| {
            anyhow!(
                "unknown site: {} (see `ap-browser sites list`; if adapters failed to install: `ap-browser update adapters`)",
                site
            )
        })?;
    // `ap-browser <site> --help` (command-level discovery) lists the site's
    // commands instead of erroring "unknown command: <site> --help".
    if cmd == "--help" || cmd == "-h" {
        let mut cmds: Vec<&str> = entry.adapters.keys().map(String::as_str).collect();
        cmds.sort();
        let desc = entry
            .meta
            .as_ref()
            .and_then(|m| m.description.as_deref())
            .unwrap_or("");
        println!("ap-browser {site} — {desc}");
        println!("commands:");
        for c in cmds {
            println!("  {site} {c}");
        }
        println!("\nRun `ap-browser {site} <cmd> --help` for args and defaults.");
        return Ok(());
    }
    let adapter = entry
        .adapters
        .get(cmd)
        .ok_or_else(|| {
            anyhow!(
                "unknown command: {} {} (a command YAML may have failed to parse — `ap-browser doctor`; or update adapters: `ap-browser update adapters`)",
                site,
                cmd
            )
        })?;

    // `ap-browser <site> <cmd> --help` prints the adapter's usage instead of
    // trying to parse --help as an arg (parse_args has no clap help). This is
    // the agent's one-hop arg discovery path: sites search -> --help -> run.
    if raw_args.iter().any(|a| a == "--help" || a == "-h") {
        print_adapter_usage(site, cmd, adapter);
        return Ok(());
    }

    registry.record_use(site);

    // Parse CLI args
    let parsed = parse_args(adapter, raw_args)?;
    let json_mode = crate::output::json_requested() || raw_args.iter().any(|a| a == "--json");
    let human = !json_mode && raw_args.iter().any(|a| a == "--human");
    let format_ndjson = raw_args
        .windows(2)
        .any(|w| w[0] == "--format" && w[1] == "ndjson");
    // Canonical envelope is the machine default; NDJSON streaming is explicit
    // (`--format ndjson`) and never auto-enabled just because stdout is piped.
    let want_ndjson = format_ndjson && !json_mode;
    let read_stdin = raw_args.iter().any(|a| a == "--read-stdin");
    let tab_override = extract_flag(raw_args, "--tab").and_then(|s| s.parse::<i64>().ok());
    let profile_override =
        extract_flag(raw_args, "profile").or_else(|| extract_flag(raw_args, "--profile"));
    // Agent --timeout beats the adapter's own `timeout`, which beats the
    // step estimate. Positive only; garbage falls back silently.
    let timeout_override = extract_flag(raw_args, "--timeout")
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&t| t > 0);
    // --wait-online beats the env var; both cap at 600s inside resolve.
    // Leaving both unset preserves None so transient probe errors still trigger
    // the short recovery retry without blocking on genuine offline states.
    let wait_online = extract_flag(raw_args, "--wait-online")
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(crate::socket_client::wait_online_policy_from_env);
    let filter_registry = crate::filters::Registry::load();
    // Adapter auto-tab: when the adapter declares a canonical site domain and
    // no explicit --tab was given, the extension opens a silent tab on that
    // domain when the operated tab is unscriptable (chrome://) or on another
    // host. "Adapter reads the current page" stays intact for same-host tabs.
    let auto_tab_domain = tab_override.map(|_| None).unwrap_or_else(|| {
        registry
            .sites
            .get(site)
            .and_then(|s| s.meta.as_ref())
            .and_then(|m| m.domain.clone())
    });

    let keep_tab = if raw_args.iter().any(|a| a == "--keep-tab") {
        Some(true)
    } else if raw_args.iter().any(|a| a == "--no-keep-tab") {
        Some(false)
    } else {
        adapter.keep_tab
    };

    let want_wait = raw_args.iter().any(|a| a == "--wait");

    if read_stdin && adapter.input.is_none() {
        bail!(
            "adapter '{}::{}' has no `input` declaration; cannot receive piped input",
            site,
            cmd
        );
    }

    if read_stdin {
        let lines = pipe::read_stdin_ndjson();
        let input_field = adapter.input.as_ref().and_then(|i| i.field.as_deref());
        for (i, line_data) in lines.iter().enumerate() {
            let mut iter_args = parsed.clone();
            match input_field {
                Some(f) => {
                    if let Some(v) = line_data.get(f) {
                        iter_args.insert(f.to_string(), v.clone());
                    } else {
                        eprintln!("[warn] stdin line {}: no field '{}', skipped", i + 1, f);
                        continue;
                    }
                }
                None => {
                    iter_args.insert("_input".into(), line_data.clone());
                }
            }
            let mut resp = send_adapter_batch(AdapterBatchRequest {
                adapter,
                args: &iter_args,
                tab: tab_override,
                profile: profile_override.as_deref(),
                filter_registry: &filter_registry,
                timeout_override,
                auto_tab_domain: auto_tab_domain.as_deref(),
                keep_tab,
                want_wait,
                wait_online,
            })?;
            if resp
                .get("data")
                .and_then(|d| d.get("completed"))
                .and_then(Value::as_bool)
                == Some(false)
            {
                if let Some(meta) = resp.get_mut("meta").and_then(Value::as_object_mut) {
                    meta.insert(
                        "hint".into(),
                        json!(resolve_adapter_hint(adapter, site, "in_flight")),
                    );
                }
            } else if adapter.long_running == Some(true) && !want_wait {
                if let Some(meta) = resp.get_mut("meta").and_then(Value::as_object_mut) {
                    meta.insert(
                        "hint".into(),
                        json!(resolve_adapter_hint(adapter, site, "long_running")),
                    );
                }
            }
            print_response(resp, want_ndjson, human);
        }
        Ok(())
    } else {
        let mut resp = send_adapter_batch(AdapterBatchRequest {
            adapter,
            args: &parsed,
            tab: tab_override,
            profile: profile_override.as_deref(),
            filter_registry: &filter_registry,
            timeout_override,
            auto_tab_domain: auto_tab_domain.as_deref(),
            keep_tab,
            want_wait,
            wait_online,
        })?;
        if resp
            .get("data")
            .and_then(|d| d.get("completed"))
            .and_then(Value::as_bool)
            == Some(false)
        {
            if let Some(meta) = resp.get_mut("meta").and_then(Value::as_object_mut) {
                meta.insert(
                    "hint".into(),
                    json!(resolve_adapter_hint(adapter, site, "in_flight")),
                );
            }
        } else if adapter.long_running == Some(true) && !want_wait {
            if let Some(meta) = resp.get_mut("meta").and_then(Value::as_object_mut) {
                meta.insert(
                    "hint".into(),
                    json!(resolve_adapter_hint(adapter, site, "long_running")),
                );
            }
        }
        print_response(resp, want_ndjson, human);
        Ok(())
    }
}

/// Agent --timeout also bounds the inner wait loop: the host caps the whole
/// request at override+5s, and a wait step with a larger timeout_ms would be
/// killed there with an opaque TIMEOUT error (observed: `wait --timeout 60`
/// dying at 65s mid-generation). Clamp the loop (2s head room) so it returns
/// its own graceful deadline_reached + current_status before the host cap.
fn clamp_wait_timeouts(steps: Vec<Value>, timeout_override: Option<u64>) -> Vec<Value> {
    let Some(t) = timeout_override else {
        return steps;
    };
    let cap_ms = t.saturating_sub(2).max(1) * 1000;
    steps
        .into_iter()
        .map(|mut s| {
            if s.get("method").and_then(Value::as_str) == Some("wait") {
                let over_cap = s
                    .get("params")
                    .and_then(|p| p.get("timeout_ms"))
                    .and_then(Value::as_u64)
                    .map(|ms| ms > cap_ms)
                    .unwrap_or(false);
                if over_cap {
                    s["params"]["timeout_ms"] = json!(cap_ms);
                }
            }
            s
        })
        .collect()
}

// Host-side cap for _timeout_hint_secs (host/src/main.rs MAX_RESPONSE_TIMEOUT_SECS).
const MAX_ADAPTER_TIMEOUT_SECS: u64 = 3_600;

fn estimate_batch_timeout(steps: &[Value]) -> std::time::Duration {
    let mut secs: u64 = 10;
    for step in steps {
        let method = step.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = step.get("params").unwrap_or(&Value::Null);
        match method {
            "goto" => secs += 10,
            "wait" => {
                secs += params
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5000)
                    / 1000
                    + 1
            }
            "scroll" => {
                let count = params.get("count").and_then(|v| v.as_u64()).unwrap_or(1);
                let pause = params
                    .get("pause_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1000);
                secs += count * (pause / 1000 + 1);
            }
            "eval" => secs += 5,
            _ => secs += 3,
        }
    }
    std::time::Duration::from_secs(secs.max(30))
}

struct AdapterBatchRequest<'a> {
    adapter: &'a Adapter,
    args: &'a HashMap<String, Value>,
    tab: Option<i64>,
    profile: Option<&'a str>,
    filter_registry: &'a crate::filters::Registry,
    timeout_override: Option<u64>,
    auto_tab_domain: Option<&'a str>,
    keep_tab: Option<bool>,
    want_wait: bool,
    wait_online: Option<u64>,
}

fn send_adapter_batch(req: AdapterBatchRequest<'_>) -> Result<Value> {
    let mut raw_steps = req.adapter.steps.clone();
    if req.want_wait {
        if let Some(ref ws) = req.adapter.wait_strategy {
            let mut wait_step = HashMap::new();
            let mut map = serde_json::Map::new();
            for (k, v) in ws {
                map.insert(k.clone(), v.clone());
            }
            wait_step.insert("wait".to_string(), Value::Object(map));
            raw_steps.push(wait_step);
        }
    }
    let steps = expand_steps(&raw_steps, req.args)?;
    let steps = clamp_wait_timeouts(steps, req.timeout_override);
    // Precedence: agent --timeout > adapter `timeout` > step estimate (30s floor).
    let timeout = req
        .timeout_override
        .map(|t| std::time::Duration::from_secs(t.saturating_add(5).min(MAX_ADAPTER_TIMEOUT_SECS)))
        .or_else(|| {
            req.adapter
                .timeout
                .map(|t| std::time::Duration::from_secs(t.min(MAX_ADAPTER_TIMEOUT_SECS)))
        })
        .unwrap_or_else(|| estimate_batch_timeout(&steps));
    let timeout_secs = timeout.as_secs();
    let mut params =
        json!({"steps": steps, "stop_on_error": true, "_timeout_hint_secs": timeout_secs});
    if let Some(t) = req.tab {
        params["tab_id"] = json!(t);
    }
    if let Some(d) = req.auto_tab_domain {
        let mut auto_tab = json!({ "domain": d });
        if let Some(k) = req.keep_tab {
            auto_tab["keep_tab"] = json!(k);
        }
        params["_auto_tab"] = auto_tab;
    }
    req.filter_registry.attach_to(&mut params);
    let socket =
        match crate::socket_client::resolve_socket_with_policy(req.profile, req.wait_online) {
            Ok(s) => s,
            Err(e) => crate::emit_transport_error("OFFLINE", e),
        };
    let request = json!({"jsonrpc":"2.0","method":"batch","params":params});
    let bytes = crate::cli_frame::encode(&request)?;
    let mut stream = match crate::socket_client::dial_with_retry(
        &socket,
        3,
        std::time::Duration::from_millis(200),
    ) {
        Ok(s) => s,
        Err(e) => crate::emit_transport_error("OFFLINE", e),
    };
    use std::io::Write;
    if let Err(e) = stream.write_all(&bytes).and_then(|_| stream.flush()) {
        crate::emit_transport_error("OFFLINE", anyhow!("write to instance socket failed: {e}"));
    }
    let envelope = match crate::cli_frame::read_response(&mut stream, timeout) {
        Ok(r) => r,
        Err(e) => {
            crate::emit_transport_error("OFFLINE", anyhow!("read from instance socket failed: {e}"))
        }
    };
    let resp = crate::cli_frame::response(envelope);
    Ok(extract_adapter_output(resp))
}

fn extract_adapter_output(resp: Value) -> Value {
    let results = resp
        .get("data")
        .and_then(|d| d.get("results"))
        .and_then(|r| r.as_array());
    if let Some(results) = results {
        if let Some(last) = results.last() {
            if last.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                if let Some(eval_result) = last.get("data").and_then(|d| d.get("result")) {
                    return preserve_response_meta(&resp, json!({"ok": true, "data": eval_result}));
                }
                if let Some(step_data) = last.get("data") {
                    return preserve_response_meta(&resp, json!({"ok": true, "data": step_data}));
                }
            } else {
                return preserve_response_meta(
                    &resp,
                    json!({"ok": false, "error": last.get("error").cloned().unwrap_or(json!({}))}),
                );
            }
        }
    }
    resp
}

fn preserve_response_meta(source: &Value, mut output: Value) -> Value {
    if let (Some(meta), Some(object)) = (source.get("meta"), output.as_object_mut()) {
        object.insert("meta".into(), meta.clone());
    }
    output
}

// ── Template expansion ─────────────────────────────────────────────────────

fn expand_steps(
    steps: &[HashMap<String, Value>],
    args: &HashMap<String, Value>,
) -> Result<Vec<Value>> {
    expand_steps_scoped(steps, args, &HashMap::new())
}

const EXPANDABLE_METHODS: &[&str] = &[
    "goto", "wait", "eval", "text", "click", "fill", "press", "scroll", "upload", "drag",
];

fn expand_steps_scoped(
    steps: &[HashMap<String, Value>],
    args: &HashMap<String, Value>,
    locals: &HashMap<String, Value>,
) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(steps.len());
    for step in steps {
        // Each step is {method: value} — exactly one key
        let (method, value) = step
            .iter()
            .next()
            .ok_or_else(|| anyhow!("step has no method"))?;
        if method == "foreach" {
            out.push(expand_foreach_step(value, args, locals)?);
            continue;
        }
        if !EXPANDABLE_METHODS.contains(&method.as_str()) {
            bail!(
                "unknown step method '{}'; allowed: {}, foreach",
                method,
                EXPANDABLE_METHODS.join(", ")
            );
        }
        let expanded = expand_value(value, method, args, locals)?;
        let step_obj = build_step_obj(method, &expanded)?;
        out.push(step_obj);
    }
    Ok(out)
}

/// Expand a control-flow `foreach` step into one extension-side step whose
/// items each carry their fully expanded sub-step list. Template scoping is
/// kept inside this module so adapters never know the runtime protocol.
fn expand_foreach_step(
    value: &Value,
    args: &HashMap<String, Value>,
    locals: &HashMap<String, Value>,
) -> Result<Value> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("foreach step needs an object: {{items, as?, when?, item_when?, stop_on_error?, steps}}"))?;
    let items = resolve_foreach_items(
        obj.get("items")
            .ok_or_else(|| anyhow!("foreach step needs items"))?,
        args,
        locals,
    )?;
    let var = match obj.get("as") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(_) => bail!("foreach.as must be a non-empty string"),
        None => "item".to_string(),
    };
    if var.contains('.')
        || var
            .chars()
            .any(|c| !(c.is_ascii_alphanumeric() || c == '_'))
    {
        bail!("foreach.as must be a simple identifier");
    }
    let nested = obj
        .get("steps")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("foreach.steps must be a non-empty array"))?;
    if nested.is_empty() {
        bail!("foreach.steps must be a non-empty array");
    }
    let nested_steps: Vec<HashMap<String, Value>> = nested
        .iter()
        .map(|v| {
            serde_json::from_value::<HashMap<String, Value>>(v.clone())
                .map_err(|e| anyhow!("foreach.steps entries must be step objects: {e}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let stop_on_error = obj
        .get("stop_on_error")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let item_when = obj.get("item_when").and_then(Value::as_str);
    let mut expanded_items = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let mut item_val = item.clone();
        if let Value::Object(map) = &mut item_val {
            map.insert("_index".into(), json!(idx));
        }
        let mut scope = locals.clone();
        scope.insert(var.clone(), item_val);
        let sub_steps = expand_steps_scoped(&nested_steps, args, &scope)?;
        let mut entry = serde_json::Map::new();
        if let Some(when) = item_when {
            entry.insert(
                "when".into(),
                Value::String(expand_template(when, args, &scope, false, true)?),
            );
        }
        entry.insert("steps".into(), Value::Array(sub_steps));
        expanded_items.push(Value::Object(entry));
    }
    let mut params = serde_json::Map::new();
    params.insert("items".into(), Value::Array(expanded_items));
    params.insert("stop_on_error".into(), json!(stop_on_error));
    if let Some(when) = obj.get("when").and_then(Value::as_str) {
        params.insert(
            "when".into(),
            Value::String(expand_template(when, args, locals, false, true)?),
        );
    }
    Ok(json!({"method": "foreach", "params": Value::Object(params)}))
}

fn resolve_foreach_items(
    value: &Value,
    args: &HashMap<String, Value>,
    locals: &HashMap<String, Value>,
) -> Result<Vec<Value>> {
    if let Value::Array(items) = value {
        return Ok(items.clone());
    }
    let Value::String(s) = value else {
        bail!("foreach.items must be a JSON array or a template resolving to one");
    };
    let trimmed = s.trim();
    let resolved = if trimmed.starts_with("{{")
        && trimmed.ends_with("}}")
        && !trimmed[2..trimmed.len() - 2].contains("{{")
    {
        resolve_template_expr(&trimmed[2..trimmed.len() - 2], args, locals)?
    } else {
        Value::String(expand_template(s, args, locals, false, false)?)
    };
    let parsed = match resolved {
        Value::Array(items) => return Ok(items),
        Value::String(text) => serde_json::from_str::<Value>(text.trim())
            .with_context(|| "foreach.items must resolve to a JSON array")?,
        other => other,
    };
    match parsed {
        Value::Array(items) => Ok(items),
        _ => bail!("foreach.items must resolve to a JSON array"),
    }
}

fn expand_value(
    value: &Value,
    method: &str,
    args: &HashMap<String, Value>,
    locals: &HashMap<String, Value>,
) -> Result<Value> {
    // URL templates encode values; eval templates escape JavaScript string fragments.
    let is_url_context = method == "goto";
    let is_js_context = method == "eval";
    match value {
        Value::String(s) => {
            let expanded = expand_template(s, args, locals, is_url_context, is_js_context)?;
            Ok(Value::String(expanded))
        }
        Value::Object(map) => {
            if method == "upload" || method == "drag" {
                return expand_nested_value(value, args, locals);
            }
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                let js_ctx =
                    is_js_context || (method == "wait" && (k == "eval" || k == "until_eval"));
                let ev = match v {
                    Value::String(s) => {
                        Value::String(expand_template(s, args, locals, is_url_context, js_ctx)?)
                    }
                    other => other.clone(),
                };
                out.insert(k.clone(), ev);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

// Recursive template expansion for upload/drag step objects and arrays (e.g.
// `files: ["{{args.file}}"]`, `to: {x: "{{args.x}}", y: 10}`).
fn expand_nested_value(
    value: &Value,
    args: &HashMap<String, Value>,
    locals: &HashMap<String, Value>,
) -> Result<Value> {
    match value {
        Value::String(s) => Ok(Value::String(expand_template(
            s, args, locals, false, false,
        )?)),
        Value::Array(items) => Ok(Value::Array(
            items
                .iter()
                .map(|item| expand_nested_value(item, args, locals))
                .collect::<Result<Vec<_>>>()?,
        )),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(k.clone(), expand_nested_value(v, args, locals)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

fn expand_template(
    s: &str,
    args: &HashMap<String, Value>,
    locals: &HashMap<String, Value>,
    url_context: bool,
    js_context: bool,
) -> Result<String> {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'{' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            // Find closing }}
            if let Some(end) = s[i + 2..].find("}}") {
                let expr = &s[i + 2..i + 2 + end];
                let val = resolve_template_expr(expr, args, locals)?;
                let replaced = if url_context {
                    match &val {
                        Value::String(s) => percent_encode(s),
                        other => percent_encode(&other.to_string()),
                    }
                } else if js_context {
                    match &val {
                        Value::String(s) => escape_js_string_fragment(s),
                        other => other.to_string(),
                    }
                } else {
                    match &val {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    }
                };
                out.push_str(&replaced);
                i = i + 2 + end + 2;
                continue;
            }
        }
        let ch = s[i..].chars().next().expect("i is before string end");
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok(out)
}

fn escape_js_string_fragment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '`' => out.push_str("\\`"),
            '$' if chars.peek() == Some(&'{') => out.push_str("\\$"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other => out.push(other),
        }
    }
    out
}

fn resolve_template_expr(
    expr: &str,
    args: &HashMap<String, Value>,
    locals: &HashMap<String, Value>,
) -> Result<Value> {
    let trimmed = expr.trim();
    if let Some(arith) = trimmed.strip_prefix("eval ") {
        return Ok(Value::String(eval_arith(arith, args)?.to_string()));
    }
    let parts: Vec<&str> = trimmed.split('.').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Ok(Value::String(String::new()));
    }
    let (mut cur, mut idx) = if parts[0] == "args" {
        let Some(key) = parts.get(1) else {
            return Ok(Value::String(String::new()));
        };
        match args.get(*key) {
            Some(v) => (v.clone(), 2),
            None => return Ok(Value::String(String::new())),
        }
    } else if let Some(v) = locals.get(parts[0]) {
        (v.clone(), 1)
    } else if let Some(v) = args.get(parts[0]) {
        (v.clone(), 1)
    } else {
        return Ok(Value::String(String::new()));
    };
    while idx < parts.len() {
        let Value::Object(map) = cur else {
            return Ok(Value::String(String::new()));
        };
        match map.get(parts[idx]) {
            Some(next) => cur = next.clone(),
            None => return Ok(Value::String(String::new())),
        }
        idx += 1;
    }
    Ok(cur)
}

fn eval_arith(expr: &str, args: &HashMap<String, Value>) -> Result<i64> {
    let tokens: Vec<&str> = expr.split_whitespace().collect();
    if tokens.is_empty() {
        bail!("eval expr empty");
    }
    let first = tokens[0].strip_prefix("args.").unwrap_or(tokens[0]);
    let mut acc = args
        .get(first)
        .and_then(|v| v.as_i64())
        .ok_or_else(|| anyhow!("eval: '{}' not an int arg", tokens[0]))?;
    let mut i = 1;
    while i + 1 < tokens.len() {
        let op = tokens[i];
        let rhs: i64 = tokens[i + 1]
            .parse()
            .with_context(|| format!("eval: '{}' not an int", tokens[i + 1]))?;
        acc = match op {
            "+" => acc + rhs,
            "-" => acc - rhs,
            "*" => acc * rhs,
            "/" => {
                if rhs == 0 {
                    bail!("eval: divide by zero")
                } else {
                    acc / rhs
                }
            }
            _ => bail!("eval: unknown op '{}'; allowed: + - * /", op),
        };
        i += 2;
    }
    if i != tokens.len() {
        bail!("eval expr malformed: tokens not in <arg> (<op> <int>)* form");
    }
    Ok(acc)
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{:02X}", b));
            }
        }
    }
    out
}

fn build_step_obj(method: &str, expanded: &Value) -> Result<Value> {
    // Map adapter step to batch step {method, params}
    match method {
        "goto" => {
            let url = expanded
                .as_str()
                .or_else(|| expanded.get("url").and_then(|v| v.as_str()))
                .ok_or_else(|| anyhow!("goto step needs a URL string or {{url: ...}}"))?;
            Ok(json!({"method": "goto", "params": {"url": url}}))
        }
        "wait" => {
            let mut p = serde_json::Map::new();
            if let Some(s) = expanded.as_str() {
                p.insert("selector".into(), json!(s));
                p.insert("timeout_ms".into(), json!(5000));
            } else if let Some(obj) = expanded.as_object() {
                for (k, v) in obj {
                    p.insert(k.clone(), v.clone());
                }
                if !p.contains_key("timeout_ms") {
                    p.insert("timeout_ms".into(), json!(5000));
                }
            } else {
                bail!("wait step must be a selector string or an object");
            }
            Ok(json!({"method": "wait", "params": Value::Object(p)}))
        }
        "select" => {
            let selector = expanded
                .as_str()
                .or_else(|| expanded.get("selector").and_then(|v| v.as_str()))
                .ok_or_else(|| anyhow!("select step needs a selector and option"))?;
            let option = expanded
                .get("option")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("select step needs an option"))?;
            Ok(json!({"method": "select", "params": {"selector": selector, "option": option}}))
        }
        "eval" => {
            let expr = expanded
                .as_str()
                .or_else(|| expanded.get("expression").and_then(|v| v.as_str()))
                .ok_or_else(|| anyhow!("eval step needs an expression"))?;
            Ok(json!({"method": "eval", "params": {"expression": expr}}))
        }
        "text" => {
            let selector = expanded
                .as_str()
                .or_else(|| expanded.get("selector").and_then(|v| v.as_str()))
                .unwrap_or("body");
            Ok(json!({"method": "text", "params": {"selector": selector}}))
        }
        "click" => {
            let selector = expanded
                .as_str()
                .or_else(|| expanded.get("selector").and_then(|v| v.as_str()))
                .ok_or_else(|| anyhow!("click step needs a selector"))?;
            Ok(json!({"method": "click", "params": {"selector": selector}}))
        }
        "fill" => {
            let selector = expanded
                .as_str()
                .or_else(|| expanded.get("selector").and_then(|v| v.as_str()))
                .ok_or_else(|| anyhow!("fill step needs a selector"))?;
            let value = expanded
                .get("value")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("fill step needs a value"))?;
            Ok(json!({"method": "fill", "params": {"selector": selector, "value": value}}))
        }
        "press" => {
            let keys = expanded
                .as_str()
                .or_else(|| expanded.get("keys").and_then(|v| v.as_str()))
                .ok_or_else(|| anyhow!("press step needs keys"))?;
            Ok(json!({"method": "press", "params": {"keys": keys}}))
        }
        "scroll" => {
            let coerce_int = |key: &str| -> Option<i64> {
                let v = expanded.get(key)?;
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            };
            let count = coerce_int("count").unwrap_or(1);
            let pause_ms = coerce_int("pause_ms").unwrap_or(800);
            let selector = expanded.get("selector").and_then(|v| v.as_str());
            let mut params = json!({"count": count, "pause_ms": pause_ms});
            if let Some(s) = selector {
                params["selector"] = json!(s);
            }
            Ok(json!({"method": "scroll", "params": params}))
        }
        "upload" => {
            let obj = expanded.as_object().ok_or_else(|| {
                anyhow!("upload step needs an object: {{selector, files, frame_selector?, trigger_selector?, timeout_ms?}}")
            })?;
            let selector = obj
                .get("selector")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("upload step needs a non-empty selector"))?;
            let raw_files: Vec<&str> = match obj.get("files") {
                Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim()],
                Some(Value::Array(items)) if !items.is_empty() => items
                    .iter()
                    .map(|v| v.as_str().map(str::trim))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| anyhow!("upload step files must be path strings"))?,
                _ => bail!("upload step needs files (a path string or an array of paths)"),
            };
            let mut files = Vec::with_capacity(raw_files.len());
            for raw in raw_files {
                if raw.is_empty() {
                    bail!("upload step contains an empty file path");
                }
                let canonical = std::fs::canonicalize(raw)
                    .with_context(|| format!("upload step: file not found: {raw}"))?;
                files.push(canonical.to_string_lossy().into_owned());
            }
            let mut params = serde_json::Map::new();
            params.insert("selector".into(), json!(selector));
            params.insert("files".into(), json!(files));
            for key in ["frame_selector", "trigger_selector"] {
                if let Some(s) = obj
                    .get(key)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    params.insert(key.into(), json!(s));
                }
            }
            if let Some(ms) = obj.get("timeout_ms").and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            }) {
                params.insert("timeout_ms".into(), json!(ms));
            }
            Ok(json!({"method": "upload", "params": Value::Object(params)}))
        }
        "drag" => {
            let obj = expanded.as_object().ok_or_else(|| {
                anyhow!("drag step needs an object: {{from, to, frame_selector?, steps?, duration_ms?, hold_ms?}}")
            })?;
            let coerce_number = |v: &Value| -> Option<f64> {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
            };
            let normalize_endpoint = |key: &str| -> Result<Value> {
                let raw = obj
                    .get(key)
                    .ok_or_else(|| anyhow!("drag step needs {key}"))?;
                match raw {
                    Value::String(s) if !s.trim().is_empty() => Ok(json!(s.trim())),
                    Value::Object(m) => {
                        if let (Some(x), Some(y)) = (m.get("x"), m.get("y")) {
                            let (Some(x), Some(y)) = (coerce_number(x), coerce_number(y)) else {
                                bail!("drag {key} x/y must be numbers");
                            };
                            Ok(json!({"x": x, "y": y}))
                        } else if let Some(s) = m
                            .get("selector")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            Ok(json!(s))
                        } else {
                            bail!("drag {key} object must be {{x, y}} or {{selector}}")
                        }
                    }
                    _ => bail!("drag {key} must be a CSS selector string or {{x, y}} object"),
                }
            };
            let mut params = serde_json::Map::new();
            params.insert("from".into(), normalize_endpoint("from")?);
            params.insert("to".into(), normalize_endpoint("to")?);
            if let Some(s) = obj
                .get("frame_selector")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                params.insert("frame_selector".into(), json!(s));
            }
            let coerce_int = |key: &str| -> Option<i64> {
                obj.get(key).and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                })
            };
            for key in ["steps", "duration_ms", "hold_ms"] {
                if let Some(v) = coerce_int(key) {
                    params.insert(key.into(), json!(v));
                }
            }
            Ok(json!({"method": "drag", "params": Value::Object(params)}))
        }
        _ => bail!("unknown method"),
    }
}

// ── CLI arg parsing for adapters ───────────────────────────────────────────

fn print_adapter_usage(site: &str, cmd: &str, adapter: &Adapter) {
    println!(
        "Usage: ap-browser {site} {cmd} {}",
        usage_placeholder(adapter)
    );
    if let Some(d) = &adapter.description {
        println!("  {d}");
    }
    if !adapter.args.is_empty() {
        println!();
        println!("Args:");
        let mut names: Vec<&String> = adapter.args.keys().collect();
        names.sort();
        for name in names {
            let def = &adapter.args[name];
            let req = if def.required { "required" } else { "optional" };
            match &def.default {
                Some(d) => println!("  --{name:<16} <{}>  {req} (default: {d})", def.arg_type),
                None => println!("  --{name:<16} <{}>  {req}", def.arg_type),
            }
        }
    }
    if let Some(input) = &adapter.input {
        if let Some(f) = &input.field {
            println!();
            println!("Input: reads `{f}` from piped JSON");
        }
    }
}

// Required args are positionals, optional args are --flags (parse_args contract).
fn usage_placeholder(adapter: &Adapter) -> String {
    let mut parts: Vec<String> = adapter
        .args
        .iter()
        .filter(|(_, d)| d.required)
        .map(|(k, _)| format!("<{k}>"))
        .collect();
    let mut opt: Vec<&String> = adapter
        .args
        .iter()
        .filter(|(_, d)| !d.required)
        .map(|(k, _)| k)
        .collect();
    opt.sort();
    for k in opt {
        parts.push(format!("--{k} <{}>", adapter.args[k].arg_type));
    }
    parts.join(" ")
}

fn parse_args(adapter: &Adapter, raw: &[String]) -> Result<HashMap<String, Value>> {
    let mut out = HashMap::new();
    // Set defaults
    for (name, def) in &adapter.args {
        if let Some(d) = &def.default {
            out.insert(name.clone(), d.clone());
        }
    }
    // Parse positional and --flag
    let mut positional: Vec<&String> = Vec::new();
    let mut skip = false;
    for (i, arg) in raw.iter().enumerate() {
        if skip {
            skip = false;
            continue;
        }
        // Skip our own global flags. --timeout/--wait are consumed by
        // dispatch_site but their value must not leak into positionals and
        // clobber the first required arg.
        let takes_value = arg == "--format"
            || arg == "--tab"
            || arg == "--profile"
            || arg == "--map"
            || arg == "--timeout"
            || arg == "--wait-online";
        if arg.starts_with("--format")
            || arg == "--read-stdin"
            || arg == "--human"
            || arg == "--raw"
            || arg == "--json"
            || arg == "--tab"
            || arg == "--profile"
            || arg == "--map"
            || arg == "--timeout"
            || arg == "--wait"
            || arg == "--wait-online"
        {
            if takes_value && i + 1 < raw.len() {
                skip = true;
            }
            continue;
        }
        if arg.starts_with("--") {
            let key = arg.trim_start_matches("--").to_string();
            if let Some(def) = adapter.args.get(&key) {
                let next = raw.get(i + 1);
                // A bool flag may stand alone (`--all`): only an explicit
                // true/false after it is its value. Without this, a bare flag
                // swallowed the next argument or was dropped at the end.
                let bare_bool = def.arg_type == "bool"
                    && !matches!(next.map(|v| v.as_str()), Some("true") | Some("false"));
                if bare_bool {
                    out.insert(key, Value::Bool(true));
                } else if let Some(val) = next {
                    out.insert(key, coerce_value(&def.arg_type, val)?);
                    skip = true;
                }
            }
        } else {
            positional.push(arg);
        }
    }
    // Assign positionals to required args in YAML declaration order
    let required_order: Vec<&String> = adapter
        .args
        .iter()
        .filter(|(_, d)| d.required)
        .map(|(k, _)| k)
        .collect();
    for (i, key) in required_order.iter().enumerate() {
        if let Some(val) = positional.get(i) {
            let def = &adapter.args[*key];
            out.insert((*key).clone(), coerce_value(&def.arg_type, val)?);
        }
    }
    // Check required args are present
    for (name, def) in &adapter.args {
        if def.required && !out.contains_key(name) {
            bail!(
                "missing required argument: {} (--{} <{}>)",
                name,
                name,
                def.arg_type
            );
        }
    }
    Ok(out)
}

fn coerce_value(ty: &str, s: &str) -> Result<Value> {
    match ty {
        "string" => Ok(Value::String(s.to_string())),
        "int" => Ok(json!(s
            .parse::<i64>()
            .with_context(|| format!("expected int, got '{}'", s))?)),
        "bool" => Ok(json!(matches!(
            s.to_lowercase().as_str(),
            "true" | "1" | "yes"
        ))),
        "json" => {
            let raw = if let Some(path) = s.strip_prefix('@') {
                std::fs::read_to_string(path)
                    .with_context(|| format!("could not read JSON arg file '{path}'"))?
            } else {
                s.to_string()
            };
            serde_json::from_str(&raw).with_context(|| format!("expected JSON value, got '{}'", s))
        }
        other => bail!("unknown arg type '{}'", other),
    }
}

// ── Output ─────────────────────────────────────────────────────────────────

/// Make chrome:// unscriptable errors actionable. The raw CDP message
/// ("Cannot access a chrome:// URL") doesn't say how to fix it; append a
/// pointer to the silent-tab workflow.
pub fn enhance_chrome_error(resp: &mut Value) {
    let Some(msg) = resp.pointer_mut("/error/message") else {
        return;
    };
    if let Some(s) = msg.as_str() {
        if s.to_lowercase().contains("chrome://") {
            *msg = json!(format!(
                "{} — the operated tab is a chrome:// page and cannot be scripted. Open a normal page first (e.g. `tabs new '<url>' --silent`) and target it with `--tab <id>`.",
                s
            ));
        }
    }
}

fn resolve_adapter_hint(adapter: &Adapter, site: &str, kind: &str) -> String {
    // 1. Check top-level adapter.hints
    if let Some(ref h) = adapter.hints {
        if let Some(custom) = h.get(kind) {
            return custom.clone();
        }
    }
    // 2. Check adapter.wait_strategy.hints
    if let Some(ref ws) = adapter.wait_strategy {
        if let Some(hints_val) = ws.get("hints") {
            if let Some(custom) = hints_val.get(kind).and_then(Value::as_str) {
                return custom.to_string();
            }
        }
    }
    // 3. Fallback defaults
    match kind {
        "in_flight" => format!(
            "Wait deadline reached while operation is still in-flight. You can continue waiting with 'ap-browser {} wait', check back later, or read partial response with 'ap-browser {} read'.",
            site, site
        ),
        "long_running" => format!(
            "This is a long-running operation. Pass --wait to wait until completion, or run 'ap-browser {} wait'.",
            site
        ),
        _ => format!("Operation on site '{}'.", site),
    }
}

fn print_response(mut resp: Value, ndjson: bool, human: bool) {
    enhance_chrome_error(&mut resp);
    super::tag_untrusted(&mut resp);
    if human {
        emit_security_metadata(&resp);
        super::print_human(&resp);
        return;
    }
    if ndjson {
        // Security diagnostics use stderr so adapter business records on stdout
        // keep the exact declared NDJSON shape.
        emit_security_metadata(&resp);
    }
    super::output::emit_machine(&resp, ndjson);
}

fn emit_security_metadata(resp: &Value) {
    if let Some(warning) = resp.get("_security_warning").and_then(Value::as_str) {
        eprintln!("[security] {warning}");
    }
    if let Some(warning) = resp
        .get("meta")
        .and_then(|m| m.get("warning"))
        .and_then(Value::as_str)
    {
        eprintln!("[warn] {warning}");
    }
    if let Some(candidates) = resp
        .get("meta")
        .and_then(|m| m.get("existing_candidates"))
        .and_then(Value::as_array)
    {
        for c in candidates {
            let tid = c.get("tab_id").and_then(Value::as_i64).unwrap_or(0);
            let title = c.get("title").and_then(Value::as_str).unwrap_or("Untitled");
            eprintln!("       - Tab {tid}: {title:?}");
        }
    }
    if let Some(filters) = resp.get("meta").and_then(|meta| meta.get("filters")) {
        eprintln!(
            "[filters] {}",
            serde_json::to_string(filters).unwrap_or_else(|_| "{}".into())
        );
    }
    if let Some(hint) = resp
        .get("meta")
        .and_then(|m| m.get("hint"))
        .and_then(Value::as_str)
    {
        eprintln!("[hint] {hint}");
    }
}

// ── Pipe module (inline — too small for its own file) ─────────────────────

mod pipe {
    use serde_json::Value;
    use std::io::Read;

    pub fn read_stdin_ndjson() -> Vec<Value> {
        let mut input = String::new();
        let _ = std::io::stdin().read_to_string(&mut input);
        let mut out = Vec::new();
        for (i, line) in input.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(v) => out.push(v),
                Err(_) => eprintln!("[warn] stdin line {}: invalid JSON, skipped", i + 1),
            }
        }
        out
    }
}

// ── Helpers ────────────────────────────────────────────────────────────────

fn extract_flag(args: &[String], flag: &str) -> Option<String> {
    let flag_with = if flag.starts_with("--") {
        flag.to_string()
    } else {
        format!("--{}", flag)
    };
    args.windows(2)
        .find(|w| w[0] == flag_with)
        .and_then(|w| w.get(1))
        .cloned()
}

// ── Helpers for live verify (used by lint module) ──────────────────────────

pub fn expand_steps_for_verify(
    steps: &[HashMap<String, Value>],
    args: &HashMap<String, Value>,
) -> Result<Vec<Value>> {
    expand_steps(steps, args)
}

pub fn send_single_step(step: &Value) -> Result<Value> {
    // Bound verify with the same estimate the real batch path uses; without a
    // hint the host falls back to its 30s default and cuts long waits short.
    let timeout = estimate_batch_timeout(std::slice::from_ref(step));
    let mut params = json!({
        "steps": [step],
        "stop_on_error": true,
        "_timeout_hint_secs": timeout.as_secs()
    });
    crate::filters::Registry::load().attach_to(&mut params);
    let socket = match crate::socket_client::resolve_socket_with_policy(
        None,
        crate::socket_client::wait_online_policy_from_env(),
    ) {
        Ok(s) => s,
        Err(e) => crate::emit_transport_error("OFFLINE", e),
    };
    let request = json!({"jsonrpc":"2.0","method":"batch","params":params});
    let bytes = crate::cli_frame::encode(&request)?;
    let mut stream = match crate::socket_client::dial_with_retry(
        &socket,
        3,
        std::time::Duration::from_millis(200),
    ) {
        Ok(s) => s,
        Err(e) => crate::emit_transport_error("OFFLINE", e),
    };
    use std::io::Write;
    if let Err(e) = stream.write_all(&bytes).and_then(|_| stream.flush()) {
        crate::emit_transport_error("OFFLINE", anyhow!("write to instance socket failed: {e}"));
    }
    let envelope = match crate::cli_frame::read_response(&mut stream, timeout) {
        Ok(r) => r,
        Err(e) => {
            crate::emit_transport_error("OFFLINE", anyhow!("read from instance socket failed: {e}"))
        }
    };
    let resp = crate::cli_frame::response(envelope);
    if let Some(results) = resp
        .get("data")
        .and_then(|d| d.get("results"))
        .and_then(|r| r.as_array())
    {
        if let Some(first) = results.first() {
            return Ok(first.clone());
        }
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_builtin_cannot_be_shadowed_by_an_adapter() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from(["ap-browser", "record", "status", "i:e:r"])
            .expect("record remains a built-in command");
        assert!(matches!(cli.command, crate::Cmd::Record(_)));
        assert!(RESERVED.contains(&"record"));
    }

    #[test]
    fn clamp_wait_timeouts_bounds_inner_loop_below_host_cap() {
        let steps = vec![
            json!({"method": "goto", "params": {"url": "https://x"}}),
            json!({"method": "wait", "params": {"eval": "status.js", "timeout_ms": 300000}}),
        ];
        let clamped = clamp_wait_timeouts(steps.clone(), Some(60));
        assert_eq!(clamped[1]["params"]["timeout_ms"], json!(58000));
        assert_eq!(clamped[0]["params"]["url"], json!("https://x"));
        // No override: adapter loop budget stays untouched.
        assert_eq!(
            clamp_wait_timeouts(steps, None)[1]["params"]["timeout_ms"],
            json!(300000)
        );
        // Short waits below the cap are untouched too.
        let small = vec![json!({"method": "wait", "params": {"timeout_ms": 5000}})];
        assert_eq!(
            clamp_wait_timeouts(small, Some(60))[0]["params"]["timeout_ms"],
            json!(5000)
        );
    }

    #[test]
    fn adapter_extraction_preserves_filter_metadata_and_business_shape() {
        let response = json!({
            "ok": true,
            "data": {
                "results": [{
                    "ok": true,
                    "data": {"result": [{"title": "Course", "score": 95}]},
                    "meta": {"filters": {"matched_policy_ids": ["coursera/content-integrity"]}}
                }]
            },
            "meta": {
                "filters": {
                    "matched_policy_ids": ["coursera/content-integrity"],
                    "removed_nodes": 0,
                    "redacted_blocks": 1,
                    "denied_interactions": 0
                }
            }
        });

        let mut extracted = extract_adapter_output(response);
        super::super::tag_untrusted(&mut extracted);

        assert_eq!(extracted["data"], json!([{"title": "Course", "score": 95}]));
        assert_eq!(
            extracted["meta"]["filters"]["matched_policy_ids"],
            json!(["coursera/content-integrity"])
        );
        assert_eq!(
            extracted["_security_warning"],
            super::super::INJECTION_WARNING
        );
        assert!(extracted["data"][0].get("_security_warning").is_none());
        assert!(extracted["data"][0].get("meta").is_none());
    }

    #[test]
    fn adapter_error_extraction_preserves_filter_metadata() {
        let response = json!({
            "ok": false,
            "data": {"results": [{
                "ok": false,
                "error": {"code": "FILTER_DENIED", "message": "denied"}
            }]},
            "meta": {"filters": {
                "matched_policy_ids": ["coursera/content-integrity"],
                "denied_interactions": 1
            }}
        });

        let extracted = extract_adapter_output(response);
        assert_eq!(extracted["error"]["code"], "FILTER_DENIED");
        assert_eq!(extracted["meta"]["filters"]["denied_interactions"], 1);
    }

    #[test]
    fn missing_home_loads_no_sites() {
        assert!(Registry::load_from_home(None).sites.is_empty());
    }

    #[test]
    fn eval_template_preserves_unicode_and_escapes_javascript_string_fragments() {
        let args = HashMap::from([(
            "value".to_string(),
            json!("'\"\\\n` ${x}\u{2028}\u{2029}中文"),
        )]);

        assert_eq!(
            expand_template(
                "前缀 '{{args.value}}' 后缀",
                &args,
                &HashMap::new(),
                false,
                true
            )
            .unwrap(),
            "前缀 '\\'\\\"\\\\\\n\\` \\${x}\\u2028\\u2029中文' 后缀"
        );
    }

    #[test]
    fn non_eval_template_keeps_plain_values() {
        let args = HashMap::from([("selector".to_string(), json!(r#"[title="中文"]"#))]);
        assert_eq!(
            expand_template("{{args.selector}}", &args, &HashMap::new(), false, false).unwrap(),
            r#"[title="中文"]"#
        );
    }

    #[test]
    fn numeric_template_substitution_keeps_javascript_expression_shape() {
        let args = HashMap::from([("limit".to_string(), json!(25))]);
        assert_eq!(
            expand_template(
                "items.slice(0, {{args.limit}})",
                &args,
                &HashMap::new(),
                false,
                true
            )
            .unwrap(),
            "items.slice(0, 25)"
        );
    }

    #[test]
    fn wait_step_expands_object_conditions() {
        let step = HashMap::from([(
            "wait".to_string(),
            json!({
                "eval": "status.js",
                "when": {"isGenerating": false},
                "timeout_ms": 300000,
                "interval_ms": 1000
            }),
        )]);
        let args = HashMap::new();
        let expanded = expand_steps(&[step], &args).unwrap();
        assert_eq!(
            expanded[0],
            json!({
                "method": "wait",
                "params": {
                    "eval": "status.js",
                    "when": {"isGenerating": false},
                    "timeout_ms": 300000,
                    "interval_ms": 1000
                }
            })
        );
    }

    #[test]
    fn wait_step_expands_gone_selector() {
        let step = HashMap::from([(
            "wait".to_string(),
            json!({
                "gone": ".loading-spinner",
                "timeout_ms": 60000
            }),
        )]);
        let args = HashMap::new();
        let expanded = expand_steps(&[step], &args).unwrap();
        assert_eq!(
            expanded[0],
            json!({
                "method": "wait",
                "params": {
                    "gone": ".loading-spinner",
                    "timeout_ms": 60000
                }
            })
        );
    }

    #[test]
    fn upload_step_expands_files_and_canonicalizes_paths() {
        let path =
            std::env::temp_dir().join(format!("apb-upload-test-{}.pptx", std::process::id()));
        std::fs::write(&path, b"fake-pptx").unwrap();
        let canonical = std::fs::canonicalize(&path)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let args = HashMap::from([(
            "file".to_string(),
            json!(path.to_string_lossy().into_owned()),
        )]);

        let step = HashMap::from([(
            "upload".to_string(),
            json!({
                "selector": "input[type=file]",
                "frame_selector": "iframe[src*='/picker/']",
                "trigger_selector": "#uploadButtonId",
                "files": ["{{args.file}}"],
                "timeout_ms": 4000
            }),
        )]);
        let expanded = expand_steps(&[step], &args).unwrap();
        assert_eq!(
            expanded[0],
            json!({
                "method": "upload",
                "params": {
                    "selector": "input[type=file]",
                    "files": [canonical],
                    "frame_selector": "iframe[src*='/picker/']",
                    "trigger_selector": "#uploadButtonId",
                    "timeout_ms": 4000
                }
            })
        );

        // Single string file form expands and normalizes identically.
        let single = HashMap::from([(
            "upload".to_string(),
            json!({"selector": "input", "files": "{{args.file}}"}),
        )]);
        let expanded = expand_steps(&[single], &args).unwrap();
        assert_eq!(expanded[0]["params"]["files"], json!([canonical]));

        let missing = HashMap::from([(
            "upload".to_string(),
            json!({"selector": "input", "files": "/definitely/missing/file.pptx"}),
        )]);
        let err = expand_steps(&[missing], &HashMap::new()).unwrap_err();
        assert!(
            err.to_string().contains("upload step: file not found"),
            "unexpected error: {err}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn drag_step_normalizes_endpoints_and_numeric_params() {
        let step = HashMap::from([(
            "drag".to_string(),
            json!({
                "from": "#from-node",
                "to": {"x": "{{args.x}}", "y": 220},
                "frame_selector": "iframe#canvas",
                "steps": 8,
                "duration_ms": "{{args.duration}}",
                "hold_ms": 40
            }),
        )]);
        let args = HashMap::from([
            ("x".to_string(), json!("120.5")),
            ("duration".to_string(), json!(450)),
        ]);
        let expanded = expand_steps(&[step], &args).unwrap();
        assert_eq!(
            expanded[0],
            json!({
                "method": "drag",
                "params": {
                    "from": "#from-node",
                    "to": {"x": 120.5, "y": 220.0},
                    "frame_selector": "iframe#canvas",
                    "steps": 8,
                    "duration_ms": 450,
                    "hold_ms": 40
                }
            })
        );
        let bad = HashMap::from([("drag".to_string(), json!({"from": "", "to": "#b"}))]);
        assert!(expand_steps(&[bad], &HashMap::new()).is_err());
    }

    fn test_adapter() -> Adapter {
        Adapter {
            site: "t".into(),
            description: None,
            args: IndexMap::from([
                (
                    "query".into(),
                    ArgDef {
                        arg_type: "string".into(),
                        required: true,
                        default: None,
                    },
                ),
                (
                    "limit".into(),
                    ArgDef {
                        arg_type: "int".into(),
                        required: false,
                        default: Some(json!(10)),
                    },
                ),
            ]),
            input: None,
            output: None,
            steps: vec![],
            timeout: None,
            long_running: None,
            keep_tab: None,
            wait_strategy: None,
            hints: None,
        }
    }

    #[test]
    fn global_flag_values_do_not_leak_into_positional_args() {
        // Regression: `--timeout 90` used to leak "90" into positionals and
        // clobber the first required arg (query became "90").
        let raw: Vec<String> = [
            "--query",
            "graph neural networks",
            "--limit",
            "3",
            "--tab",
            "123",
            "--profile",
            "p",
            "--timeout",
            "90",
            "--wait",
            "--format",
            "json",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let parsed = parse_args(&test_adapter(), &raw).unwrap();
        assert_eq!(parsed["query"], json!("graph neural networks"));
        assert_eq!(parsed["limit"], json!(3));
    }

    fn adapter_from_yaml(yaml: &str) -> Adapter {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn positionals_follow_yaml_declaration_order() {
        // Regression: args lived in a HashMap, so with two or more required
        // args the positional mapping changed between processes
        // (`replace <find> <with>` sometimes ran as `<with> <find>`). Names are
        // chosen so neither alphabetical nor reverse order passes by accident.
        let yaml = r#"
site: t
steps: [{eval: "1"}]
args:
  zeta: {type: string, required: true}
  flag: {type: bool, default: false}
  alpha: {type: string, required: true}
  mid: {type: int, required: true}
  opt: {type: string, default: ""}
  beta: {type: string, required: true}
"#;
        let raw: Vec<String> = ["z", "a", "7", "b"].iter().map(|s| s.to_string()).collect();
        // HashMap seeds differ per map instance, so repeated loads would have
        // exposed the old behaviour within one process.
        for _ in 0..64 {
            let adapter = adapter_from_yaml(yaml);
            let parsed = parse_args(&adapter, &raw).unwrap();
            assert_eq!(parsed["zeta"], json!("z"));
            assert_eq!(parsed["alpha"], json!("a"));
            assert_eq!(parsed["mid"], json!(7));
            assert_eq!(parsed["beta"], json!("b"));
            assert_eq!(
                usage_placeholder(&adapter),
                "<zeta> <alpha> <mid> <beta> --flag <bool> --opt <string>"
            );
        }
    }

    #[test]
    fn bare_bool_flags_do_not_swallow_the_next_argument() {
        let yaml = r#"
site: t
steps: [{eval: "1"}]
args:
  find: {type: string, required: true}
  all: {type: bool, default: false}
  mode: {type: string, default: suggest}
"#;
        let adapter = adapter_from_yaml(yaml);
        let parse = |raw: &[&str]| {
            let raw: Vec<String> = raw.iter().map(|s| s.to_string()).collect();
            parse_args(&adapter, &raw).unwrap()
        };
        let bare = parse(&["--all", "--mode", "edit", "needle"]);
        assert_eq!(bare["all"], json!(true));
        assert_eq!(bare["mode"], json!("edit"));
        assert_eq!(bare["find"], json!("needle"));
        assert_eq!(parse(&["needle", "--all"])["all"], json!(true));
        assert_eq!(parse(&["needle", "--all", "true"])["all"], json!(true));
        assert_eq!(parse(&["needle", "--all", "false"])["all"], json!(false));
        assert_eq!(parse(&["needle"])["all"], json!(false));
        // A positional after a bare flag stays positional.
        assert_eq!(parse(&["--all", "needle"])["find"], json!("needle"));
    }

    #[test]
    fn foreach_expands_scoped_item_templates_and_index() {
        let steps: Vec<HashMap<String, Value>> = serde_yaml::from_str(
            r#"
- foreach:
    items: "{{args.edits}}"
    as: edit
    item_when: "window.many.items[{{edit._index}}].apply === true"
    steps:
      - eval: "doThing('{{edit.find}}')"
      - fill:
          selector: '#f'
          value: '{{edit.with}}'
"#,
        )
        .unwrap();
        let args = HashMap::from([(
            "edits".to_string(),
            json!([{"find": "a", "with": "b"}, {"find": "c", "with": "d"}]),
        )]);
        let expanded = expand_steps(&steps, &args).unwrap();
        assert_eq!(expanded.len(), 1);
        assert_eq!(expanded[0]["method"], json!("foreach"));
        let items = expanded[0]["params"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0]["when"],
            json!("window.many.items[0].apply === true")
        );
        assert_eq!(
            items[0]["steps"][0]["params"]["expression"],
            json!("doThing('a')")
        );
        assert_eq!(items[0]["steps"][1]["params"]["value"], json!("b"));
        assert_eq!(items[1]["steps"][1]["params"]["value"], json!("d"));
        assert!(items[0]["steps"][0]["params"]["expression"]
            .as_str()
            .unwrap()
            .contains("doThing('a')"));
    }

    #[test]
    fn json_args_parse_inline_and_at_file() {
        let tmp = std::env::temp_dir().join(format!("apb_json_arg_{}.json", std::process::id()));
        std::fs::write(&tmp, r#"[{"find":"a","with":"b"}]"#).unwrap();
        let file_arg = format!("@{}", tmp.display());
        assert_eq!(
            coerce_value("json", &file_arg).unwrap(),
            json!([{"find": "a", "with": "b"}])
        );
        assert_eq!(coerce_value("json", r#"{"x":1}"#).unwrap(), json!({"x": 1}));
        assert!(coerce_value("json", "not-json").is_err());
        let _ = std::fs::remove_file(tmp);
    }
}
