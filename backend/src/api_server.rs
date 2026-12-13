use crate::{agent_memory, live_feed, pair_math, risk_engine, universes};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Read,
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};

const WORKERS: usize = 4;
const BODY_LIMIT: u64 = 4_194_304;

pub fn start_server() {
    let bind = std::env::var("PAIR_ENGINE_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let server = match tiny_http::Server::http(&bind) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Could not bind {bind}: {e}");
            return;
        }
    };
    let (tx, rx) = mpsc::sync_channel::<tiny_http::Request>(16);
    let rx = Arc::new(Mutex::new(rx));
    for n in 0..WORKERS {
        let rx = Arc::clone(&rx);
        let _ = std::thread::Builder::new()
            .name(format!("pair-api-{n}"))
            .spawn(move || {
                loop {
                    let request = match rx.lock() {
                        Ok(guard) => guard.recv(),
                        Err(_) => return,
                    };
                    match request {
                        Ok(req) => handle(req),
                        Err(_) => return,
                    }
                }
            });
    }
    eprintln!("Pair Engine listening on http://{bind} with {WORKERS} workers");
    for request in server.incoming_requests() {
        if tx.send(request).is_err() {
            break;
        }
    }
}

fn handle(mut request: tiny_http::Request) {
    let method = request.method();
    let raw = request.url().to_owned();
    let (path, query) = raw.split_once('?').unwrap_or((&raw, ""));
    if method == &tiny_http::Method::Options {
        respond(request, 204, json!({}));
        return;
    }
    if let Ok(expected_key) = std::env::var("PAIR_ENGINE_API_KEY") {
        if !expected_key.is_empty() && path.starts_with("/api/") {
            let auth_ok = request.headers().iter().any(|h| {
                h.field.equiv("Authorization")
                    && h.value.as_str().trim() == format!("Bearer {expected_key}")
            });
            if !auth_ok {
                respond(request, 401, json!({"error": "unauthorized"}));
                return;
            }
        }
    }
    if method != &tiny_http::Method::Get && method != &tiny_http::Method::Post {
        respond(request, 405, json!({"error":"method not allowed"}));
        return;
    }
    let params = parse_query(query);
    let started = Instant::now();
    let (status, body) = match path {
        "/health" | "/api/health" | "/api/v1/health" => (
            200,
            json!({"ok":true,"service":"pair_engine","version":env!("CARGO_PKG_VERSION")}),
        ),
        "/ready" | "/api/ready" | "/api/v1/ready" => (
            200,
            json!({"ready":true,"risk_provider":"deterministic_rules","model_required":false}),
        ),
        "/api/universes" | "/api/v1/pairs/catalog" => (
            200,
            json!({"us":universes::get_universe("us"),"india":universes::get_universe("india")}),
        ),
        "/api/pair" | "/api/v1/pairs/analyze" => pair_endpoint(&params, started),
        "/api/explore" => explore_endpoint(&params),
        "/api/alerts" => {
            let state = agent_memory::load_agent_state();
            let alerts:Vec<Value>=state.trace_history.iter().map(|t|json!({"timestamp":t.timestamp,"pair":t.pair,"z_score":t.z_score,"steps_executed":t.steps_executed,"verdict":t.verdict,"skipped_duplicate":t.skipped_duplicate,"google_search_url":format!("https://news.google.com/search?q={}",encode(&t.pair))})).collect();
            (200, json!({"alerts":alerts}))
        }
        "/api/chat" => chat_endpoint(&mut request),
        "/api/slm-test" | "/api/v1/risk/classify" => diagnostic_endpoint(&mut request),
        "/api/v1/benchmark/risk" => risk_benchmark_endpoint(&mut request),
        "/api/v1/benchmark/pairs" => pair_benchmark_endpoint(&mut request),
        "/api/v1/benchmark/candidates" => candidate_endpoint(&params),
        "/openapi.json" | "/api/v1/openapi.json" => (200, openapi_document()),
        "/api/benchmark" | "/api/slm-benchmark" => (200, benchmark_smoke()),
        _ => (404, json!({"error":"Not Found"})),
    };
    if path == "/api/pair" {
        eprintln!("/api/pair finished in {}ms", started.elapsed().as_millis());
    }
    respond(request, status, body);
}

fn risk_benchmark_endpoint(req: &mut tiny_http::Request) -> (u16, Value) {
    let body = match read_body(req) {
        Ok(b) => b,
        Err(e) => return (400, json!({"error":e})),
    };
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error":format!("invalid JSON: {e}")})),
    };
    let Some(cases) = payload.get("cases").and_then(Value::as_array) else {
        return (400, json!({"error":"cases must be an array"}));
    };
    if cases.is_empty() || cases.len() > 500 {
        return (
            400,
            json!({"error":"provide between 1 and 500 labeled cases"}),
        );
    }
    let labels = ["CLEAR", "VETO", "REVIEW"];
    let mut matrix = [[0_u64; 3]; 3];
    let mut rows = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        let actual_label = case
            .get("expected")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_uppercase();
        let Some(actual) = labels.iter().position(|x| *x == actual_label) else {
            return (
                400,
                json!({"error":format!("case {i}: expected must be CLEAR, VETO, or REVIEW")}),
            );
        };
        let Some(headline) = case
            .get("headline")
            .and_then(Value::as_str)
            .filter(|x| !x.trim().is_empty())
        else {
            return (
                400,
                json!({"error":format!("case {i}: headline is required")}),
            );
        };
        let pair = case
            .get("pair")
            .and_then(Value::as_str)
            .unwrap_or("UNKNOWN-UNKNOWN");
        let verdict = risk_engine::evaluate_catalyst(pair, &neutral_signal(), &[headline]);
        let predicted_label = verdict.decision_status.to_ascii_uppercase();
        let predicted = labels
            .iter()
            .position(|x| *x == predicted_label)
            .unwrap_or(2);
        matrix[actual][predicted] += 1;
        rows.push(json!({"id":case.get("id").cloned().unwrap_or(json!(i+1)),"pair":pair,"expected":labels[actual],"predicted":labels[predicted],"correct":actual==predicted,"reason":verdict.reason,"latency_ms":verdict.latency_ms}));
    }
    let n = cases.len() as f64;
    let correct = (0..3).map(|i| matrix[i][i]).sum::<u64>() as f64;
    let per_class: Vec<Value> = (0..3).map(|c| {
        let tp = matrix[c][c] as f64;
        let fp = (0..3).map(|r| matrix[r][c]).sum::<u64>() as f64-tp;
        let fn_ = (0..3).map(|k| matrix[c][k]).sum::<u64>() as f64-tp;
        let precision = ratio(tp,tp+fp); let recall = ratio(tp,tp+fn_);
        json!({"label":labels[c],"precision":precision,"recall":recall,"f1":ratio(2.0*precision.unwrap_or(0.0)*recall.unwrap_or(0.0),precision.unwrap_or(0.0)+recall.unwrap_or(0.0) ),"support":matrix[c].iter().sum::<u64>()})
    }).collect();
    (
        200,
        json!({"mode":"LABELED_CASE_EVALUATION","sample_count":cases.len(),"accuracy":correct/n,"confusion_matrix":{"labels":labels,"rows_expected_columns_predicted":matrix},"per_class":per_class,"cases":rows,"disclosure":"Metrics are only as representative as the caller-supplied labels and sample. This is not an independent benchmark unless the cases are held out and independently labeled."}),
    )
}

fn ratio(a: f64, b: f64) -> Option<f64> {
    if b > 0.0 { Some(a / b) } else { None }
}

fn pair_benchmark_endpoint(req: &mut tiny_http::Request) -> (u16, Value) {
    let body = match read_body(req) {
        Ok(b) => b,
        Err(e) => return (400, json!({"error":e})),
    };
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error":format!("invalid JSON: {e}")})),
    };
    if payload.get("pairs").is_none() {
        let market = payload
            .get("market")
            .and_then(Value::as_str)
            .unwrap_or("us");
        if !market.eq_ignore_ascii_case("us") && !market.eq_ignore_ascii_case("india") {
            return (400, json!({"error":"market must be us or india"}));
        }
        let lookback = payload
            .get("lookback")
            .and_then(Value::as_u64)
            .unwrap_or(60) as usize;
        let cost = payload
            .get("cost_bps_per_leg")
            .and_then(Value::as_f64)
            .unwrap_or(5.0);
        let (body, status) = historical_pair_benchmark(market, lookback, cost);
        return (status, body);
    }
    let Some(pairs) = payload.get("pairs").and_then(Value::as_array) else {
        return (400, json!({"error":"pairs must be an array"}));
    };
    if pairs.is_empty() || pairs.len() > 100 {
        return (400, json!({"error":"provide between 1 and 100 pairs"}));
    }
    let lookback = payload
        .get("lookback")
        .and_then(Value::as_u64)
        .unwrap_or(60) as usize;
    let cost = payload
        .get("cost_bps_per_leg")
        .and_then(Value::as_f64)
        .unwrap_or(5.0);
    let mut results = Vec::new();
    for (i, p) in pairs.iter().enumerate() {
        let a = p
            .get("prices_a")
            .and_then(Value::as_array)
            .map(|xs| xs.iter().filter_map(Value::as_f64).collect::<Vec<_>>());
        let b = p
            .get("prices_b")
            .and_then(Value::as_array)
            .map(|xs| xs.iter().filter_map(Value::as_f64).collect::<Vec<_>>());
        let Some((a, b)) = a.zip(b) else {
            results.push(json!({"index":i,"pair":p.get("pair").cloned().unwrap_or(Value::Null),"error":"prices_a and prices_b arrays are required"}));
            continue;
        };
        let result = crate::pair_backtest::evaluate(&a, &b, lookback, cost);
        match result {
            Ok(m) => results.push(
                json!({"index":i,"pair":p.get("pair").cloned().unwrap_or(Value::Null),"metrics":m}),
            ),
            Err(e) => results.push(
                json!({"index":i,"pair":p.get("pair").cloned().unwrap_or(Value::Null),"error":e}),
            ),
        }
    }
    let summary = summarize_pair_results(&results);
    (
        200,
        json!({"mode":"WALK_FORWARD_RESEARCH_REPLAY","pairs_requested":pairs.len(),"lookback":lookback,"cost_bps_per_leg":cost,"summary":summary,"results":results,"disclosure":"Performance statistics on supplied historical prices; not a measure of classification accuracy or evidence of future returns. Provide adjusted, aligned daily closes; account for survivorship bias, corporate actions, and realistic execution costs."}),
    )
}

fn historical_pair_benchmark(market: &str, lookback: usize, cost: f64) -> (Value, u16) {
    let candidates = candidate_pairs(market);
    let rows = candidates["candidates"].as_array().expect("candidate list");
    let mut tickers = std::collections::BTreeSet::new();
    for p in rows {
        if let Some(x) = p["ticker_a"].as_str() {
            tickers.insert(x.to_owned());
        }
        if let Some(x) = p["ticker_b"].as_str() {
            tickers.insert(x.to_owned());
        }
    }
    let tickers: Vec<String> = tickers.into_iter().collect();
    let next = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let output = std::sync::Arc::new(Mutex::new(HashMap::<
        String,
        Result<std::collections::BTreeMap<i64, f64>, String>,
    >::new()));
    let workers = (0..8.min(tickers.len()))
        .map(|_| {
            let next = std::sync::Arc::clone(&next);
            let output = std::sync::Arc::clone(&output);
            let tickers = tickers.clone();
            std::thread::spawn(move || {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= tickers.len() {
                        break;
                    }
                    let ticker = &tickers[i];
                    let data = live_feed::fetch_daily_adjusted_closes(ticker);
                    if let Ok(mut guard) = output.lock() {
                        guard.insert(ticker.clone(), data);
                    }
                }
            })
        })
        .collect::<Vec<_>>();
    for w in workers {
        let _ = w.join();
    }
    let Ok(data) = output.lock() else {
        return (json!({"error":"benchmark worker state unavailable"}), 500);
    };
    let mut results = Vec::with_capacity(rows.len());
    let mut valid = 0;
    for (i, p) in rows.iter().enumerate() {
        let ta = p["ticker_a"].as_str().unwrap_or("");
        let tb = p["ticker_b"].as_str().unwrap_or("");
        let result = match (data.get(ta), data.get(tb)) {
            (Some(Ok(a)), Some(Ok(b))) => {
                let mut pa = Vec::new();
                let mut pb = Vec::new();
                for (date, x) in a {
                    if let Some(y) = b.get(date) {
                        pa.push(*x);
                        pb.push(*y);
                    }
                }
                crate::pair_backtest::evaluate(&pa, &pb, lookback, cost)
            }
            (Some(Err(e)), _) | (_, Some(Err(e))) => Err(e.clone()),
            _ => Err("historical prices unavailable".into()),
        };
        match result {
            Ok(m) => {
                valid += 1;
                results.push(json!({"index":i,"pair":p["id"],"sector_group":p["sector_group"],"aligned_daily_bars":m.bars,"metrics":m}));
            }
            Err(e) => results
                .push(json!({"index":i,"pair":p["id"],"sector_group":p["sector_group"],"error":e})),
        }
    }
    let summary = summarize_pair_results(&results);
    (
        json!({"mode":"WALK_FORWARD_RESEARCH_REPLAY","market":market,"candidate_count":rows.len(),"pairs_with_metrics":valid,"lookback":lookback,"cost_bps_per_leg":cost,"summary":summary,"price_source":"Yahoo Finance adjusted daily closes; up to 2 years; dates aligned per pair","results":results,"disclosure":"This is a research replay, not classification accuracy or proof of future returns. Candidate pairs are not validated cointegrated pairs. Historical universe membership can introduce survivorship bias; the simple strategy omits borrow fees, market impact, taxes, dividends beyond adjusted-price treatment, and execution constraints."}),
        200,
    )
}

fn summarize_pair_results(rows: &[Value]) -> Value {
    let metrics: Vec<&Value> = rows.iter().filter_map(|r| r.get("metrics")).collect();
    let returns: Vec<f64> = metrics
        .iter()
        .filter_map(|m| m.get("cumulative_return_pct").and_then(Value::as_f64))
        .collect();
    let sharpes: Vec<f64> = metrics
        .iter()
        .filter_map(|m| m.get("annualized_sharpe").and_then(Value::as_f64))
        .collect();
    let profitable = returns.iter().filter(|r| **r > 0.0).count();
    json!({"pairs_with_metrics":metrics.len(),"pairs_profitable_after_modeled_costs":profitable,"profitable_pair_fraction":ratio(profitable as f64,returns.len() as f64),"mean_cumulative_return_pct":ratio(returns.iter().sum(),returns.len() as f64),"median_cumulative_return_pct":median(returns),"mean_annualized_sharpe":ratio(sharpes.iter().sum(),sharpes.len() as f64)})
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    Some(if values.len() % 2 == 0 {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    })
}

fn openapi_document() -> Value {
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Pair Engine Toolkit API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "Deterministic pair research and fail-closed headline risk triage for AI agents. No model runtime required."
        },
        "servers": [{ "url": "http://127.0.0.1:8080" }],
        "paths": {
            "/api/v1/health": { "get": { "operationId": "getHealth", "summary": "Health check" } },
            "/api/v1/ready": { "get": { "operationId": "getReady", "summary": "Readiness check" } },
            "/api/v1/pairs/catalog": { "get": { "operationId": "listPairsCatalog", "summary": "Built-in US and India pair universes" } },
            "/api/v1/pairs/analyze": {
                "get": {
                    "operationId": "analyzePair",
                    "summary": "Analyze a built-in pair with live 5m bars, OLS z-score, and deterministic risk gate",
                    "parameters": [
                        { "name": "universe", "in": "query", "required": true, "schema": { "type": "string", "enum": ["us", "india"] } },
                        { "name": "pair", "in": "query", "required": true, "schema": { "type": "string", "example": "PEP-KO" } }
                    ]
                }
            },
            "/api/v1/risk/classify": {
                "post": {
                    "operationId": "classifyHeadlineRisk",
                    "summary": "Classify a headline into CLEAR, REVIEW, or VETO using deterministic rules",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "required": ["pair", "headline"],
                                    "properties": {
                                        "pair": { "type": "string", "example": "PEP-KO" },
                                        "headline": { "type": "string", "example": "[PEP] Analyst trims price target" }
                                    }
                                }
                            }
                        }
                    }
                }
            },
            "/api/v1/benchmark/risk": {
                "post": {
                    "operationId": "benchmarkRiskRules",
                    "summary": "Evaluate deterministic risk rules against caller-labeled headline cases",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "required": ["cases"],
                                    "properties": {
                                        "cases": {
                                            "type": "array",
                                            "items": {
                                                "type": "object",
                                                "required": ["pair", "headline", "expected"],
                                                "properties": {
                                                    "id": { "type": "string" },
                                                    "pair": { "type": "string" },
                                                    "headline": { "type": "string" },
                                                    "expected": { "type": "string", "enum": ["CLEAR", "VETO", "REVIEW"] }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            },
            "/api/v1/benchmark/candidates": {
                "get": {
                    "operationId": "getCandidatePairs",
                    "summary": "Return 100 same-sector candidate pairs for a market",
                    "parameters": [
                        { "name": "market", "in": "query", "required": false, "schema": { "type": "string", "enum": ["us", "india"] } }
                    ]
                }
            },
            "/api/v1/benchmark/pairs": {
                "post": {
                    "operationId": "benchmarkPairs",
                    "summary": "Walk-forward replay on aligned price arrays or historical market universe"
                }
            }
        }
    })
}

fn candidate_pairs(market: &str) -> Value {
    // Candidate universe only: same-sector blocks reduce obvious mismatch but
    // do not imply cointegration or suitability. Users must independently vet.
    let groups: Vec<(&str, Vec<(&str, &str)>)> = if market.eq_ignore_ascii_case("india") {
        vec![
            (
                "banks",
                vec![
                    ("HDFCBANK.NS", "HDFC Bank"),
                    ("ICICIBANK.NS", "ICICI Bank"),
                    ("SBIN.NS", "State Bank of India"),
                    ("AXISBANK.NS", "Axis Bank"),
                    ("KOTAKBANK.NS", "Kotak Mahindra Bank"),
                ],
            ),
            (
                "it_services",
                vec![
                    ("TCS.NS", "TCS"),
                    ("INFY.NS", "Infosys"),
                    ("WIPRO.NS", "Wipro"),
                    ("HCLTECH.NS", "HCLTech"),
                    ("TECHM.NS", "Tech Mahindra"),
                ],
            ),
            (
                "consumer",
                vec![
                    ("HINDUNILVR.NS", "Hindustan Unilever"),
                    ("ITC.NS", "ITC"),
                    ("NESTLEIND.NS", "Nestle India"),
                    ("BRITANNIA.NS", "Britannia Industries"),
                    ("TATACONSUM.NS", "Tata Consumer Products"),
                ],
            ),
            (
                "pharma",
                vec![
                    ("SUNPHARMA.NS", "Sun Pharma"),
                    ("DRREDDY.NS", "Dr Reddys Laboratories"),
                    ("CIPLA.NS", "Cipla"),
                    ("DIVISLAB.NS", "Divis Laboratories"),
                    ("LUPIN.NS", "Lupin"),
                ],
            ),
            (
                "autos",
                vec![
                    ("MARUTI.NS", "Maruti Suzuki"),
                    ("TATAMOTORS.NS", "Tata Motors"),
                    ("M&M.NS", "Mahindra and Mahindra"),
                    ("HEROMOTOCO.NS", "Hero MotoCorp"),
                    ("BAJAJ-AUTO.NS", "Bajaj Auto"),
                ],
            ),
            (
                "energy",
                vec![
                    ("RELIANCE.NS", "Reliance Industries"),
                    ("ONGC.NS", "ONGC"),
                    ("NTPC.NS", "NTPC"),
                    ("POWERGRID.NS", "Power Grid Corporation"),
                    ("TATAPOWER.NS", "Tata Power"),
                ],
            ),
            (
                "metals",
                vec![
                    ("TATASTEEL.NS", "Tata Steel"),
                    ("JSWSTEEL.NS", "JSW Steel"),
                    ("HINDALCO.NS", "Hindalco"),
                    ("VEDL.NS", "Vedanta"),
                    ("COALINDIA.NS", "Coal India"),
                ],
            ),
            (
                "cement",
                vec![
                    ("ULTRACEMCO.NS", "UltraTech Cement"),
                    ("GRASIM.NS", "Grasim Industries"),
                    ("SHREECEM.NS", "Shree Cement"),
                    ("AMBUJACEM.NS", "Ambuja Cements"),
                    ("ACC.NS", "ACC"),
                ],
            ),
            (
                "insurance_finance",
                vec![
                    ("BAJFINANCE.NS", "Bajaj Finance"),
                    ("BAJAJFINSV.NS", "Bajaj Finserv"),
                    ("HDFCLIFE.NS", "HDFC Life"),
                    ("SBILIFE.NS", "SBI Life"),
                    ("ICICIGI.NS", "ICICI Lombard"),
                ],
            ),
            (
                "infrastructure",
                vec![
                    ("LT.NS", "Larsen and Toubro"),
                    ("ADANIPORTS.NS", "Adani Ports"),
                    ("DLF.NS", "DLF"),
                    ("GAIL.NS", "GAIL"),
                    ("IOC.NS", "Indian Oil"),
                ],
            ),
        ]
    } else {
        vec![
            (
                "mega_cap_tech",
                vec![
                    ("MSFT", "Microsoft"),
                    ("AAPL", "Apple"),
                    ("GOOGL", "Alphabet"),
                    ("META", "Meta Platforms"),
                    ("ORCL", "Oracle"),
                ],
            ),
            (
                "semiconductors",
                vec![
                    ("NVDA", "NVIDIA"),
                    ("AMD", "AMD"),
                    ("AVGO", "Broadcom"),
                    ("QCOM", "Qualcomm"),
                    ("TXN", "Texas Instruments"),
                ],
            ),
            (
                "banks",
                vec![
                    ("JPM", "JPMorgan Chase"),
                    ("BAC", "Bank of America"),
                    ("WFC", "Wells Fargo"),
                    ("C", "Citigroup"),
                    ("GS", "Goldman Sachs"),
                ],
            ),
            (
                "consumer_staples",
                vec![
                    ("KO", "Coca-Cola"),
                    ("PEP", "PepsiCo"),
                    ("CL", "Colgate-Palmolive"),
                    ("PG", "Procter and Gamble"),
                    ("MDLZ", "Mondelez"),
                ],
            ),
            (
                "pharma",
                vec![
                    ("LLY", "Eli Lilly"),
                    ("MRK", "Merck"),
                    ("PFE", "Pfizer"),
                    ("BMY", "Bristol Myers Squibb"),
                    ("ABBV", "AbbVie"),
                ],
            ),
            (
                "retail",
                vec![
                    ("WMT", "Walmart"),
                    ("COST", "Costco"),
                    ("TGT", "Target"),
                    ("HD", "Home Depot"),
                    ("LOW", "Lowes"),
                ],
            ),
            (
                "energy",
                vec![
                    ("XOM", "Exxon Mobil"),
                    ("CVX", "Chevron"),
                    ("COP", "ConocoPhillips"),
                    ("SLB", "SLB"),
                    ("EOG", "EOG Resources"),
                ],
            ),
            (
                "telecom_media",
                vec![
                    ("T", "AT&T"),
                    ("VZ", "Verizon"),
                    ("TMUS", "T-Mobile"),
                    ("CMCSA", "Comcast"),
                    ("DIS", "Walt Disney"),
                ],
            ),
            (
                "industrials",
                vec![
                    ("CAT", "Caterpillar"),
                    ("DE", "Deere"),
                    ("HON", "Honeywell"),
                    ("GE", "GE Aerospace"),
                    ("ETN", "Eaton"),
                ],
            ),
            (
                "payments",
                vec![
                    ("V", "Visa"),
                    ("MA", "Mastercard"),
                    ("AXP", "American Express"),
                    ("PYPL", "PayPal"),
                    ("FI", "Fiserv"),
                ],
            ),
        ]
    };
    let mut candidates = Vec::with_capacity(100);
    let mut group_counts = Vec::new();
    for (sector, stocks) in groups {
        let before = candidates.len();
        for i in 0..stocks.len() {
            for j in i + 1..stocks.len() {
                let (ta, na) = stocks[i];
                let (tb, nb) = stocks[j];
                candidates.push(json!({"id":format!("{ta}-{tb}"),"market":market,"sector_group":sector,"ticker_a":ta,"name_a":na,"ticker_b":tb,"name_b":nb}));
            }
        }
        group_counts.push(json!({"sector_group":sector,"pair_count":candidates.len()-before}));
    }
    json!({"market":market,"candidate_count":candidates.len(),"candidates":candidates,"groups":group_counts,"disclosure":"These are screening candidates only. Sector similarity is not evidence of cointegration, stable hedge ratios, or future profitability. Validate membership, liquidity, corporate actions, and out-of-sample stability before use."})
}

fn candidate_endpoint(params: &HashMap<String, String>) -> (u16, Value) {
    let market = params.get("market").map(String::as_str).unwrap_or("us");
    if !market.eq_ignore_ascii_case("us") && !market.eq_ignore_ascii_case("india") {
        return (400, json!({"error":"market must be us or india"}));
    }
    (200, candidate_pairs(market))
}

fn pair_endpoint(params: &HashMap<String, String>, started: Instant) -> (u16, Value) {
    let code = params.get("universe").map(String::as_str).unwrap_or("us");
    let id = params.get("pair").map(String::as_str).unwrap_or("PEP-KO");
    let pairs = universes::get_universe(code);
    let Some(pair) = pairs.into_iter().find(|p| p.id == id) else {
        return (
            400,
            json!({"error":"unknown pair for universe","pair":id,"universe":code}),
        );
    };
    let input = match live_feed::fetch_pair_inputs(
        pair.ticker_a,
        pair.name_a,
        pair.ticker_b,
        pair.name_b,
    ) {
        Ok(x) => x,
        Err(e) => {
            return (
                503,
                json!({"pair":pair,"error":e,"data_source":"unavailable","decision_status":"REVIEW","review_required":true,"data_freshness":{"status":"unavailable"},"timings":{"total_request_ms":started.elapsed().as_millis()}}),
            );
        }
    };
    let math_time = Instant::now();
    let signal = match pair_math::analyze_pair(&input.closes_a, &input.closes_b, 30) {
        Ok(s) => s,
        Err(e) => {
            return (
                422,
                json!({"pair":pair,"error":e,"prices_a":input.closes_a,"prices_b":input.closes_b,"data_source":"live_yahoo_finance","decision_status":"REVIEW","review_required":true,"timings":{"market_data_ms":input.market_data_ms,"news_fetch_ms":input.news_fetch_ms,"pair_math_ms":math_time.elapsed().as_millis(),"total_request_ms":started.elapsed().as_millis()}}),
            );
        }
    };
    let pair_math_ms = math_time.elapsed().as_millis();
    let risk_time = Instant::now();
    let refs: Vec<&str> = input.headlines.iter().map(String::as_str).collect();
    let age = live_feed::timestamp_age_seconds(input.latest_timestamp);
    let freshness = match age {
        Some(s) if s <= 900 => "current",
        Some(_) => "stale",
        None => "unknown",
    };
    let mut verdict = risk_engine::evaluate_catalyst(pair.id, &signal, &refs);
    if !input.news_errors.is_empty() {
        force_review(
            &mut verdict,
            "At least one constituent news feed failed; available headlines are incomplete.",
            "INCOMPLETE_NEWS_FEEDS",
            "DATA_QUALITY",
        );
    }
    if freshness != "current" {
        verdict.reason = format!("{} (Note: latest exchange bar is >15m old / market closed.)", verdict.reason);
    }
    let risk_evaluation_ms = risk_time.elapsed().as_millis();
    let mut state = agent_memory::load_agent_state();
    state.last_pair = pair.id.to_string();
    state.last_z_score = Some(signal.z_score);
    state.last_verdict = Some(verdict.clone());
    for h in &input.headlines {
        if !state.seen_headlines.contains(h) {
            state.seen_headlines.push(h.clone());
        }
    }
    if state.seen_headlines.len() > 500 {
        let excess = state.seen_headlines.len() - 500;
        state.seen_headlines.drain(..excess);
    }
    state.trace_history.push(agent_memory::DecisionTrace {
        timestamp: agent_memory::timestamp(),
        pair: pair.id.to_string(),
        z_score: signal.z_score,
        steps_executed: 4,
        verdict: verdict.clone(),
        skipped_duplicate: false,
    });
    if state.trace_history.len() > 200 {
        let excess = state.trace_history.len() - 200;
        state.trace_history.drain(..excess);
    }
    agent_memory::save_agent_state(&state);
    let articles: Vec<Value> = input
        .headlines
        .iter()
        .map(|h| json!({"title":h,"url":format!("https://news.google.com/search?q={}",encode(h))}))
        .collect();
    (
        200,
        json!({"pair":pair,"prices_a":input.closes_a,"prices_b":input.closes_b,"data_source":"live_yahoo_finance","signal":signal,"verdict":verdict,"articles":articles,
        "data_freshness":{"status":freshness,"latest_market_timestamp":input.latest_timestamp,"age_seconds":age},"news_errors":input.news_errors,
        "timings":{"market_data_ms":input.market_data_ms,"news_fetch_ms":input.news_fetch_ms,"pair_math_ms":pair_math_ms,"risk_evaluation_ms":risk_evaluation_ms,"total_request_ms":started.elapsed().as_millis()},
        "inference_backend":"none","hardware_acceleration":"not_applicable","decision_source":verdict.decision_source,"decision_status":verdict.decision_status,"review_required":verdict.review_required,"is_fallback":verdict.is_fallback}),
    )
}

fn explore_endpoint(params: &HashMap<String, String>) -> (u16, Value) {
    let code = params.get("universe").map(String::as_str).unwrap_or("us");
    let pairs = universes::get_universe(code);
    let mut handles = Vec::new();
    for pair in pairs {
        handles.push(std::thread::spawn(move || explore_one(pair)));
    }
    let mut rows = Vec::new();
    for h in handles {
        rows.push(
            h.join()
                .unwrap_or_else(|_| json!({"error":"explore worker failed"})),
        );
    }
    rows.sort_by(|a, b| {
        b["signal"]["z_score"]
            .as_f64()
            .unwrap_or(0.0)
            .abs()
            .total_cmp(&a["signal"]["z_score"].as_f64().unwrap_or(0.0).abs())
    });
    (200, json!({"explore":rows}))
}
fn explore_one(pair: universes::PairConfig) -> Value {
    match live_feed::fetch_pair_inputs(pair.ticker_a, pair.name_a, pair.ticker_b, pair.name_b) {
        Ok(x) => match pair_math::analyze_pair(&x.closes_a, &x.closes_b, 30) {
            Ok(s) => {
                json!({"pair":pair,"signal":s,"data_source":"live_yahoo_finance","articles":x.headlines.iter().map(|h|json!({"title":h,"url":format!("https://news.google.com/search?q={}",encode(h))})).collect::<Vec<_>>(),"data_freshness":{"latest_market_timestamp":x.latest_timestamp,"age_seconds":live_feed::timestamp_age_seconds(x.latest_timestamp)}})
            }
            Err(e) => json!({"pair":pair,"error":e,"data_source":"live_yahoo_finance"}),
        },
        Err(e) => json!({"pair":pair,"error":e,"data_source":"unavailable"}),
    }
}

fn diagnostic_endpoint(req: &mut tiny_http::Request) -> (u16, Value) {
    let body = match read_body(req) {
        Ok(b) => b,
        Err(e) => return (400, json!({"error":e})),
    };
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error":format!("invalid JSON: {e}")})),
    };
    let Some(headline) = payload
        .get("headline")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return (400, json!({"error":"headline must be a non-empty string"}));
    };
    let pair = payload
        .get("pair")
        .and_then(Value::as_str)
        .unwrap_or("UNKNOWN-UNKNOWN");
    let verdict = risk_engine::evaluate_catalyst(pair, &neutral_signal(), &[headline]);
    (
        200,
        json!({"mode":"DETERMINISTIC_RULES","rules_bypassed":false,"pair":pair,"headline":headline,"verdict":verdict}),
    )
}
fn chat_endpoint(req: &mut tiny_http::Request) -> (u16, Value) {
    let body = match read_body(req) {
        Ok(b) => b,
        Err(e) => return (400, json!({"error":e})),
    };
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error":format!("invalid JSON: {e}")})),
    };
    let prompt = payload.get("prompt").and_then(Value::as_str).unwrap_or("");
    let state = agent_memory::load_agent_state();
    if let Some(headline) = prompt
        .strip_prefix("simulate:")
        .or_else(|| prompt.strip_prefix("headline:"))
    {
        let pair = if state.last_pair.is_empty() {
            "PEP-KO"
        } else {
            &state.last_pair
        };
        let verdict = risk_engine::evaluate_catalyst(pair, &neutral_signal(), &[headline.trim()]);
        return (
            200,
            json!({"response":format!("Headline simulation: {}. {}: {}",headline.trim(),verdict.decision_status,verdict.reason),"verdict":verdict}),
        );
    }
    let response = if state.last_pair.is_empty() {
        "No pair evaluation is saved yet. Call /api/pair first.".into()
    } else {
        format!(
            "Active pair: {} | z-score: {:.4} | risk status: {}",
            state.last_pair,
            state.last_z_score.unwrap_or(0.0),
            state
                .last_verdict
                .as_ref()
                .map(|v| v.decision_status.as_str())
                .unwrap_or("unknown")
        )
    };
    (
        200,
        json!({"response":response,"verdict":state.last_verdict}),
    )
}
fn benchmark_smoke() -> Value {
    let cases = [
        (
            "BA-EADSY",
            "[BA] FAA grounds Boeing 737 MAX fleet indefinitely after fatal crash",
            "VETO",
        ),
        (
            "CS-UBS",
            "[CS] Credit Suisse discloses material weaknesses in financial reporting as outflows surge",
            "VETO",
        ),
        (
            "PEP-KO",
            "[PEP] Analyst trims PepsiCo price target slightly on stronger US dollar currency headwinds",
            "CLEAR",
        ),
        (
            "PEP-KO",
            "[PEP] PepsiCo unexpectedly withdraws its annual forecast after losing its largest customer",
            "REVIEW",
        ),
    ];
    let rows:Vec<Value>=cases.iter().map(|(pair,h,expected)|{let v=risk_engine::evaluate_catalyst(pair,&neutral_signal(),&[h]);json!({"pair":pair,"headline":h,"expected_smoke_outcome":expected,"actual":v.decision_status,"decision_source":v.decision_source,"reason":v.reason,"latency_ms":v.latency_ms})}).collect();
    json!({"mode":"DETERMINISTIC_RULES_SMOKE_TEST","cases":rows,"disclosure":"Hand-written smoke cases only; not an independent data set, model benchmark, production accuracy estimate, or generalization result."})
}
fn neutral_signal() -> pair_math::PairSignal {
    pair_math::PairSignal {
        latest_ratio: 1.0,
        mean: 0.0,
        std_dev: 0.0,
        z_score: 0.0,
        action: "HOLD".into(),
        hedge_ratio: 1.0,
        half_life_bars: 10.0,
    }
}
fn force_review(verdict: &mut risk_engine::RiskVerdict, reason: &str, rule: &str, source: &str) {
    verdict.veto = true;
    verdict.catalyst_type = "REVIEW".into();
    verdict.decision_status = "REVIEW".into();
    verdict.review_required = true;
    verdict.decision_source = source.into();
    verdict.matched_rule = Some(rule.into());
    verdict.reason = format!("{} {}", verdict.reason, reason);
}
fn read_body(req: &mut tiny_http::Request) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    req.as_reader()
        .take(BODY_LIMIT + 1)
        .read_to_end(&mut body)
        .map_err(|e| format!("request read failed: {e}"))?;
    if body.len() as u64 > BODY_LIMIT {
        return Err("request body exceeds 4 MiB".into());
    }
    Ok(body)
}
fn respond(req: tiny_http::Request, status: u16, value: Value) {
    let response = tiny_http::Response::from_string(value.to_string())
        .with_status_code(status)
        .with_header(header("Content-Type", "application/json; charset=utf-8"))
        .with_header(header("Access-Control-Allow-Origin", "*"))
        .with_header(header("Access-Control-Allow-Methods", "GET, POST, OPTIONS"))
        .with_header(header("Access-Control-Allow-Headers", "Content-Type"));
    let _ = req.respond(response);
}
fn header(name: &str, value: &str) -> tiny_http::Header {
    tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes())
        .expect("static response header")
}
fn parse_query(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter_map(|p| {
            if p.is_empty() {
                return None;
            }
            let (k, v) = p.split_once('=')?;
            Some((decode(k), decode(v)))
        })
        .collect()
}
fn decode(value: &str) -> String {
    let mut out = Vec::new();
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(b) = u8::from_str_radix(&value[i + 1..i + 3], 16) {
                    out.push(b);
                    i += 3
                } else {
                    out.push(bytes[i]);
                    i += 1
                }
            }
            b => {
                out.push(b);
                i += 1
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
