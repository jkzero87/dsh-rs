//! Signal dispositions across execve: the runner must start its target with
//! SIGPIPE (13) and SIGXFSZ (25) at their default action.
//!
//! Why: the Rust runtime starts every program with SIGPIPE ignored, and a
//! process can inherit an ignored SIGXFSZ from its parent. An ignored
//! disposition survives execve, so without a reset every command the runner
//! starts would inherit SIGPIPE ignored (early-closing pipelines then print
//! "Broken pipe") and whatever SIGXFSZ the parent had.
//!
//! Method (docs/runner-contract.md §1-§3): start the real binary with a valid
//! launch request — private 0700 dir, launch-request.json {cwd, env} mode
//! 0600, locator in DSH_SUBPROCESS_RUNNER, target argv after `--` — with the
//! target `/bin/grep SigIgn /proc/self/status`. grep reads its own process
//! status, so the SigIgn mask it prints is exactly the disposition the
//! runner handed across execve. Bit 12 of the mask is SIGPIPE (0x1000),
//! bit 24 is SIGXFSZ (0x1000000); both must be clear.
//!
//! Two cases:
//!   a. normal parent: whatever dispositions the test process has (Rust
//!      runtime: SIGPIPE ignored; SIGXFSZ default) must not leak through;
//!   b. ignored parent: the runner itself is started with both signals set
//!      to SIG_IGN via pre_exec, and the target must still see defaults.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const SIGPIPE_BIT: u64 = 1 << 12; // SIGPIPE = 13 -> 0x1000 in SigIgn
const SIGXFSZ_BIT: u64 = 1 << 24; // SIGXFSZ = 25 -> 0x1000000 in SigIgn

/// One launch-request directory, exactly like createLinuxLaunchFiles
/// (runner-protocol.ts:105-120): mkdtemp-style private dir, request file
/// mode 0600. The runner consumes (unlinks) the request, so each case needs
/// its own directory.
struct Launch {
    dir: PathBuf,
}

impl Launch {
    fn new(tag: &str) -> Launch {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "dsh-runner-signals-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&dir).expect("create launch dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let request = dir.join("launch-request.json");
        // A minimal valid request (contract §2): cwd + env, no optional keys.
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&request)
            .expect("create launch request")
            .write_all(
                br#"{"cwd":"/tmp","env":{"PATH":"/usr/bin:/bin"}}"#,
            )
            .expect("write launch request");
        Launch { dir }
    }

    fn locator(&self) -> OsString {
        self.dir.join("launch-request.json").into_os_string()
    }
}

impl Drop for Launch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Run the real runner binary with the grep target and return the SigIgn
/// mask the target reported (0 when grep found no SigIgn line is an error:
/// /proc/self/status always has one).
fn run_and_get_sigign(ign_both_in_parent: bool) -> u64 {
    let launch = Launch::new(if ign_both_in_parent { "ignored" } else { "normal" });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dsh-runner"));
    cmd.arg("--")
        .arg("/bin/grep")
        .arg("SigIgn")
        .arg("/proc/self/status")
        .env("DSH_SUBPROCESS_RUNNER", launch.locator())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if ign_both_in_parent {
        // Case b: start the runner itself with both signals ignored. The
        // dispositions are set in the child after fork, before exec; if the
        // runner does not reset them, the target inherits them.
        unsafe {
            cmd.pre_exec(|| {
                libc::signal(libc::SIGPIPE, libc::SIG_IGN);
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                Ok(())
            });
        }
    }
    let out = cmd.output().expect("spawn runner");
    assert!(
        out.status.success(),
        "runner exited {:?}: stderr {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    let line = stdout
        .lines()
        .find(|l| l.starts_with("SigIgn:"))
        .unwrap_or_else(|| panic!("no SigIgn line in target output: {stdout:?}"));
    u64::from_str_radix(line.split_whitespace().nth(1).expect("hex mask"), 16)
        .expect("SigIgn mask is hex")
}

fn check(tag: &str, mask: u64) {
    println!("case {tag}: target SigIgn = {mask:#x}");
    assert_eq!(
        mask & SIGPIPE_BIT,
        0,
        "case {tag}: SIGPIPE (bit 0x1000) is ignored in the target (mask {mask:#x})"
    );
    assert_eq!(
        mask & SIGXFSZ_BIT,
        0,
        "case {tag}: SIGXFSZ (bit 0x1000000) is ignored in the target (mask {mask:#x})"
    );
}

#[test]
fn target_starts_with_sigpipe_and_sigxfsz_default_from_normal_parent() {
    check("a/normal-parent", run_and_get_sigign(false));
}

#[test]
fn target_starts_with_sigpipe_and_sigxfsz_default_from_ignored_parent() {
    check("b/ignored-parent", run_and_get_sigign(true));
}