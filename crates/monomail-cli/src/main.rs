//! `mm`, Monomail's command line.

fn main() {
    monomail_cli::term::restore_sigpipe();
    std::process::exit(monomail_cli::main_with(std::env::args_os()));
}
