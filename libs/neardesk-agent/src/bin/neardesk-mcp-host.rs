#[path = "../mcp_supervisor.rs"]
mod mcp_supervisor;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let result = match args.next() {
        Some(program) => mcp_supervisor::run(std::path::Path::new(&program), &args.collect::<Vec<_>>()),
        None => Err(std::io::Error::other("Usage: neardesk-mcp-host ABSOLUTE_SERVER [ARGUMENTS...]")),
    };
    if let Err(error) = result {
        eprintln!("NearDesk MCP supervisor: {error}");
        std::process::exit(1);
    }
}
