//! Unit tests for the runner contract logic (pure modules only; the IO flow
//! is covered end-to-end by scratch/runner4b/diff.mjs against the JS oracle).

use serde_json::Value;

use crate::error::StartupError;
use crate::exec::{self, ExecFailure, FailureKind};
use crate::protocol;

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("valid JSON")
}

// ---------------------------------------------------------------- argv

#[test]
fn argv_delimiter_rules() {
    let s = |v: &[&str]| -> Vec<String> { v.iter().map(|x| x.to_string()).collect() };
    assert_eq!(protocol::parse_runner_target_argv(&s(&["--", "prog"])), Some(s(&["prog"])));
    assert_eq!(protocol::parse_runner_target_argv(&s(&["--", "a", "b"])), Some(s(&["a", "b"])));
    assert_eq!(protocol::parse_runner_target_argv(&s(&["--", "--"])), Some(s(&["--"])));
    // No target argv after the delimiter, or no delimiter at all.
    assert_eq!(protocol::parse_runner_target_argv(&s(&["--"])), None);
    assert_eq!(protocol::parse_runner_target_argv(&s(&[])), None);
    assert_eq!(protocol::parse_runner_target_argv(&s(&["echo", "no-dashes"])), None);
    assert_eq!(protocol::parse_runner_target_argv(&s(&["--x", "y"])), None);
}

// ---------------------------------------------------------------- locator

#[test]
fn locator_validation() {
    let ok = protocol::linux_launch_files_from_locator("/a/b/launch-request.json").unwrap();
    assert_eq!(ok.directory, "/a/b");
    assert_eq!(ok.request_path, "/a/b/launch-request.json");
    assert_eq!(ok.startup_error_path, "/a/b/startup-error.json");
    // Root-level locator.
    let root = protocol::linux_launch_files_from_locator("/launch-request.json").unwrap();
    assert_eq!(root.startup_error_path, "/startup-error.json");
    // Trailing slash: basename strips them (node:path.posix).
    let slash = protocol::linux_launch_files_from_locator("/a/launch-request.json/").unwrap();
    assert_eq!(slash.startup_error_path, "/a/startup-error.json");
    // Invalid locators: relative, wrong basename, empty, bare "/".
    assert!(protocol::linux_launch_files_from_locator("rel/launch-request.json").is_err());
    assert!(protocol::linux_launch_files_from_locator("/a/other.json").is_err());
    assert!(protocol::linux_launch_files_from_locator("launch-request.json").is_err());
    assert!(protocol::linux_launch_files_from_locator("").is_err());
    assert!(protocol::linux_launch_files_from_locator("/").is_err());
    assert!(protocol::linux_launch_files_from_locator("/a/launch-request.json.bak").is_err());
}

#[test]
fn posix_basename_and_dirname() {
    assert_eq!(protocol::posix_basename("/a/b"), "b");
    assert_eq!(protocol::posix_basename("/a/b/"), "b");
    assert_eq!(protocol::posix_basename("b"), "b");
    assert_eq!(protocol::posix_basename("/"), ".");
    assert_eq!(protocol::posix_dirname("/a/b"), "/a");
    assert_eq!(protocol::posix_dirname("/a/b/"), "/a");
    assert_eq!(protocol::posix_dirname("/a"), "/");
    assert_eq!(protocol::posix_dirname("/"), "/");
}

// ---------------------------------------------------------------- request validation

#[test]
fn request_minimal_valid() {
    let req = protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":{"PATH":"/usr/bin:/bin"}}"#)).unwrap();
    assert_eq!(req.cwd, "/tmp");
    assert_eq!(req.env, vec![("PATH".to_string(), "/usr/bin:/bin".to_string())]);
    assert!(req.pipe_fds.is_empty());
    assert!(!req.control_pipe);
}

#[test]
fn request_full_valid() {
    let req = protocol::validate_request(&parse(
        r#"{"cwd":"/tmp","env":{"A":"1","B":"2"},"pipeFds":[0,1,2],"control":"pipe"}"#,
    )).unwrap();
    assert_eq!(req.env, vec![
        ("A".to_string(), "1".to_string()),
        ("B".to_string(), "2".to_string()),
    ]);
    assert_eq!(req.pipe_fds, vec![0, 1, 2]);
    assert!(req.control_pipe);
}

#[test]
fn request_rejects() {
    // Not a record.
    for text in ["null", "[]", "[{}]", "42", "\"str\""] {
        assert!(protocol::validate_request(&parse(text)).is_err(), "{text}");
    }
    // Missing required keys.
    assert!(protocol::validate_request(&parse(r#"{"env":{}}"#)).is_err());
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp"}"#)).is_err());
    // Unknown keys.
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":{},"extra":1}"#)).is_err());
    // Wrong types.
    assert!(protocol::validate_request(&parse(r#"{"cwd":42,"env":{}}"#)).is_err());
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":[]}"#)).is_err());
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":null}"#)).is_err());
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":{"A":1}}"#)).is_err());
    // pipeFds rules.
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":{},"pipeFds":[3]}"#)).is_err());
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":{},"pipeFds":["0"]}"#)).is_err());
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":{},"pipeFds":1}"#)).is_err());
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":{},"pipeFds":[2.5]}"#)).is_err());
    // 1.0 is a JSON number equal to 1 (JS strict ===).
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":{},"pipeFds":[1.0]}"#)).is_ok());
    // control rules.
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":{},"control":"PIPE"}"#)).is_err());
    assert!(protocol::validate_request(&parse(r#"{"cwd":"/tmp","env":{},"control":7}"#)).is_err());
}

#[test]
fn request_duplicate_keys_last_wins() {
    // V8/serde_json: a repeated key redefines the value (last wins), keeping
    // the first position; hasExactKeys still sees one key.
    let req = protocol::validate_request(&parse(
        r#"{"cwd":"/a","cwd":"/b","env":{"X":"1"}}"#,
    )).unwrap();
    assert_eq!(req.cwd, "/b");
}

// ---------------------------------------------------------------- PATH search

#[test]
fn path_candidates_rules() {
    let c = |cwd, path, prog| exec::path_candidates(cwd, path, prog);
    assert_eq!(c("/tmp", "bin:bin2", "probe"), ["/tmp/bin/probe", "/tmp/bin2/probe"]);
    // Trailing-slash cwd does not produce a double slash.
    assert_eq!(c("/tmp/", "bin", "probe"), ["/tmp/bin/probe"]);
    // Absolute entries are used directly; relative entries join to cwd.
    assert_eq!(c("/tmp", "/x/bin:relative", "p"), ["/x/bin/p", "/tmp/relative/p"]);
    // Empty PATH entry -> cwd + '/' + program.
    assert_eq!(c("/tmp", "", "p"), ["/tmp/p"]);
    // Trailing-slash entry does not produce a double slash.
    assert_eq!(c("/tmp", "bin/", "p"), ["/tmp/bin/p"]);
    // Trailing empty entry behaves like an empty entry.
    assert_eq!(c("/tmp", "bin:", "p"), ["/tmp/bin/p", "/tmp/p"]);
}

#[test]
fn exec_search_order_and_error_kinds() {
    use std::cell::RefCell;
    // Order of candidates follows PATH order (spawn-runner.ts:154-160).
    let log: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let res = exec::exec_linux_target("probe", Some("/bin:/usr/bin"), "/tmp", |c| {
        log.borrow_mut().push(c.to_string());
        Err(ExecFailure::from_errno(libc::ENOENT))
    });
    assert_eq!(res.unwrap_err().code, "ENOENT");
    assert_eq!(res.unwrap_err().kind, FailureKind::Other);
    assert_eq!(*log.borrow(), vec!["/bin/probe", "/usr/bin/probe"]);
}

#[test]
fn exec_eacces_remembered_and_continues() {
    use std::cell::RefCell;
    // First EACCES is remembered; search continues; ENOENT elsewhere does not
    // override it (spawn-runner.ts:163-172).
    let log: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let res = exec::exec_linux_target("probe", Some("/a:/b:/c"), "/tmp", |c| {
        log.borrow_mut().push(c.to_string());
        match c {
            "/a/probe" => Err(ExecFailure::from_errno(libc::EACCES)),
            "/b/probe" => Err(ExecFailure::from_errno(libc::ENOENT)),
            _ => Err(ExecFailure::from_errno(libc::ENOENT)),
        }
    });
    assert_eq!(res.unwrap_err().code, "EACCES");
    assert_eq!(*log.borrow(), vec!["/a/probe", "/b/probe", "/c/probe"]);
}

#[test]
fn exec_other_error_stops_search() {
    use std::cell::RefCell;
    // Any code other than EACCES/ENOENT/ENOTDIR stops immediately.
    let log: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let res = exec::exec_linux_target("probe", Some("/a:/b"), "/tmp", |c| {
        log.borrow_mut().push(c.to_string());
        Err(ExecFailure::from_errno(libc::ELOOP))
    });
    assert_eq!(res.unwrap_err().code, "ELOOP");
    assert_eq!(res.unwrap_err().kind, FailureKind::Other);
    assert_eq!(*log.borrow(), vec!["/a/probe"]);
}

#[test]
fn exec_enotdir_skips_and_no_path_is_enotdir_like() {
    // ENOTDIR is skipped like ENOENT.
    let res = exec::exec_linux_target("probe", Some("/a"), "/tmp", |c| {
        assert_eq!(c, "/a/probe");
        Err(ExecFailure::from_errno(libc::ENOTDIR))
    });
    assert_eq!(res.unwrap_err().code, "ENOENT");
    // A program containing '/' is tried directly; its error propagates.
    let res = exec::exec_linux_target("/abs/probe", Some("/a"), "/tmp", |c| {
        assert_eq!(c, "/abs/probe");
        Err(ExecFailure::from_errno(libc::EACCES))
    });
    assert_eq!(res.unwrap_err().code, "EACCES");
    assert_eq!(res.unwrap_err().kind, FailureKind::Permission);
}

#[test]
fn exec_missing_path_key_uses_default() {
    // No PATH key in env -> '/usr/bin:/bin' (spawn-runner.ts:153).
    use std::cell::RefCell;
    let log: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let res = exec::exec_linux_target("probe", None, "/tmp", |c| {
        log.borrow_mut().push(c.to_string());
        Err(ExecFailure::from_errno(libc::ENOENT))
    });
    assert_eq!(res.unwrap_err().code, "ENOENT");
    assert_eq!(*log.borrow(), vec!["/usr/bin/probe", "/bin/probe"]);
}

// ---------------------------------------------------------------- envp order

#[test]
fn envp_order_array_index_keys_first() {
    let env = vec![
        ("Z".to_string(), "1".to_string()),
        ("2".to_string(), "2".to_string()),
        ("A".to_string(), "3".to_string()),
        ("10".to_string(), "4".to_string()),
        ("0".to_string(), "5".to_string()),
    ];
    // V8: canonical uint32 indices ascending first ("0","2","10"), then
    // document order ("Z","A").
    let order = exec::envp_order(&env);
    let keys: Vec<&str> = order.iter().map(|&i| env[i].0.as_str()).collect();
    assert_eq!(keys, vec!["0", "2", "10", "Z", "A"]);
}

#[test]
fn envp_order_non_canonical_indices_stay_in_document_order() {
    let env = vec![
        ("01".to_string(), "1".to_string()), // leading zero: string key
        ("4294967295".to_string(), "2".to_string()), // > max index: string key
        ("4294967294".to_string(), "3".to_string()), // max index
        ("abc".to_string(), "4".to_string()),
    ];
    let order = exec::envp_order(&env);
    let keys: Vec<&str> = order.iter().map(|&i| env[i].0.as_str()).collect();
    assert_eq!(keys, vec!["4294967294", "01", "4294967295", "abc"]);
}

#[test]
fn envp_order_all_string_keys_document_order() {
    let env = vec![
        ("B".to_string(), "1".to_string()),
        ("A".to_string(), "2".to_string()),
    ];
    let order = exec::envp_order(&env);
    assert_eq!(order, vec![0, 1]);
}

// ---------------------------------------------------------------- serialization

#[test]
fn startup_error_json_byte_exact() {
    // EACCES spawn shape (oracle case eacces-only).
    let e = StartupError::spawn("probe", "EACCES");
    assert_eq!(
        e.to_json(),
        "{\"type\":\"error\",\"error\":{\"name\":\"Error\",\"message\":\"spawn probe EACCES\",\"code\":\"EACCES\",\"syscall\":\"spawn probe\",\"path\":\"probe\"}}"
    );
    // ENOENT with path (oracle case cwd-missing).
    let e = StartupError::spawn("/x/probe", "ENOENT");
    assert_eq!(
        e.to_json(),
        "{\"type\":\"error\",\"error\":{\"name\":\"Error\",\"message\":\"spawn /x/probe ENOENT\",\"code\":\"ENOENT\",\"syscall\":\"spawn /x/probe\",\"path\":\"/x/probe\"}}"
    );
    // Plain error, no code/syscall/path.
    let e = StartupError::plain("boom");
    assert_eq!(
        e.to_json(),
        "{\"type\":\"error\",\"error\":{\"name\":\"Error\",\"message\":\"boom\"}}"
    );
    // FsError with path.
    let e = StartupError::fs(libc::ENOENT, "open", Some("/a/launch-request.json"));
    assert_eq!(
        e.to_json(),
        "{\"type\":\"error\",\"error\":{\"name\":\"Error\",\"message\":\"ENOENT: no such file or directory, open '/a/launch-request.json'\",\"code\":\"ENOENT\",\"syscall\":\"open\",\"path\":\"/a/launch-request.json\"}}"
    );
    // FsError without path (read-phase failure, linux-execve.ts:46-52).
    let e = StartupError::fs(libc::EISDIR, "read", None);
    assert_eq!(
        e.to_json(),
        "{\"type\":\"error\",\"error\":{\"name\":\"Error\",\"message\":\"EISDIR: illegal operation on a directory, read\",\"code\":\"EISDIR\",\"syscall\":\"read\"}}"
    );
}

#[test]
fn json_escape_rules() {
    let mut out = String::new();
    crate::error::json_escape(&mut out, "a\"b\\c\td\n\u{8}\u{c}\r");
    assert_eq!(out, "\"a\\\"b\\\\c\\td\\n\\b\\f\\r\"");
    // Control bytes below 0x20 -> \u00xx; everything else raw (incl. non-ASCII).
    let mut out = String::new();
    crate::error::json_escape(&mut out, "\u{1}\u{1f}ñ€");
    assert_eq!(out, "\"\\u0001\\u001fñ€\"");
    // 0x7f and above stay raw (JSON.stringify does not escape them).
    let mut out = String::new();
    crate::error::json_escape(&mut out, "\u{7f}\u{2028}");
    assert_eq!(out, "\"\u{7f}\u{2028}\"");
}

// ---------------------------------------------------------------- syntax error

#[test]
fn syntax_error_message_matches_v8() {
    // Oracle bad-json case: `{"cwd": /tmp` (node v24).
    let input = r#"{"cwd": /tmp"#;
    let err = serde_json::from_str::<Value>(input).unwrap_err();
    assert_eq!(
        protocol::syntax_error_message(input, &err),
        format!("Unexpected token '/', \"{input}\" is not valid JSON")
    );
    // Truncated input -> EOF form.
    let input = "{\"cwd\":";
    let err = serde_json::from_str::<Value>(input).unwrap_err();
    assert_eq!(
        protocol::syntax_error_message(input, &err),
        "Unexpected end of JSON input"
    );
}

// ---------------------------------------------------------------- errno table

#[test]
fn errno_codes_and_messages_match_node() {
    assert_eq!(crate::error::errno_code(libc::EACCES), "EACCES");
    assert_eq!(crate::error::errno_message(libc::EACCES), "permission denied");
    assert_eq!(crate::error::errno_code(libc::ENOENT), "ENOENT");
    assert_eq!(
        crate::error::errno_message(libc::ENOENT),
        "no such file or directory"
    );
    assert_eq!(crate::error::errno_code(libc::EEXIST), "EEXIST");
    // Node says "file already exists", not glibc's "file exists".
    assert_eq!(crate::error::errno_message(libc::EEXIST), "file already exists");
    assert_eq!(crate::error::errno_code(libc::ELOOP), "ELOOP");
    assert_eq!(
        crate::error::errno_message(libc::ELOOP),
        "too many symbolic links encountered"
    );
    // Exotic errnos are unobservable through the contract.
    assert_eq!(crate::error::errno_code(libc::EWOULDBLOCK), "EAGAIN");
    assert_eq!(crate::error::errno_code(10), "UNKNOWN");
    assert_eq!(crate::error::errno_message(10), "unknown error");
}

