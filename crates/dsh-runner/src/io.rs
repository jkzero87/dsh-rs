//! The IO primitives the runner flow needs: read/unlink of the launch
//! request, chdir/getcwd, descriptor preparation, execve with ENOEXEC
//! fallback, and the 0600 O_EXCL startup-error write. No unwrap on IO: every
//! failure becomes an errno or an io::Error the caller classifies.

use std::ffi::CString;
use std::io;

use crate::exec::{self, ExecFailure};
use crate::protocol::ValidRequest;
use crate::{errno, CONTROL_FD};

pub fn read_file(path: &str) -> Result<String, i32> {
    let c = cstring(path);
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC, 0) };
    if fd < 0 {
        return Err(errno());
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 65536];
    loop {
        let n = unsafe { libc::read(fd, tmp.as_mut_ptr() as *mut _, tmp.len()) };
        if n < 0 {
            let e = errno();
            unsafe { libc::close(fd) };
            if e == libc::EINTR {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n as usize]);
    }
    unsafe { libc::close(fd) };
    // Node readFileSync(path, 'utf8'): invalid UTF-8 becomes U+FFFD.
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn unlink_file(path: &str) -> Result<(), i32> {
    let c = cstring(path);
    if unsafe { libc::unlink(c.as_ptr()) } == 0 {
        Ok(())
    } else {
        Err(errno())
    }
}

pub fn chdir(path: &str) -> Result<(), i32> {
    let c = cstring(path);
    if unsafe { libc::chdir(c.as_ptr()) } == 0 {
        Ok(())
    } else {
        Err(errno())
    }
}

pub fn getcwd() -> Result<String, i32> {
    let mut cap = 4096usize;
    loop {
        let mut buf = vec![0u8; cap];
        let p =
            unsafe { libc::getcwd(buf.as_mut_ptr() as *mut libc::c_char, cap) };
        if p.is_null() {
            let e = errno();
            if e == libc::ERANGE && cap < (1 << 20) {
                cap *= 2;
                continue;
            }
            return Err(e);
        }
        let end = buf.iter().position(|b| *b == 0).unwrap_or(cap);
        return Ok(String::from_utf8_lossy(&buf[..end]).into_owned());
    }
}

/// chdir + PATH search + exec (spawn-runner.ts:191-201). On success the
/// process image is replaced, so Ok is unreachable in production.
pub fn chdir_and_exec(
    request: &ValidRequest,
    target_argv: &[String],
) -> Result<(), ExecFailure> {
    // host.chdir(request.cwd): failure reshapes as a spawn error.
    if let Err(e) = chdir(&request.cwd) {
        return Err(ExecFailure::from_errno(e));
    }
    // host.cwd(): the post-chdir cwd used for relative PATH joining.
    let cwd_after = match getcwd() {
        Ok(c) => c,
        Err(e) => return Err(ExecFailure::from_errno(e)),
    };
    let program = &target_argv[0];
    // request.env.PATH ?? '/usr/bin:/bin' (spawn-runner.ts:153): only a
    // missing PATH key falls back; an empty-string PATH searches cwd.
    let path_value = request
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str());
    exec::exec_linux_target(program, path_value, &cwd_after, |candidate| {
        exec_linux_file(candidate, target_argv, request)
    })
}

fn exec_linux_file(
    file: &str,
    argv: &[String],
    request: &ValidRequest,
) -> Result<(), ExecFailure> {
    match execve_prepared(file, argv, request) {
        Ok(()) => Ok(()), // unreachable
        Err(e) if e == libc::ENOEXEC => {
            // spawn-runner.ts:141-143: retry with /bin/sh, fd preparation
            // re-run inside the second attempt (idempotent).
            let mut sh_argv = vec!["/bin/sh".to_string(), file.to_string()];
            sh_argv.extend_from_slice(&argv[1..]);
            execve_prepared("/bin/sh", &sh_argv, request).map_err(ExecFailure::from_errno)
        }
        Err(e) => Err(ExecFailure::from_errno(e)),
    }
}

/// Descriptor preparation + execve (linux-execve.ts:63-90): clear FD_CLOEXEC
/// on 0,1,2 (+7 when control == "pipe"); clear O_NONBLOCK only on pipeFds;
/// execve with argv and exactly request.env (V8 key order), nothing inherited.
pub fn execve_prepared(
    file: &str,
    argv: &[String],
    request: &ValidRequest,
) -> Result<(), i32> {
    let descriptors: &[i32] =
        if request.control_pipe { &[0, 1, 2, CONTROL_FD][..] } else { &[0, 1, 2][..] };
    for &fd in descriptors {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD, 0) };
        if flags == -1 {
            return Err(errno());
        }
        if flags & libc::FD_CLOEXEC != 0
            && unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } == -1
        {
            return Err(errno());
        }
    }
    for &fd in &request.pipe_fds {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL, 0) };
        if flags == -1 {
            return Err(errno());
        }
        if flags & libc::O_NONBLOCK != 0
            && unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) } == -1
        {
            return Err(errno());
        }
    }
    let file_c = cstring(file);
    let mut argv_c: Vec<CString> = Vec::with_capacity(argv.len() + 1);
    for a in argv {
        argv_c.push(cstring(a));
    }
    let mut argv_ptrs: Vec<*const libc::c_char> =
        argv_c.iter().map(|c| c.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());
    let mut env_c: Vec<CString> = Vec::with_capacity(request.env.len() + 1);
    for &i in &exec::envp_order(&request.env) {
        let (k, v) = &request.env[i];
        env_c.push(cstring(&format!("{k}={v}")));
    }
    let mut envp_ptrs: Vec<*const libc::c_char> =
        env_c.iter().map(|c| c.as_ptr()).collect();
    envp_ptrs.push(std::ptr::null());
    // Start the target at the default disposition for SIGPIPE and SIGXFSZ.
    // Ignored dispositions survive execve: the Rust runtime starts every
    // program with SIGPIPE ignored, and SIGXFSZ can be inherited ignored
    // from the parent, so without this reset every command would inherit
    // them ignored (early-closing pipelines print "Broken pipe").
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        libc::signal(libc::SIGXFSZ, libc::SIG_DFL);
    }
    // execve replaces the image; on return it failed (linux-execve.ts:89).
    if unsafe { libc::execve(file_c.as_ptr(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr()) } != 0 {
        return Err(errno());
    }
    Ok(())
}

/// writeLinuxStartupError: O_CREAT|O_EXCL, mode 0600 (umask applies, exactly
/// like Node), full content, then close.
pub fn write_startup_error(path: &str, content: &str) -> io::Result<()> {
    let c = cstring(path);
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::from_raw_os_error(errno()));
    }
    let bytes = content.as_bytes();
    let mut written = 0;
    while written < bytes.len() {
        let n = unsafe {
            libc::write(
                fd,
                bytes[written..].as_ptr() as *const libc::c_void,
                bytes.len() - written,
            )
        };
        if n <= 0 {
            let e = if n < 0 { errno() } else { libc::EIO };
            unsafe { libc::close(fd) };
            if e == libc::EINTR {
                continue;
            }
            return Err(io::Error::from_raw_os_error(e));
        }
        written += n as usize;
    }
    unsafe { libc::close(fd) };
    Ok(())
}

/// Never panics: truncate at the first NUL (C string semantics; embedded NULs
/// are pathological for execve/envp anyway).
pub fn cstring(s: &str) -> CString {
    let bytes = s.as_bytes();
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let mut v = Vec::with_capacity(end + 1);
    v.extend_from_slice(&bytes[..end]);
    v.push(0);
    CString::from_vec_with_nul(v).unwrap_or_default()
}
