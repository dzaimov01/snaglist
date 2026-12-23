use std::io::IsTerminal;

fn main() {
    snaglist::exec::stop_on_signals();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let stdout = std::io::stdout();
    let color = stdout.is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let code = snaglist::cli::main(&args, &mut stdout.lock(), &mut std::io::stderr(), color);
    std::process::exit(code);
}
