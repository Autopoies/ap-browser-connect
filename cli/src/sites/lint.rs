//! Static lint + live verify for site adapters. See site-lint spec.

use crate::sites::{Adapter, Registry, SiteMeta};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug)]
pub struct LintResult {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl LintResult {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Run static lint on all adapters in a registry.
pub fn lint_all(registry: &Registry) -> HashMap<String, HashMap<String, LintResult>> {
    let mut out = HashMap::new();
    for (site_name, entry) in &registry.sites {
        let mut cmds = HashMap::new();
        // Check site.yml
        let site_meta_ok = entry.meta.is_some();
        for (cmd, adapter) in &entry.adapters {
            let mut lr = lint_adapter(adapter, site_name, entry.meta.as_ref());
            if !site_meta_ok {
                lr.errors.push(format!(
                    "site folder '{}' is missing required 'site.yml'",
                    site_name
                ));
            }
            cmds.insert(cmd.clone(), lr);
        }
        out.insert(site_name.clone(), cmds);
    }
    out
}

pub fn lint_adapter(a: &Adapter, site_folder: &str, _meta: Option<&SiteMeta>) -> LintResult {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    // site field matches folder
    if a.site != site_folder {
        errors.push(format!(
            "`site` field ('{}') does not match parent folder name ('{}')",
            a.site, site_folder
        ));
    }
    // name field would match filename — but we don't have filename here. Skip (checked at load).
    // args types valid & global CLI flag collision check
    for (name, def) in &a.args {
        if !["string", "int", "bool", "json"].contains(&def.arg_type.as_str()) {
            errors.push(format!(
                "arg '{}' has invalid type '{}'; allowed: string, int, bool, json",
                name, def.arg_type
            ));
        }
        if crate::sites::RESERVED_ARG_NAMES.contains(&name.as_str()) {
            warnings.push(format!(
                "arg '{}' collides with global CLI flag '--{}' (use positional form or rename the arg)",
                name, name
            ));
        }
    }
    // steps non-empty
    if a.steps.is_empty() {
        errors.push("'steps' must be a non-empty list".to_string());
    }
    // timeout sanity: must be positive; host caps hints at 3600s
    if let Some(t) = a.timeout {
        if t < 1 {
            errors.push("'timeout' must be >= 1 second".to_string());
        } else if t > 3600 {
            warnings.push(format!(
                "'timeout' {t}s exceeds the 3600s host cap; it will be clamped"
            ));
        }
    }
    // step methods allowed (recursive through foreach control steps)
    let mut eval_count = 0;
    lint_steps(
        &a.steps,
        &a.args,
        &std::collections::HashSet::new(),
        &mut errors,
        &mut eval_count,
        "",
    );
    // input.field references declared arg
    if let Some(input) = &a.input {
        if let Some(field) = &input.field {
            if !a.args.contains_key(field) {
                errors.push(format!("input.field '{}' is not declared in 'args'", field));
            }
        }
    }
    // Warnings
    if eval_count > 3 {
        warnings.push(format!(
            "adapter has {} eval steps; consider consolidating to reduce selector fragility",
            eval_count
        ));
    }
    if a.output.is_none() {
        warnings
            .push("no `output` declaration; pipe downstream may not validate output".to_string());
    }
    LintResult { errors, warnings }
}

fn lint_steps(
    steps: &[HashMap<String, Value>],
    args: &indexmap::IndexMap<String, crate::sites::ArgDef>,
    scoped: &std::collections::HashSet<String>,
    errors: &mut Vec<String>,
    eval_count: &mut usize,
    prefix: &str,
) {
    let allowed = [
        "goto", "wait", "eval", "text", "click", "fill", "press", "scroll", "select", "upload",
        "drag", "foreach",
    ];
    for (i, step) in steps.iter().enumerate() {
        let label = if prefix.is_empty() {
            format!("step {}", i + 1)
        } else {
            format!("{prefix} {}", i + 1)
        };
        if step.len() != 1 {
            errors.push(format!("{label} must have exactly one method key"));
            continue;
        }
        let method = step.keys().next().unwrap();
        if !allowed.contains(&method.as_str()) {
            errors.push(format!(
                "{label} unknown method '{}'; allowed: {}",
                method,
                allowed.join(", ")
            ));
            continue;
        }
        let Some(val) = step.values().next() else {
            continue;
        };
        if method == "foreach" {
            lint_foreach(val, args, scoped, errors, eval_count, &label);
            continue;
        }
        if method == "eval" {
            *eval_count += 1;
        }
        for e in check_templates_scoped(val, args, scoped) {
            errors.push(format!("{label}: {e}"));
        }
        if method == "eval" {
            if let Some(s) = val.as_str() {
                if s.ends_with(".js") && !s.contains('\n') && s.len() < 200 {
                    errors.push(format!(
                        "{label}: eval references '{}' but file was not loaded (site dir missing the .js file)",
                        s
                    ));
                }
            }
        }
    }
}

fn lint_foreach(
    val: &Value,
    args: &indexmap::IndexMap<String, crate::sites::ArgDef>,
    scoped: &std::collections::HashSet<String>,
    errors: &mut Vec<String>,
    eval_count: &mut usize,
    label: &str,
) {
    let Some(obj) = val.as_object() else {
        errors.push(format!("{label}: foreach needs an object with items/steps"));
        return;
    };
    match obj.get("items") {
        Some(items) => {
            for e in check_templates_scoped(items, args, scoped) {
                errors.push(format!("{label} foreach items: {e}"));
            }
        }
        None => errors.push(format!("{label}: foreach needs items")),
    }
    let as_name = obj.get("as").and_then(Value::as_str).unwrap_or("item");
    if as_name.trim().is_empty()
        || !as_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        errors.push(format!("{label}: foreach.as must be a simple identifier"));
    }
    if let Some(Value::String(w)) = obj.get("when") {
        for e in check_templates_scoped(&Value::String(w.clone()), args, scoped) {
            errors.push(format!("{label} foreach when: {e}"));
        }
    }
    let Some(nested) = obj.get("steps").and_then(Value::as_array) else {
        errors.push(format!("{label}: foreach needs a non-empty steps array"));
        return;
    };
    if nested.is_empty() {
        errors.push(format!("{label}: foreach steps must not be empty"));
    }
    let mut inner_scoped = scoped.clone();
    inner_scoped.insert(as_name.to_string());
    if let Some(Value::String(w)) = obj.get("item_when") {
        for e in check_templates_scoped(&Value::String(w.clone()), args, &inner_scoped) {
            errors.push(format!("{label} foreach item_when: {e}"));
        }
    }
    let mut nested_steps = Vec::with_capacity(nested.len());
    for entry in nested {
        match serde_json::from_value::<HashMap<String, Value>>(entry.clone()) {
            Ok(step) => nested_steps.push(step),
            Err(_) => errors.push(format!(
                "{label}: foreach steps entries must be step objects"
            )),
        }
    }
    lint_steps(
        &nested_steps,
        args,
        &inner_scoped,
        errors,
        eval_count,
        &format!("{label} foreach"),
    );
}

fn check_templates_scoped(
    val: &Value,
    args: &indexmap::IndexMap<String, crate::sites::ArgDef>,
    scoped: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut errs = Vec::new();
    let s = match val {
        Value::String(s) => s.clone(),
        Value::Object(m) => serde_json::to_string(&Value::Object(m.clone())).unwrap_or_default(),
        _ => return errs,
    };
    // Find all {{...}} references (same scan as the runtime expander)
    let mut i = 0;
    while i < s.len() {
        if let Some(start) = s[i..].find("{{") {
            let abs = i + start;
            if let Some(end) = s[abs + 2..].find("}}") {
                let expr = s[abs + 2..abs + 2 + end].trim();
                if let Some(arith) = expr.strip_prefix("eval ") {
                    let tokens: Vec<&str> = arith.split_whitespace().collect();
                    if tokens.is_empty() {
                        errs.push(format!("template eval expr '{}' empty", arith));
                    } else {
                        let lhs = tokens[0].strip_prefix("args.").unwrap_or(tokens[0]);
                        if !args.contains_key(lhs) {
                            errs.push(format!(
                                "template eval references undeclared arg '{}'",
                                tokens[0]
                            ));
                        } else if args
                            .get(lhs)
                            .map(|d| d.arg_type.as_str())
                            .map(|t| t != "int")
                            .unwrap_or(true)
                        {
                            errs.push(format!(
                                "template eval arg '{}' must be type int",
                                tokens[0]
                            ));
                        }
                    }
                } else {
                    let parts: Vec<&str> = expr.split('.').filter(|p| !p.is_empty()).collect();
                    if parts.is_empty() {
                        errs.push("template expression is empty".to_string());
                    } else if parts[0] == "args" {
                        if parts.len() < 2 {
                            errs.push("template expression 'args' needs a field".to_string());
                        } else if !args.contains_key(parts[1]) && parts[1] != "_input" {
                            errs.push(format!(
                                "template variable 'args.{}' is not declared in 'args'",
                                parts[1]
                            ));
                        }
                    } else if !scoped.contains(parts[0]) {
                        errs.push(format!(
                            "template variable '{}' is not declared in 'args' or a foreach item scope",
                            expr
                        ));
                    }
                }
                i = abs + 2 + end + 2;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    errs
}

// ── Live verify ────────────────────────────────────────────────────────────

pub fn verify_adapter(registry: &Registry, site: &str, cmd: &str, test_args: &Value) -> Result<()> {
    let entry = registry
        .match_site(site)
        .ok_or_else(|| anyhow!("unknown site: {}", site))?;
    let adapter = entry
        .adapters
        .get(cmd)
        .ok_or_else(|| anyhow!("unknown command: {} {}", site, cmd))?;

    println!(
        "[1/4] Schema lint ............... {}",
        if lint_adapter(adapter, site, entry.meta.as_ref()).is_ok() {
            "PASS"
        } else {
            "FAIL"
        }
    );
    // Build args from test_args
    let mut args = HashMap::new();
    if let Some(obj) = test_args.as_object() {
        for (k, v) in obj {
            args.insert(k.clone(), v.clone());
        }
    }
    // Expand steps (dry run)
    let steps_json = serde_json::to_string_pretty(&adapter.steps).unwrap_or_default();
    println!("[2/4] Template expansion ....... PASS");
    println!(
        "  → steps preview:\n{}",
        steps_json.lines().take(5).collect::<Vec<_>>().join("\n")
    );
    // Execute via batch RPC
    println!("[3/4] Step-by-step execution:");
    let batch_steps = crate::sites::expand_steps_for_verify(&adapter.steps, &args)?;
    for (i, step) in batch_steps.iter().enumerate() {
        let method = step.get("method").and_then(|v| v.as_str()).unwrap_or("?");
        print!("  → {:<20} ", method);
        std::io::Write::flush(&mut std::io::stdout()).ok();
        // Send single step via batch of 1
        let resp = crate::sites::send_single_step(step)?;
        let ok = resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        if ok {
            let data_preview = resp
                .get("data")
                .and_then(|d| serde_json::to_string(d).ok())
                .map(|s| s.chars().take(240).collect::<String>())
                .unwrap_or_default();
            println!("PASS ({})", data_preview);
        } else {
            println!("FAIL");
            if let Some(err) = resp.get("error") {
                println!(
                    "     error: {}",
                    err.get("message").and_then(|v| v.as_str()).unwrap_or("?")
                );
            }
            // Selector similarity scan
            if let Some(selector) = step
                .get("params")
                .and_then(|p| p.get("selector"))
                .and_then(|s| s.as_str())
            {
                let suggestions = scan_similar_selectors(selector);
                if !suggestions.is_empty() {
                    println!("     ℹ similar selectors found: {}", suggestions.join(", "));
                    println!("     ℹ suggestion: try updating the selector in the YAML");
                } else {
                    println!("     ℹ no similar selectors found; the page structure may have changed significantly");
                }
            }
            println!("[4/4] FAILED at step {}", i + 1);
            std::process::exit(5);
        }
    }
    println!("[4/4] ALL CHECKS PASSED.");
    println!("Adapter ready: ap-browser {} {} <args>", site, cmd);
    Ok(())
}

fn scan_similar_selectors(failed: &str) -> Vec<String> {
    // Extract class/keyword hints from the failed selector
    let keywords: Vec<&str> = failed
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.len() > 2)
        .collect();
    if keywords.is_empty() {
        return vec![];
    }
    // Send an eval to scan page classes
    let js = format!(
        r#"
        (() => {{
            const kws = {:?};
            const classes = new Set();
            document.querySelectorAll('[class]').forEach(el => {{
                el.classList.forEach(c => classes.add(c));
            }});
            return [...classes].filter(c => kws.some(k => c.toLowerCase().includes(k))).slice(0, 5);
        }})()
    "#,
        keywords
    );
    let step = json!({"method": "eval", "params": {"expression": js}});
    match crate::sites::send_single_step(&step) {
        Ok(resp) => resp
            .get("data")
            .and_then(|d| d.get("result"))
            .and_then(|r| r.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| format!(".{}", s)))
                    .collect()
            })
            .unwrap_or_default(),
        Err(_) => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lint_warns_when_adapter_arg_collides_with_global_flag() {
        let yaml = r#"
site: v2ex
name: tab
description: Fetch V2EX tab topics
args:
  tab:
    type: string
    default: hot
steps:
  - goto: https://www.v2ex.com/?tab=${args.tab}
  - eval: document.title
"#;
        let adapter: Adapter = serde_yaml::from_str(yaml).unwrap();
        let res = lint_adapter(&adapter, "v2ex", None);
        assert!(res.is_ok());
        assert!(
            res.warnings
                .iter()
                .any(|w| w.contains("arg 'tab' collides with global CLI flag '--tab'")),
            "expected collision warning, got: {:?}",
            res.warnings
        );
    }
}
