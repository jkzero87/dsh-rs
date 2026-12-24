//! The HTTP side of one model call: POST a request body to Basalt's
//! `/chat/completions` and stream the SSE reply into [`StreamParser`].
//!
//! Piece 8, step 8: moved out of the `dsh-llm-call` binary unchanged, so the
//! agent crate can drive the same live client. HTTP/1.1 over std::net::
//! TcpStream; the API key is read from ~/.config/llama/api_key and is never
//! printed or written anywhere.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::{DeltaHook, StreamParser, Turn};

const READ_BUF: usize = 16 * 1024;

/// Piece 10 step 1: how long one socket read blocks before the interrupt
/// flag is checked. A live call polls the flag in slices of this length, so
/// a stop lands within one slice of being noticed.
const POLL_SLICE: Duration = Duration::from_millis(50);

/// The failure message of a call stopped by its interrupt flag.
pub const INTERRUPTED_MESSAGE: &str = "interrupted: the model connection was closed";

/// Status and timing of one completed call.
pub struct Stats {
    /// The response status line, e.g. "HTTP/1.1 200 OK".
    pub status_line: String,
    /// Milliseconds from connect to the first body byte; None if the body
    /// was empty.
    pub first_body_ms: Option<f64>,
    /// Milliseconds from connect to the end of the stream.
    pub total_ms: f64,
    /// Bytes of response body fed to the parser.
    pub body_bytes: usize,
}

/// A call that did not produce a turn. `message` is what the caller shows;
/// when the server answered with a non-200 status, `status_line` and
/// `excerpt` (the first 2000 bytes of the body) carry what was received.
pub struct Failure {
    pub message: String,
    pub status_line: String,
    pub excerpt: String,
    /// Piece 9d: whether the caller may retry the call. True for connect,
    /// send and read errors, a connection closed early, parser errors and
    /// the transient HTTP statuses (408, 429, 500, 502, 503, 504); false
    /// for a bad base url, a missing API key or HOME, an interrupted call
    /// and every other status.
    pub retryable: bool,
}

fn fail(message: impl Into<String>) -> Failure {
    Failure {
        message: message.into(),
        status_line: String::new(),
        excerpt: String::new(),
        retryable: false,
    }
}

/// A failure the caller may retry (piece 9d): connect, send and read
/// errors, a connection closed early, parser errors, transport framing.
fn fail_retryable(message: impl Into<String>) -> Failure {
    Failure {
        message: message.into(),
        status_line: String::new(),
        excerpt: String::new(),
        retryable: true,
    }
}

/// A parser error turned into the Failure the caller sees. When the parser
/// ended on a server error chunk it kept the chunk's message and code in
/// `server_error`: the message is "the model server: " plus the chunk's
/// message, and the call is retryable only for the transient codes. Any
/// other parser error stays a retryable parser failure, as before.
fn parser_failure(parser: &StreamParser, e: String) -> Failure {
    match &parser.server_error {
        Some(err) => Failure {
            message: format!("the model server: {}", err.message),
            status_line: String::new(),
            excerpt: String::new(),
            retryable: matches!(err.code, 408 | 429 | 500 | 502 | 503 | 504),
        },
        None => fail_retryable(format!("parser: {e}")),
    }
}

/// POST `body` to `{base_url}/chat/completions` with the API key from
/// ~/.config/llama/api_key, stream the reply into a [`StreamParser`] and
/// return the parsed [`Turn`] with the call's status and timing.
pub fn call(body: &[u8], base_url: &str) -> Result<(Turn, Stats), Failure> {
    call_inner(body, base_url, None)
}

/// Piece 10 step 1: the live call. Same as [`call`], plus the session's
/// interrupt flag and the parser's delta hook. When the flag is set, the
/// socket is dropped (the server stops generating) within one poll slice
/// and the call fails with [`INTERRUPTED_MESSAGE`]. Every parsed text piece
/// is reported to the hook as it lands; tool names once, when their block
/// opens.
pub fn call_live(
    body: &[u8],
    base_url: &str,
    interrupted: &AtomicBool,
    delta_hook: DeltaHook,
) -> Result<(Turn, Stats), Failure> {
    call_inner(body, base_url, Some((interrupted, delta_hook)))
}

/// The shared body of [`call`] and [`call_live`]. `live` carries the
/// interrupt flag and the delta hook; `None` is the piece 8 step 8 path,
/// byte-for-byte unchanged.
fn call_inner(
    body: &[u8],
    base_url: &str,
    live: Option<(&AtomicBool, DeltaHook)>,
) -> Result<(Turn, Stats), Failure> {
    // Only http:// is supported.
    let Some(rest) = base_url.strip_prefix("http://") else {
        return Err(fail(format!(
            "only http:// is supported as --base-url, got: {base_url}"
        )));
    };
    let (authority, path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(fail(format!("--base-url has no host: {base_url}")));
    }
    let path = format!("{}/chat/completions", path.trim_end_matches('/'));

    // API key: read and trimmed; never printed or written anywhere.
    let api_key = std::fs::read_to_string(api_key_path()?)
        .map_err(|e| fail(format!("reading ~/.config/llama/api_key: {e}")))?
        .trim()
        .to_string();

    let started = Instant::now();
    let mut stream = TcpStream::connect(authority)
        .map_err(|e| fail_retryable(format!("connecting to {authority}: {e}")))?;

    let head = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {authority}\r\n\
         Authorization: Bearer {api_key}\r\n\
         Content-Type: application/json\r\n\
         Accept: text/event-stream\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n",
        body.len()
    );
    let mut request = Vec::with_capacity(head.len() + body.len());
    request.extend_from_slice(head.as_bytes());
    request.extend_from_slice(body);
    stream
        .write_all(&request)
        .map_err(|e| fail_retryable(format!("sending request: {e}")))?;

    let (interrupted, delta_hook) = match live {
        Some((flag, hook)) => (Some(flag), Some(hook)),
        None => (None, None),
    };
    let mut reader = match interrupted {
        Some(flag) => SocketReader::new_live(stream, flag)?,
        None => SocketReader::new(stream),
    };
    let status_line = String::from_utf8_lossy(&reader.read_line()?).into_owned();
    let mut status_words = status_line.split_whitespace();
    let _version = status_words
        .next()
        .ok_or_else(|| fail_retryable("response has no status line"))?;
    let status_code: u16 = status_words
        .next()
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| fail_retryable(format!("malformed status line: {status_line}")))?;

    let mut chunked = false;
    loop {
        let line = reader.read_line()?;
        if line.is_empty() {
            break;
        }
        let Ok(line) = std::str::from_utf8(&line) else {
            return Err(fail_retryable("header line is not valid UTF-8"));
        };
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        }
    }

    if status_code != 200 {
        // The caller shows the status line and the first 2000 bytes.
        // Piece 9d: the transient statuses are retryable; every other one
        // ends the turn.
        let retryable = matches!(status_code, 408 | 429 | 500 | 502 | 503 | 504);
        let mut excerpt = Vec::new();
        // Drain what the header reads already buffered first: when the
        // server's body rode in the same segment as the headers, `fill`
        // only reports the end of the stream, and the buffered bytes are
        // the excerpt.
        loop {
            if excerpt.len() >= 2000 {
                break;
            }
            if reader.pending.is_empty() && !reader.fill()? {
                break;
            }
            excerpt.extend_from_slice(&reader.pending);
            reader.pending.clear();
        }
        excerpt.truncate(2000);
        return Err(Failure {
            message: format!("server returned {status_line}"),
            status_line,
            excerpt: String::from_utf8_lossy(&excerpt).into_owned(),
            retryable,
        });
    }

    let mut parser = StreamParser::new();
    if let Some(hook) = delta_hook {
        parser.set_delta_hook(hook);
    }
    let mut body_bytes = 0usize;
    let mut first_body: Option<Instant> = None;

    if chunked {
        loop {
            let size_line = reader.read_line()?;
            let size_text = std::str::from_utf8(&size_line)
                .map_err(|e| fail_retryable(format!("invalid chunk size line: {e}")))?;
            // Chunk extensions after ';' are ignored.
            let size_text = size_text.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_text, 16)
                .map_err(|e| fail_retryable(format!("invalid chunk size {size_text:?}: {e}")))?;
            if size == 0 {
                // Trailers, up to the terminating empty line, are ignored.
                while let Ok(line) = reader.read_line() {
                    if line.is_empty() {
                        break;
                    }
                }
                break;
            }
            let data = reader.read_exact(size)?;
            // Piece 10 step 1: the flag at every chunk boundary. The poll
            // slice in [`SocketReader::fill`] only fires when a read times
            // out; a stream that never pauses that long would starve it, so
            // a stop landing mid-generation is noticed within one chunk —
            // and this error drops the connection, which stops the server
            // generating.
            if let Some(flag) = interrupted {
                if flag.load(Ordering::SeqCst) {
                    return Err(fail(INTERRUPTED_MESSAGE));
                }
            }
            if first_body.is_none() {
                first_body = Some(Instant::now());
            }
            if let Err(e) = parser.feed(&data) {
                return Err(parser_failure(&parser, e));
            }
            body_bytes += data.len();
            // Every chunk's data is followed by CRLF.
            // The inner failure keeps its retryable: an interrupted read
            // stays unretryable even wrapped in the framing message.
            let _crlf = reader.read_exact(2).map_err(|e| {
                let message = format!("chunk data not followed by CRLF: {}", e.message);
                if e.retryable {
                    fail_retryable(message)
                } else {
                    fail(message)
                }
            })?;
        }
    } else {
        // Read until EOF, feeding each piece into the parser as it arrives.
        // The header read can pull body bytes into `pending` when the head
        // and the body share a segment: drain `pending` before every socket
        // wait, so a read-ahead piece feeds the parser at once instead of
        // waiting for the next socket read or the end of the connection.
        // `pending` is drained before each fill, so a fill that reports EOF
        // cannot leave a tail — the finish reason and the usage chunk —
        // behind.
        loop {
            if reader.pending.is_empty() && !reader.fill()? {
                break;
            }
            let data = std::mem::take(&mut reader.pending);
            // The chunk-boundary check above, for the unchunked path.
            if let Some(flag) = interrupted {
                if flag.load(Ordering::SeqCst) {
                    return Err(fail(INTERRUPTED_MESSAGE));
                }
            }
            if first_body.is_none() {
                first_body = Some(Instant::now());
            }
            if let Err(e) = parser.feed(&data) {
                return Err(parser_failure(&parser, e));
            }
            body_bytes += data.len();
        }
    }

    let turn = match parser.finish() {
        Ok(turn) => turn,
        Err(e) => return Err(parser_failure(&parser, e)),
    };
    let stats = Stats {
        status_line,
        first_body_ms: first_body.map(|t| (t - started).as_secs_f64() * 1000.0),
        total_ms: started.elapsed().as_secs_f64() * 1000.0,
        body_bytes,
    };
    Ok((turn, stats))
}

fn api_key_path() -> Result<std::path::PathBuf, Failure> {
    let home = std::env::var("HOME")
        .map_err(|_| fail("HOME is not set; cannot find ~/.config/llama/api_key"))?;
    Ok(std::path::PathBuf::from(home).join(".config/llama/api_key"))
}

/// Buffered reader over the socket: headers and chunked lines are consumed
/// from `pending`; body pieces are handed on as soon as they arrive.
struct SocketReader<'a> {
    stream: TcpStream,
    pending: Vec<u8>,
    eof: bool,
    /// Piece 10 step 1: the session's interrupt flag. `Some` makes the
    /// reader poll the socket in [`POLL_SLICE`] slices so a stop can end
    /// the call mid-stream; `None` blocks on reads as before.
    interrupted: Option<&'a AtomicBool>,
}

impl<'a> SocketReader<'a> {
    fn new(stream: TcpStream) -> Self {
        SocketReader {
            stream,
            pending: Vec::new(),
            eof: false,
            interrupted: None,
        }
    }

    /// The live reader: poll the socket so the interrupt flag can be
    /// checked between reads.
    fn new_live(stream: TcpStream, interrupted: &'a AtomicBool) -> Result<Self, Failure> {
        stream
            .set_read_timeout(Some(POLL_SLICE))
            .map_err(|e| fail_retryable(format!("setting read timeout: {e}")))?;
        Ok(SocketReader {
            stream,
            pending: Vec::new(),
            eof: false,
            interrupted: Some(interrupted),
        })
    }

    /// One socket read into `pending`. Ok(false) means EOF.
    fn fill(&mut self) -> Result<bool, Failure> {
        if self.eof {
            return Ok(false);
        }
        let mut buf = [0u8; READ_BUF];
        loop {
            match self.stream.read(&mut buf) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(false);
                }
                Ok(n) => {
                    self.pending.extend_from_slice(&buf[..n]);
                    return Ok(true);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                // A poll slice expired. With a stop flag, check it: when it
                // is set the connection is dropped with this reader (the
                // error unwinds the call), so the server stops generating.
                Err(e)
                    if self.interrupted.is_some()
                        && (e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut) =>
                {
                    if self.interrupted.unwrap().load(Ordering::SeqCst) {
                        self.eof = true;
                        return Err(fail(INTERRUPTED_MESSAGE));
                    }
                    continue;
                }
                Err(e) => return Err(fail_retryable(format!("reading response: {e}"))),
            }
        }
    }

    /// The next "\r\n"-terminated line (terminator consumed). At EOF, a final
    /// line without terminator is returned as is.
    fn read_line(&mut self) -> Result<Vec<u8>, Failure> {
        loop {
            if let Some(pos) = self.pending.windows(2).position(|w| w == b"\r\n") {
                let line = self.pending.drain(..pos).collect();
                self.pending.drain(..2);
                return Ok(line);
            }
            if !self.fill()? {
                if self.pending.is_empty() {
                    return Err(fail_retryable("connection closed mid-line"));
                }
                return Ok(std::mem::take(&mut self.pending));
            }
        }
    }

    /// Read exactly n bytes (used for chunked data and the CRLF after it).
    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, Failure> {
        while self.pending.len() < n {
            if !self.fill()? {
                return Err(fail_retryable(format!(
                    "connection closed mid-body (wanted {n} bytes)"
                )));
            }
        }
        Ok(self.pending.drain(..n).collect())
    }
}
