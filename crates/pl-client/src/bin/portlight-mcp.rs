//! portlight-mcp: the MCP server Claude starts (Claude Code, the Claude app). It hands each tool call to the
//! running Portlight app (see `pl_client::mcp`).
//!
//!   portlight-mcp            serve MCP on standard input and output
//!   portlight-mcp --version

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("portlight-mcp {}", pl_proto::VERSION);
        return;
    }
    let socket = pl_client::claude::socket_path();
    if let Err(e) = pl_client::mcp::serve_stdio(&socket) {
        eprintln!("portlight-mcp: {e}");
        std::process::exit(1);
    }
}
