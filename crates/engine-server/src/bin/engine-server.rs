//! E4c-2: the HTTP server in front of the E4c-1 driver.
//!
//! One dedicated thread owns the [`Driver`] and serves one request at a time
//! from a queue. Each HTTP request gets its SSE pieces through a bounded
//! channel and every piece is written as it lands (no buffering): the driver
//! thread blocks on `blocking_send`, and when the client is gone the channel
//! send fails, the sink returns false, and the driver cancels the run itself
//! (BSTOP, drain, PFREE — the cancel path inside [`Driver::chat_stream`]; no
//! watchdog thread).
//!
//! Routes: POST /v1/chat/completions with stream=true; a Bearer key check
//! (401 on a wrong key, the key is never logged); anything else 404;
//! stream=false answers 400 with a JSON error for now. The SSE headers are
//! Basalt's `_sse` ones: Content-Type text/event-stream, Cache-Control
//! no-cache, X-Accel-Buffering no.
//!
//! Usage:
//!   engine-server --listen HOST:PORT --api-key-file PATH --model-name NAME
//!                -- ENGINE_CMD [ENGINE_ARGS...]

use engine_server::Driver;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::convert::Infallible;
use std::fs;
use std::io::{self, Write as _};
use std::pin::Pin;
use std::process::exit;
use std::sync::mpsc;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::net::TcpListener;
use tokio::sync::mpsc as tmc;

/// A request body larger than this is rejected with 413. The largest recorded
/// request is 0.4 MB; the limit only guards against a runaway client.
const BODY_LIMIT: usize = 64 * 1024 * 1024;
/// The bounded channel between the driver thread and one response body.
const PIECE_QUEUE: usize = 64;

struct Config {
    listen: String,
    api_key_file: String,
    model_name: String,
    engine_cmd: Vec<String>,
}

struct State {
    key: String,
    model_name: String,
    jobs: mpsc::Sender<Job>,
}

/// One chat request on its way to the driver thread.
struct Job {
    request: Value,
    pieces: tmc::Sender<Bytes>,
}

/// The response body: the SSE pieces as the driver thread produces them. The
/// body ends when the driver drops the sender (the run closed, or the client
/// is gone and the driver cancelled it).
struct ChanBody {
    rx: tmc::Receiver<Bytes>,
}

/// The response body of a handler: either a streaming channel or one fixed
/// block (the JSON errors), so every branch returns one response type.
enum RespBody {
    Chan(ChanBody),
    Full(Bytes, bool),
}

impl Body for ChanBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.get_mut()
            .rx
            .poll_recv(cx)
            .map(|item| item.map(|piece| Ok(Frame::data(piece))))
    }

    fn is_end_stream(&self) -> bool {
        false
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::new()
    }
}

impl Body for RespBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.get_mut() {
            RespBody::Chan(chan) => chan
                .rx
                .poll_recv(cx)
                .map(|item| item.map(|piece| Ok(Frame::data(piece)))),
            RespBody::Full(bytes, done) => {
                if *done {
                    Poll::Ready(None)
                } else {
                    *done = true;
                    Poll::Ready(Some(Ok(Frame::data(bytes.clone()))))
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            RespBody::Chan(_) => false,
            RespBody::Full(_, done) => *done,
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            RespBody::Chan(_) => SizeHint::new(),
            RespBody::Full(bytes, _) => {
                let mut hint = SizeHint::new();
                hint.set_exact(bytes.len() as u64);
                hint
            }
        }
    }
}

fn main() {
    let config = parse_args(&std::env::args().skip(1).collect::<Vec<_>>());
    let key = fs::read_to_string(&config.api_key_file).unwrap_or_else(|e| {
        eprintln!("engine-server: cannot read {}: {e}", config.api_key_file);
        exit(2);
    });
    let key = key.trim().to_string();
    if key.is_empty() {
        eprintln!("engine-server: the key file is empty");
        exit(2);
    }

    // The driver thread owns the Driver; it starts the engine and reports
    // back before the listener goes up, so a failed engine start is a failed
    // startup, not a 500 on the first request.
    let (job_tx, job_rx) = mpsc::channel::<Job>();
    let (ready_tx, ready_rx) = mpsc::channel::<io::Result<()>>();
    std::thread::Builder::new()
        .name("driver".to_string())
        .spawn(move || driver_loop(config.engine_cmd, job_rx, ready_tx))
        .expect("cannot spawn the driver thread");
    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            eprintln!("engine-server: the engine failed to start: {e}");
            exit(1);
        }
        Err(_) => {
            eprintln!("engine-server: the driver thread died before becoming ready");
            exit(1);
        }
    }

    let state = Arc::new(State {
        key,
        model_name: config.model_name,
        jobs: job_tx,
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("cannot build the tokio runtime");
    if let Err(e) = runtime.block_on(serve(config.listen, state)) {
        eprintln!("engine-server: {e}");
        exit(1);
    }
}

/// The driver thread: own the Driver, serve one request at a time from the
/// queue. Every SSE piece goes to the request's bounded channel with
/// `blocking_send`; a failed send means the client is gone, the sink returns
/// false, and the driver cancels the run itself (the cancel path inside
/// chat_stream: BSTOP, drain to the cancelled BDONE, PFREE).
fn driver_loop(
    engine_cmd: Vec<String>,
    job_rx: mpsc::Receiver<Job>,
    ready: mpsc::Sender<io::Result<()>>,
) {
    let driver = match Driver::spawn(&engine_cmd) {
        Ok(driver) => driver,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let mut driver = driver;
    for job in job_rx {
        let Job { request, pieces } = job;
        let result = driver.chat_stream(&request, &mut |piece: &[u8]| {
            pieces.blocking_send(Bytes::copy_from_slice(piece)).is_ok()
        });
        if let Err(e) = result {
            eprintln!("engine-server: chat failed: {e}");
            for line in driver.engine_stderr() {
                eprintln!("engine: {line}");
            }
        }
        // `pieces` drops here: the response body ends, however it ended.
    }
}

async fn serve(listen: String, state: Arc<State>) -> io::Result<()> {
    let listener = TcpListener::bind(&listen).await?;
    println!("engine-server: listening on {listen}");
    io::stdout().flush()?;
    loop {
        let (stream, _peer) = listener.accept().await?;
        stream.set_nodelay(true)?;
        let conn_state = Arc::clone(&state);
        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            let service = service_fn(move |req| {
                let state = Arc::clone(&conn_state);
                async move { handle(req, state).await }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, service)
                .await
            {
                eprintln!("engine-server: connection error: {e}");
            }
        });
    }
}

async fn handle(
    req: Request<Incoming>,
    state: Arc<State>,
) -> Result<Response<RespBody>, Infallible> {
    // Route: POST /v1/chat/completions, anything else is 404.
    if req.method() != Method::POST || req.uri().path() != "/v1/chat/completions" {
        return Ok(error_response(StatusCode::NOT_FOUND, "not found"));
    }
    // Bearer key: 401 on a wrong or missing one. The key is never logged.
    let expected = format!("Bearer {}", state.key);
    let authorized = req
        .headers()
        .get(hyper::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|value| value == expected)
        .unwrap_or(false);
    if !authorized {
        return Ok(error_response(StatusCode::UNAUTHORIZED, "invalid bearer token"));
    }
    // The body: collect it, then the stream check.
    let body = match collect_body(req.into_body()).await {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let mut value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(e) => {
            return Ok(error_response(
                StatusCode::BAD_REQUEST,
                &format!("the body is not valid JSON: {e}"),
            ))
        }
    };
    match value.get("stream").and_then(Value::as_bool) {
        Some(true) => {}
        Some(false) => {
            return Ok(error_response(
                StatusCode::BAD_REQUEST,
                "stream=false is not served yet: this server answers stream=true requests only",
            ))
        }
        None => {
            return Ok(error_response(
                StatusCode::BAD_REQUEST,
                "the request carries no stream flag: this server answers stream=true requests only",
            ))
        }
    }
    // The driver requires a model; the flag is the fallback.
    if value.get("model").and_then(Value::as_str).is_none() {
        value["model"] = Value::from(state.model_name.as_str());
    }
    // Queue the job and return the streaming body: the driver's pieces flow
    // through the channel into this response as they are produced.
    let (tx, rx) = tmc::channel(PIECE_QUEUE);
    if state.jobs.send(Job { request: value, pieces: tx }).is_err() {
        return Ok(error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the engine driver is gone",
        ));
    }
    let response = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .header("x-accel-buffering", "no")
        .body(RespBody::Chan(ChanBody { rx }))
        .expect("the response builder cannot fail with these parts");
    Ok(response)
}

/// Read the request body, rejecting anything above BODY_LIMIT.
async fn collect_body(body: Incoming) -> Result<Vec<u8>, Response<RespBody>> {
    let mut body = std::pin::pin!(body);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let next = std::future::poll_fn(|cx| body.as_mut().poll_frame(cx)).await;
        match next {
            None => return Ok(out),
            Some(Err(_)) => {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    "the request body could not be read",
                ))
            }
            Some(Ok(frame)) => {
                // Trailers are not used by these clients; skip them.
                if let Ok(data) = frame.into_data() {
                    out.extend_from_slice(&data);
                    if out.len() > BODY_LIMIT {
                        return Err(error_response(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            "the request body is too large",
                        ));
                    }
                }
            }
        }
    }
}

/// One of the JSON error bodies, framed with a known size.
fn error_response(status: StatusCode, message: &str) -> Response<RespBody> {
    let body = serde_json::json!({
        "error": {
            "message": message,
            "type": "invalid_request_error",
            "code": status.as_u16(),
        }
    });
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(RespBody::Full(Bytes::from(body.to_string()), false))
        .expect("the response builder cannot fail with these parts")
}

fn usage() -> ! {
    eprintln!(
        "usage: engine-server --listen HOST:PORT --api-key-file PATH \
         --model-name NAME -- ENGINE_CMD [ENGINE_ARGS...]"
    );
    exit(2);
}

fn parse_args(args: &[String]) -> Config {
    let mut listen: Option<String> = None;
    let mut api_key_file: Option<String> = None;
    let mut model_name: Option<String> = None;
    let mut engine_cmd: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" | "--api-key-file" | "--model-name" => {
                if i + 1 >= args.len() {
                    eprintln!("engine-server: {} needs a value", args[i]);
                    usage();
                }
                let value = args[i + 1].clone();
                match args[i].as_str() {
                    "--listen" => listen = Some(value),
                    "--api-key-file" => api_key_file = Some(value),
                    _ => model_name = Some(value),
                }
                i += 2;
            }
            "--" => {
                engine_cmd = args[i + 1..].to_vec();
                break;
            }
            other => {
                eprintln!("engine-server: unknown argument {other}");
                usage();
            }
        }
    }
    if engine_cmd.is_empty() {
        eprintln!("engine-server: no engine command after --");
        usage();
    }
    Config {
        listen: listen.unwrap_or_else(|| usage()),
        api_key_file: api_key_file.unwrap_or_else(|| usage()),
        model_name: model_name.unwrap_or_else(|| usage()),
        engine_cmd,
    }
}