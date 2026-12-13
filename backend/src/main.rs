mod agent_memory;
mod api_server;
mod live_feed;
mod mcp_server;
mod pair_backtest;
mod pair_math;
mod risk_engine;
mod risk_rules;
pub mod universes;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!(
            "Pair Engine\n\nUsage: pair_engine [--api|--serve|--mcp]\n\nStarts HTTP API on 127.0.0.1:8080 or stdio MCP server."
        );
        return;
    }
    if args.iter().any(|arg| arg == "--mcp") {
        mcp_server::run_stdio();
        return;
    }
    if args.iter().any(|arg| arg == "--api" || arg == "--serve") || args.len() == 1 {
        api_server::start_server();
    } else {
        eprintln!("Unknown argument. Run `pair_engine --help`.");
        std::process::exit(2);
    }
}
