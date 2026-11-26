//! `totality-cli search --pipe QUERY...`: ask a running Totality for results through its query endpoint and print them.
//!
//! ```text
//! totality-cli search --pipe [--json] [--limit N] [--scope everywhere|pc|mac|<location>] [--sort rank|name|path|size|date|ext] [--desc] QUERY...
//! ```
//! Exit code: 0 results printed, 1 no results or an error answer, 2 Totality is not running.
use serde_json::{json, Value};

pub fn run(args: &[String]) -> i32 {
    let (mut json_out, mut limit, mut scope, mut sort, mut desc, mut name) = (false, 50u64, "everywhere".to_string(), "rank".to_string(), false, block_service_pipe_name());
    let mut words: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--pipe" => {}
            "--json" => json_out = true,
            "--desc" => desc = true,
            "--limit" => limit = it.next().and_then(|v| v.parse().ok()).unwrap_or(limit),
            "--scope" => scope = it.next().cloned().unwrap_or(scope),
            "--sort" => sort = it.next().cloned().unwrap_or(sort),
            "--pipe-name" => name = it.next().cloned().unwrap_or(name),
            _ => words.push(a.clone()),
        }
    }
    let req = json!({"v": 1, "op": "search", "q": words.join(" "), "scope": scope, "sort": sort, "desc": desc, "limit": limit});
    let line = match totality_win::pipe::request(&name, &req.to_string()) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("Totality is not running (nothing listens on the search pipe). Start Totality and try again.");
            return 2;
        }
        Err(e) => {
            eprintln!("could not talk to Totality: {e}");
            return 2;
        }
    };
    if json_out {
        println!("{line}");
    }
    let v: Value = match serde_json::from_str(&line) {
        Ok(v) => v,
        Err(_) => {
            eprintln!("Totality sent something that is not JSON");
            return 1;
        }
    };
    if v["ok"] != true {
        eprintln!("{}", v["error"].as_str().unwrap_or("search failed"));
        return 1;
    }
    let hits = v["hits"].as_array().cloned().unwrap_or_default();
    if !json_out {
        for h in &hits {
            println!("{}", h["fullpath"].as_str().unwrap_or(""));
        }
    }
    if hits.is_empty() {
        1
    } else {
        0
    }
}

/// Kept in step with `totality_service::api::PIPE_NAME` (the CLI does not depend on the service crate).
fn block_service_pipe_name() -> String {
    "totality-search-v1".to_string()
}
