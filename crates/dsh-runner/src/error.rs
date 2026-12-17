//! Bounded Node-shaped startup errors (runner-protocol.ts serializeRunnerError,
//! spawn-runner.ts nodeSpawnError/asSpawnError) and the errno tables Node uses.
//! Error strings are Node's own (util.getSystemErrorMessage on this machine),
//! not glibc's: e.g. EEXIST is "file already exists", ELOOP is "too many
//! symbolic links encountered".

/// glibc errno number -> Node/libuv code name (linux-execve.ts getSystemErrorName).
pub fn errno_code(errno: i32) -> &'static str {
    match errno {
        1 => "EPERM",
        2 => "ENOENT",
        3 => "ESRCH",
        4 => "EINTR",
        5 => "EIO",
        6 => "ENXIO",
        7 => "E2BIG",
        8 => "ENOEXEC",
        9 => "EBADF",
        11 => "EAGAIN",
        12 => "ENOMEM",
        13 => "EACCES",
        14 => "EFAULT",
        16 => "EBUSY",
        17 => "EEXIST",
        18 => "EXDEV",
        19 => "ENODEV",
        20 => "ENOTDIR",
        21 => "EISDIR",
        22 => "EINVAL",
        23 => "ENFILE",
        24 => "EMFILE",
        25 => "ENOTTY",
        26 => "ETXTBSY",
        27 => "EFBIG",
        28 => "ENOSPC",
        29 => "ESPIPE",
        30 => "EROFS",
        31 => "EMLINK",
        32 => "EPIPE",
        34 => "ERANGE",
        36 => "ENAMETOOLONG",
        38 => "ENOSYS",
        39 => "ENOTEMPTY",
        40 => "ELOOP",
        // Exotic errnos are not observable through the runner contract; Node
        // itself has no name for several of them ("Unknown system error N").
        _ => "UNKNOWN",
    }
}

/// glibc errno number -> Node/libuv detail string (the only consumer is the
/// consume-phase FsError message "<CODE>: <detail>, <syscall> '<path>'").
pub fn errno_message(errno: i32) -> &'static str {
    match errno {
        1 => "operation not permitted",
        2 => "no such file or directory",
        3 => "no such process",
        4 => "interrupted system call",
        5 => "i/o error",
        6 => "no such device or address",
        7 => "argument list too long",
        8 => "exec format error",
        9 => "bad file descriptor",
        11 => "resource temporarily unavailable",
        12 => "not enough memory",
        13 => "permission denied",
        14 => "bad address in system call argument",
        16 => "resource busy or locked",
        17 => "file already exists",
        18 => "cross-device link not permitted",
        19 => "no such device",
        20 => "not a directory",
        21 => "illegal operation on a directory",
        22 => "invalid argument",
        23 => "file table overflow",
        24 => "too many open files",
        25 => "inappropriate ioctl for device",
        26 => "text file is busy",
        27 => "file too large",
        28 => "no space left on device",
        29 => "invalid seek",
        30 => "read-only file system",
        31 => "too many links",
        32 => "broken pipe",
        34 => "result too large",
        36 => "name too long",
        38 => "function not implemented",
        39 => "directory not empty",
        40 => "too many symbolic links encountered",
        _ => "unknown error",
    }
}

/// One bounded cross-process error record (SerializedRunnerError): key order
/// name, message, code, syscall, path; trailing three included only when set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupError {
    pub name: &'static str,
    pub message: String,
    pub code: Option<String>,
    pub syscall: Option<String>,
    pub path: Option<String>,
}

impl StartupError {
    /// Plain Error with message only (parseRunnerTargetArgv, invalid request).
    pub fn plain(message: &str) -> Self {
        StartupError {
            name: "Error",
            message: message.to_string(),
            code: None,
            syscall: None,
            path: None,
        }
    }

    /// SyntaxError with message only (JSON.parse failure in the consume phase).
    pub fn syntax(message: &str) -> Self {
        StartupError {
            name: "SyntaxError",
            message: message.to_string(),
            code: None,
            syscall: None,
            path: None,
        }
    }

    /// asSpawnError reshape of any coded failure (spawn-runner.ts:95-111,
    /// nodeSpawnError): name Error, message "spawn <program> <CODE>",
    /// syscall "spawn <program>", path <program>.
    pub fn spawn(program: &str, code: &str) -> Self {
        StartupError {
            name: "Error",
            message: format!("spawn {program} {code}"),
            code: Some(code.to_string()),
            syscall: Some(format!("spawn {program}")),
            path: Some(program.to_string()),
        }
    }

    /// Consume-phase FsError (linux-execve.ts systemError): "<CODE>: <detail>,
    /// <syscall> '<path>'" with path included only when the failure had one
    /// (a failed read() carries no path, matching Node).
    pub fn fs(errno: i32, syscall: &str, path: Option<&str>) -> Self {
        let subject = match path {
            Some(path) => format!("{syscall} '{path}'"),
            None => syscall.to_string(),
        };
        StartupError {
            name: "Error",
            message: format!(
                "{}: {}, {subject}",
                errno_code(errno),
                errno_message(errno)
            ),
            code: Some(errno_code(errno).to_string()),
            syscall: Some(syscall.to_string()),
            path: path.map(str::to_string),
        }
    }

    /// {"type":"error","error":{...}} with JSON.stringify-compatible escaping
    /// (writeLinuxStartupError does JSON.stringify on this exact shape).
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(self.message.len() + 96);
        out.push_str("{\"type\":\"error\",\"error\":{\"name\":");
        json_escape(&mut out, self.name);
        out.push_str(",\"message\":");
        json_escape(&mut out, &self.message);
        if let Some(code) = &self.code {
            out.push_str(",\"code\":");
            json_escape(&mut out, code);
        }
        if let Some(syscall) = &self.syscall {
            out.push_str(",\"syscall\":");
            json_escape(&mut out, syscall);
        }
        if let Some(path) = &self.path {
            out.push_str(",\"path\":");
            json_escape(&mut out, path);
        }
        out.push_str("}}");
        out
    }
}

/// JSON.stringify-compatible escaping: quote, backslash and control bytes only;
/// everything else (including non-ASCII) stays raw.
pub fn json_escape(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                out.push_str("\\u00");
                out.push(HEX[(c as u32 >> 4) as usize] as char);
                out.push(HEX[(c as u32 & 0xf) as usize] as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

const HEX: &[u8; 16] = b"0123456789abcdef";
