//! The HTTP side of one model call: POST a request body to Basalt's
//! `/chat/completions` and stream the SSE reply into [`StreamParser`].
//!
//! Piece 8, step 8: moved out of the `dsh-llm-call` binary unchanged, so the
//! agent crate can drive the same live client. HTTP/1.1 over std::net::
//! TcpStream; the API key is read from ~/.config/llama/api_key and is never
//! printed or written anywhere.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Instant;

use crate::{StreamParser, Turn};

const READ_BUF: usize = 16 * 1024;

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
}

fn fail(message: impl Into<String>) -> Failure {
    Failure {
        message: message.into(),
        status_line: String::new(),
        excerpt: String::new(),
    }
}

/// POST `body` to `{base_url}/chat/completions` with the API key from
/// ~/.config/llama/api_key, stream the reply into a [`StreamParser`] and
/// return the parsed [`Turn`] with the call's status and timing.
pub fn call(body: &[u8], base_url: &str) -> Result<(Turn, Stats), Failure> {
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
        .map_err(|e| fail(format!("connecting to {authority}: {e}")))?;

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
        .map_err(|e| fail(format!("sending request: {e}")))?;

    let mut reader = SocketReader::new(stream);
    let status_line = String::from_utf8_lossy(&reader.read_line()?).into_owned();
    let mut status_words = status_line.split_whitespace();
    let _version = status_words
        .next()
        .ok_or_else(|| fail("response has no status line"))?;
    let status_code: u16 = status_words
        .next()
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| fail(format!("malformed status line: {status_line}")))?;

    let mut chunked = false;
    loop {
        let line = reader.read_line()?;
        if line.is_empty() {
            break;
        }
        let Ok(line) = std::str::from_utf8(&line) else {
            return Err(fail("header line is not valid UTF-8"));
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
        let mut excerpt = Vec::new();
        while excerpt.len() < 2000 {
            if !reader.fill()? {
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
        });
    }

    let mut parser = StreamParser::new();
    let mut body_bytes = 0usize;
    let mut first_body: Option<Instant> = None;

    if chunked {
        loop {
            let size_line = reader.read_line()?;
            let size_text = std::str::from_utf8(&size_line)
                .map_err(|e| fail(format!("invalid chunk size line: {e}")))?;
            // Chunk extensions after ';' are ignored.
            let size_text = size_text.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_text, 16)
                .map_err(|e| fail(format!("invalid chunk size {size_text:?}: {e}")))?;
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
            if first_body.is_none() {
                first_body = Some(Instant::now());
            }
            parser
                .feed(&data)
                .map_err(|e| fail(format!("parser: {e}")))?;
            body_bytes += data.len();
            // Every chunk's data is followed by CRLF.
            let _crlf = reader
                .read_exact(2)
                .map_err(|e| fail(format!("chunk data not followed by CRLF: {}", e.message)))?;
        }
    } else {
        // Read until EOF, feeding each piece into the parser as it arrives.
        while reader.fill()? {
            let data = std::mem::take(&mut reader.pending);
            if first_body.is_none() {
                first_body = Some(Instant::now());
            }
            parser
                .feed(&data)
                .map_err(|e| fail(format!("parser: {e}")))?;
            body_bytes += data.len();
        }
    }

    let turn = parser.finish().map_err(|e| fail(format!("parser: {e}")))?;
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
struct SocketReader {
    stream: TcpStream,
    pending: Vec<u8>,
    eof: bool,
}

impl SocketReader {
    fn new(stream: TcpStream) -> Self {
        SocketReader {
            stream,
            pending: Vec::new(),
            eof: false,
        }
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
                Err(e) => return Err(fail(format!("reading response: {e}"))),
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
                    return Err(fail("connection closed mid-line"));
                }
                return Ok(std::mem::take(&mut self.pending));
            }
        }
    }

    /// Read exactly n bytes (used for chunked data and the CRLF after it).
    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, Failure> {
        while self.pending.len() < n {
            if !self.fill()? {
                return Err(fail(format!(
                    "connection closed mid-body (wanted {n} bytes)"
                )));
            }
        }
        Ok(self.pending.drain(..n).collect())
    }
}
