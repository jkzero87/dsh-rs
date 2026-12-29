//! dsh-pair — the program: `plan` writes the plan of a goal, `run` runs a
//! plan with two agents, `go` plans and runs a goal over the wire, `report`
//! reads the minutes of a run. Ok exits 0;
//! Err prints "dsh-pair: {e}" and exits 1. -h or --help prints the usage and
//! exits 0; no first argument or an unknown one prints the usage on stderr
//! and exits 1.

use dsh_pair::{gocmd, plancmd, reportcmd, runcmd};

/// The usage of the program.
const USAGE: &str = "usage: dsh-pair plan [--repo DIR] [--home DIR] [--agent-bin FILE] [--url URL] [--out FILE] \"GOAL\"\n       dsh-pair run [--repo DIR] [--home DIR] [--agent-bin FILE] [--url-a URL] [--url-b URL] [--check \"COMMAND\"]... [--limit-min N] [PLAN]\n       dsh-pair go [--repo DIR] [--home DIR] [--agent-bin FILE] [--url-a URL] [--url-b URL] \"GOAL\"\n       dsh-pair report --home DIR";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(|s| s.as_str()) {
        Some("plan") => finish(plancmd::cmd(args[1..].to_vec())),
        Some("run") => finish(runcmd::cmd(args[1..].to_vec())),
        Some("go") => finish(gocmd::cmd(args[1..].to_vec())),
        Some("report") => finish(reportcmd::cmd(args[1..].to_vec())),
        Some("-h") | Some("--help") => {
            println!("{USAGE}");
            0
        }
        _ => {
            eprintln!("{USAGE}");
            1
        }
    };
    std::process::exit(code);
}

/// Ok exits 0; Err prints "dsh-pair: {e}" on stderr and exits 1.
fn finish(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("dsh-pair: {e}");
            1
        }
    }
}