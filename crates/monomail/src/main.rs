use monomail_core::mcp::Profile;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        // Agents' server, on stdin and stdout.
        Some("mcp") => {
            let profile = match args.get(1..).unwrap_or_default() {
                [] => None,
                [flag, name] if flag == "--profile" => match Profile::parse(name) {
                    Some(profile) => Some(profile),
                    None => usage(),
                },
                _ => usage(),
            };
            if let Err(e) = monomail_core::mcp::serve_stdio(profile) {
                eprintln!("monomail mcp: {e}");
                std::process::exit(1);
            }
        }
        Some("--version" | "-V") => println!("Monomail {}", monomail_core::VERSION),
        None => monomail::run(),
        Some(_) => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: monomail | monomail mcp [--profile core|all] | monomail --version");
    std::process::exit(2);
}
