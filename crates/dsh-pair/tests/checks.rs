//! The check of a join: its argv is a dsh-exec sandbox launch, not the raw
//! command. Pure: no process runs here.

use dsh_pair::checks::sandbox_check;
use std::path::PathBuf;
use std::time::Duration;

#[test]
fn the_check_argv_is_a_sandbox_launch() {
    let home = PathBuf::from("/home/someone/dsh-pair-home");
    let check = sandbox_check(&home, "cargo test --offline", Duration::from_secs(60));
    // The check runs inside the join copy itself.
    assert_eq!(check.dir, PathBuf::from("."));
    // args[0] is the scope launcher, never the raw command.
    assert_eq!(check.args[0], "systemd-run");
    assert_ne!(check.args[0], "cargo test --offline");
    // The command text appears in the argv, as one element of bash -c.
    assert!(
        check.args.iter().any(|a| a == "cargo test --offline"),
        "the command is not in the argv: {:?}",
        check.args
    );
    // The join directory appears after --chdir.
    let join = home.join("join").to_string_lossy().into_owned();
    let chdir = check
        .args
        .iter()
        .position(|a| a == "--chdir")
        .expect("no --chdir in the argv");
    assert_eq!(check.args[chdir + 1], join);
    // And as the only --bind root.
    let roots: Vec<String> = check
        .args
        .iter()
        .enumerate()
        .filter(|(_, a)| a.as_str() == "--bind")
        .map(|(i, _)| check.args[i + 1].clone())
        .collect();
    assert!(!roots.is_empty(), "no --bind in the argv");
    assert!(
        roots.iter().all(|root| *root == join),
        "the bind roots were: {roots:?}"
    );
    // Confined: the bwrap profile is there.
    assert!(check.args.iter().any(|a| a == "bwrap"));
}