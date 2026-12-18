//! Minimal live client for dsh-llm: POST one recorded dsh request to Basalt
//! and parse the streamed reply with the incremental StreamParser.
//!
//! Piece 6, step 3. HTTP/1.1 over std::net::TcpStream; serde_json is the only
//! dependency. The API key is read from ~/.config/llama/api_key and is never
//! printed or written anywhere.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Instant;

use dsh_llm::StreamParser;

const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8094/v1";
const READ_BUF: usize = 16 * 1024;

fn main() {
    if let Err(e) = run() {
        eprintln!("dsh-llm-call: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let (request_file, base_url) = parse_args()?;
    let body = std::fs::read(&request_file)
        .map_err(|e| format!("reading {request_file}: {e}"))?;

    // Only http:// is supported.
    let Some(rest) = base_url.strip_prefix("http://") else {
        return Err(format!(
            "only http:// is supported as --base-url, got: {base_url}"
        ));
    };
    let (authority, path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(format!("--base-url has no host: {base_url}"));
    }
    let path = format!("{}/chat/completions", path.trim_end_matches('/'));

    // API key: read and trimmed; never printed or written anywhere.
    let api_key = std::fs::read_to_string(api_key_path()?)
        .map_err(|e| format!("reading ~/.config/llama/api_key: {e}"))?
        .trim()
        .to_string();

    let started = Instant::now();
    let mut stream =
        TcpStream::connect(authority).map_err(|e| format!("connecting to {authority}: {e}"))?;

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
    request.extend_from_slice(&body);
    stream
        .write_all(&request)
        .map_err(|e| format!("sending request: {e}"))?;

    let mut reader = SocketReader::new(stream);
    let status_line = String::from_utf8_lossy(&reader.read_line()?).into_owned();
    let mut status_words = status_line.split_whitespace();
    let _version = status_words
        .next()
        .ok_or_else(|| "response has no status line".to_string())?;
    let status_code: u16 = status_words
        .next()
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| format!("malformed status line: {status_line}"))?;

    let mut chunked = false;
    loop {
        let line = reader.read_line()?;
        if line.is_empty() {
            break;
        }
        let Ok(line) = std::str::from_utf8(&line) else {
            return Err("header line is not valid UTF-8".to_string());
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
        // Print the status line and the first 2000 bytes of the body, exit 1.
        let mut excerpt = Vec::new();
        while excerpt.len() < 2000 {
            if !reader.fill()? {
                break;
            }
            excerpt.extend_from_slice(&reader.pending);
            reader.pending.clear();
        }
        excerpt.truncate(2000);
        println!("status: {status_line}");
        println!("{}", String::from_utf8_lossy(&excerpt));
        return Err(format!("server returned {status_line}"));
    }

    let mut parser = StreamParser::new();
    let mut body_bytes = 0usize;
    let mut first_body: Option<Instant> = None;

    if chunked {
        loop {
            let size_line = reader.read_line()?;
            let size_text = std::str::from_utf8(&size_line)
                .map_err(|e| format!("invalid chunk size line: {e}"))?;
            // Chunk extensions after ';' are ignored.
            let size_text = size_text.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_text, 16)
                .map_err(|e| format!("invalid chunk size {size_text:?}: {e}"))?;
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
                .map_err(|e| format!("parser: {e}"))?;
            body_bytes += data.len();
            // Every chunk's data is followed by CRLF.
            let _crlf = reader
                .read_exact(2)
                .map_err(|e| format!("chunk data not followed by CRLF: {e}"))?;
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
                .map_err(|e| format!("parser: {e}"))?;
            body_bytes += data.len();
        }
    }

    let turn = parser.finish().map_err(|e| format!("parser: {e}"))?;
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    let first_ms = first_body.map(|t| (t - started).as_secs_f64() * 1000.0);

    println!("status: {status_line}");
    match first_ms {
        Some(ms) => println!("first-body-byte-ms: {ms:.1}"),
        None => println!("first-body-byte-ms: (never)"),
    }
    println!("total-ms: {total_ms:.1}");
    println!("body-bytes: {body_bytes}");
    println!(
        "{}",
        serde_json::to_string_pretty(&turn.turn_to_json())
            .map_err(|e| format!("rendering turn: {e}"))?
    );
    Ok(())
}

fn parse_args() -> Result<(String, String), String> {
    let mut args = std::env::args().skip(1);
    let mut request_file: Option<String> = None;
    let mut base_url = DEFAULT_BASE_URL.to_string();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--request" | "--base-url" => {
                let Some(value) = args.next() else {
                    return Err(format!("{arg} needs a value"));
                };
                if arg == "--request" {
                    request_file = Some(value);
                } else {
                    base_url = value;
                }
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let request_file = request_file.ok_or("--request FILE is required".to_string())?;
    Ok((request_file, base_url))
}

fn api_key_path() -> Result<std::path::PathBuf, String> {
    let home = std::env::var("HOME").map_err(|_| {
        "HOME is not set; cannot find ~/.config/llama/api_key".to_string()
    })?;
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
    fn fill(&mut self) -> Result<bool, String> {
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
                Err(e) => return Err(format!("reading response: {e}")),
            }
        }
    }

    /// The next "\r\n"-terminated line (terminator consumed). At EOF, a final
    /// line without terminator is returned as is.
    fn read_line(&mut self) -> Result<Vec<u8>, String> {
        loop {
            if let Some(pos) = self.pending.windows(2).position(|w| w == b"\r\n") {
                let line = self.pending.drain(..pos).collect();
                self.pending.drain(..2);
                return Ok(line);
            }
            if !self.fill()? {
                if self.pending.is_empty() {
                    return Err("connection closed mid-line".to_string());
                }
                return Ok(std::mem::take(&mut self.pending));
            }
        }
    }

    /// Read exactly n bytes (used for chunked data and the CRLF after it).
    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, String> {
        while self.pending.len() < n {
            if !self.fill()? {
                return Err(format!("connection closed mid-body (wanted {n} bytes)"));
            }
        }
        Ok(self.pending.drain(..n).collect())
    }
}