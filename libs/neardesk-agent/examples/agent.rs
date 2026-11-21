fn main() {
    if let Err(error) = neardesk_agent::cli::run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        eprintln!("NearDesk Agent: {error}");
        std::process::exit(1);
    }
}
