# Pair Engine — Deterministic Quant & Fail-Closed Risk Toolkit for AI Agents

**Agent Stack 48 Hackathon · Track 02: Tools & Toolkits for AI Agents**

`pair_engine` is a zero-bloat Rust quantitative research and risk-gating toolkit built for AI agents (Cursor, Claude Desktop, Codex, OpenAPI toolchains) and human operators. Instead of letting LLMs hallucinate statistical regressions or trade into breaking news catalysts, agents delegate spread math and headline risk triage to a sub-millisecond, deterministic Rust binary over **MCP (`--mcp`)** or **HTTP / OpenAPI 3.1 (`--api`)**.

## Architecture

```text
  AI Agent (Cursor / Claude / Codex)          Human Operator (Browser)
         │                     │                         │
   [MCP Stdio]          [OpenAPI 3.1]              [React / Web UI]
    (--mcp)           (/openapi.json)             (127.0.0.1:5173)
         │                     │                         │
         └─────────────────────┼─────────────────────────┘
                               ▼
            ┌──────────────────────────────────────┐
            │   pair_engine (Rust · 4-Worker Pool) │
            ├──────────────────────────────────────┤
            │ • Live US & India (NSE) 5m Ingestion │
            │ • OLS Hedge Ratio, Z-Score, Half-Life│
            │ • Causal Walk-Forward Backtester     │
            │ • Fail-Closed Risk Gate (<0.5 ms)    │
            │ • Atomic Episodic Trace Memory       │
            └──────────────────────────────────────┘
```

## Quick Start

### 1. Run the Rust Engine (HTTP + OpenAPI 3.1)
```bash
cd backend
cargo test
cargo run -- --api
# Listening on http://127.0.0.1:8080 (OpenAPI spec at /openapi.json)
```

### 2. Connect via MCP (Cursor / Claude Desktop / Codex)
Use `mcp_config.example.json` in the repo root:
```json
{
  "mcpServers": {
    "pair-engine": {
      "command": "cargo",
      "args": ["run", "--quiet", "--manifest-path", "backend/Cargo.toml", "--", "--mcp"]
    }
  }
}
```

### 3. Run the Frontend Terminal
```bash
cd frontend
npm install
npm run dev
```

## Engineering Disclosures
* **Research & Risk Tooling Only:** Does not execute live brokerage orders.
* **Data Freshness:** Flags stale exchange bars (`> 900s` / market closed) separately from catalyst risk verdicts.
* **Deterministic Scope:** Fail-closed rule triage blocks verified structural shocks (`VETO`), clears explicit routine noise (`CLEAR`), and escalates ambiguous/M&A headlines (`REVIEW`).
