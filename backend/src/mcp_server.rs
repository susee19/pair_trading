use crate::{live_feed, pair_backtest, pair_math, risk_engine, universes};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

pub fn run_stdio() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        let result = match method {
            "initialize" => Some(json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "pair_engine", "version": env!("CARGO_PKG_VERSION") }
            })),
            "notifications/initialized" => None,
            "tools/list" => Some(json!({
                "tools": [
                    {
                        "name": "analyze_pair",
                        "description": "Fetch live 5m bars and news headlines for a US or India stock pair, compute OLS hedge ratio, z-score, half-life, and run deterministic catalyst risk triage.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "universe": { "type": "string", "enum": ["us", "india"] },
                                "pair": { "type": "string", "description": "Pair ID e.g. PEP-KO or TCS-INFY" }
                            },
                            "required": ["universe", "pair"]
                        }
                    },
                    {
                        "name": "classify_headline_risk",
                        "description": "Deterministically triage a news headline for structural pair-trading risk (CLEAR, REVIEW, or VETO) in <0.1ms.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "pair": { "type": "string" },
                                "headline": { "type": "string" }
                            },
                            "required": ["pair", "headline"]
                        }
                    },
                    {
                        "name": "backtest_pair",
                        "description": "Run a causal walk-forward spread mean-reversion replay on aligned price arrays.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "prices_a": { "type": "array", "items": { "type": "number" } },
                                "prices_b": { "type": "array", "items": { "type": "number" } },
                                "lookback": { "type": "integer", "default": 30 },
                                "cost_bps_per_leg": { "type": "number", "default": 5.0 }
                            },
                            "required": ["prices_a", "prices_b"]
                        }
                    }
                ]
            })),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                Some(call_tool(name, &args))
            }
            _ => id.as_ref().map(|_| json!({ "error": { "code": -32601, "message": "Method not found" } })),
        };

        if let (Some(req_id), Some(res)) = (id, result) {
            let reply = if res.get("error").is_some() {
                json!({ "jsonrpc": "2.0", "id": req_id, "error": res["error"] })
            } else {
                json!({ "jsonrpc": "2.0", "id": req_id, "result": res })
            };
            let _ = writeln!(stdout, "{reply}");
            let _ = stdout.flush();
        }
    }
}

fn call_tool(name: &str, args: &Value) -> Value {
    let payload = match name {
        "analyze_pair" => {
            let universe = args.get("universe").and_then(Value::as_str).unwrap_or("us");
            let pair_id = args.get("pair").and_then(Value::as_str).unwrap_or("PEP-KO");
            match universes::get_universe(universe).into_iter().find(|p| p.id == pair_id) {
                None => json!({ "error": "unknown pair" }),
                Some(p) => match live_feed::fetch_pair_inputs(p.ticker_a, p.name_a, p.ticker_b, p.name_b) {
                    Err(e) => json!({ "error": e }),
                    Ok(inp) => match pair_math::analyze_pair(&inp.closes_a, &inp.closes_b, 30) {
                        Err(e) => json!({ "error": e }),
                        Ok(sig) => {
                            let refs: Vec<&str> = inp.headlines.iter().map(String::as_str).collect();
                            let verdict = risk_engine::evaluate_catalyst(p.id, &sig, &refs);
                            json!({ "pair": p, "signal": sig, "verdict": verdict, "headlines": inp.headlines })
                        }
                    }
                }
            }
        }
        "classify_headline_risk" => {
            let pair = args.get("pair").and_then(Value::as_str).unwrap_or("UNKNOWN-UNKNOWN");
            let headline = args.get("headline").and_then(Value::as_str).unwrap_or("");
            let sig = pair_math::PairSignal {
                latest_ratio: 1.0, mean: 0.0, std_dev: 0.0, z_score: 0.0,
                action: "HOLD".into(), hedge_ratio: 1.0, half_life_bars: 10.0,
            };
            json!(risk_engine::evaluate_catalyst(pair, &sig, &[headline]))
        }
        "backtest_pair" => {
            let a: Vec<f64> = args.get("prices_a").and_then(Value::as_array)
                .map(|v| v.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
            let b: Vec<f64> = args.get("prices_b").and_then(Value::as_array)
                .map(|v| v.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
            let lookback = args.get("lookback").and_then(Value::as_u64).unwrap_or(30) as usize;
            let cost = args.get("cost_bps_per_leg").and_then(Value::as_f64).unwrap_or(5.0);
            match pair_backtest::evaluate(&a, &b, lookback, cost) {
                Ok(m) => json!(m),
                Err(e) => json!({ "error": e }),
            }
        }
        _ => json!({ "error": "unknown tool" }),
    };
    json!({ "content": [{ "type": "text", "text": payload.to_string() }] })
}
