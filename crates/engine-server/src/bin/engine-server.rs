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
//! E4c-2b: each request carries a [`CancelToken`] shared by its response
//! body and the driver. When the body drops — the client is gone — the token
//! cancels its own run at once ([`Driver::cancel_run`]: STOP while that run
//! is still in prefill, BSTOP once it is decoding — and only while it is the
//! driver's active one), so a disconnect during prefill or while the job
//! waits in the queue is acted on without waiting for the next SSE piece. A
//! job whose token was cancelled before it starts is skipped: nothing is
//! written to the engine. When the engine closes its
//! stdout, the driver ends every body, prints the engine's last stderr
//! lines, and the server exits with code 3 once the connections in flight
//! have finished.
//!
//! Routes: POST /v1/chat/completions with stream=true and GET /v1/models (E5h:
//! the model list) with a Bearer key check (401 on a wrong key, the key is
//! never logged); anything else 404; stream=false answers 400 with a JSON
//! error for now. A request that does not render or fails the wire's checks
//! answers 400 before it is queued (E5h). The SSE headers are Basalt's `_sse`
//! ones: Content-Type text/event-stream, Cache-Control no-cache,
//! X-Accel-Buffering no.
//!
//! Usage:
//!   engine-server --listen HOST:PORT --api-key-file PATH --model-name NAME
//!                [--think-stop on|off] -- ENGINE_CMD [ENGINE_ARGS...]
//!
//! --think-stop on (the default) closes a thought that only repeats itself,
//! for the requests at effort low or high ([`Driver::set_think_stop`]).

use engine_server::{CancelToken, Driver};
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
use std::sync::atomic::{AtomicUsize, Ordering};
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
    think_stop: bool,
    /// `--word-bias LIST` (`id:value,id:value`), the server-wide word penalty
    /// carried as the request's `logit_bias` key. None: the option is off.
    word_bias: Option<String>,
    engine_cmd: Vec<String>,
}

struct State {
    key: String,
    model_name: String,
    /// The context size the engine reported at its start: `GET
    /// /v1/models` carries it as `context_length`.
    max_context: u32,
    /// The file name of the engine's `--model` (no folder), read from the
    /// engine command line: `/v1/models` carries it as `model_file`, left
    /// out when the argument is missing.
    model_file: Option<String>,
    /// How many cards the engine's `--gpu` lists ("1" is 1 card, "1,0" is
    /// 2), read from the engine command line: `/v1/models` carries it as
    /// `cards`, left out when the argument is missing.
    cards: Option<u32>,
    jobs: mpsc::Sender<Job>,
    /// E4c-2b: the driver handle, so a response body can cancel its own run
    /// when it drops. Cloning a Driver shares the engine process.
    driver: Driver,
    /// E4c-2b: the connection tasks in flight; the server exits once every
    /// connection has finished, so no response is truncated by the exit.
    conns: Conns,
}

/// E4c-2b: the in-flight connection tasks. The server exits once every
/// connection has finished: the bodies the driver ended are flushed to the
/// sockets before the process goes.
struct Conns {
    n: AtomicUsize,
    idle: tokio::sync::Notify,
}

impl Conns {
    fn new() -> Self {
        Conns {
            n: AtomicUsize::new(0),
            idle: tokio::sync::Notify::new(),
        }
    }

    fn enter(&self) {
        self.n.fetch_add(1, Ordering::SeqCst);
    }

    fn leave(&self) {
        if self.n.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.idle.notify_waiters();
        }
    }

    /// Wait until no connection task is in flight. The notification is
    /// registered before the count is read, so a `leave` between the two can
    /// never be missed.
    async fn wait_empty(&self) {
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.n.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// One chat request on its way to the driver thread.
struct Job {
    request: Value,
    pieces: tmc::Sender<Bytes>,
    /// E4c-2b: the request's cancel token, shared with the response body.
    token: Arc<CancelToken>,
}

/// The response body: the SSE pieces as the driver thread produces them. The
/// body ends when the driver drops the sender (the run closed, or the client
/// is gone and the driver cancelled it).
struct ChanBody {
    rx: tmc::Receiver<Bytes>,
    /// E4c-2b: this request's cancel token and the driver handle. When the
    /// body drops — the client is gone, the connection ended, or the run
    /// finished — the token cancels its own run at once: BSTOP is written
    /// only while that run is the driver's active one, so a BSTOP never
    /// lands on another request's run.
    token: Arc<CancelToken>,
    driver: Driver,
}

impl Drop for ChanBody {
    fn drop(&mut self) {
        self.driver.cancel_run(&self.token);
    }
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
    let (ready_tx, ready_rx) = mpsc::channel::<io::Result<Driver>>();
    // E4c-2b: the driver thread signals the engine's death here; the server
    // stops accepting, lets the connections in flight finish, and exits 3.
    let (dead_tx, dead_rx) = tokio::sync::watch::channel(false);
    // The two fields /v1/models reads from the engine command line, before
    // the command moves into the driver thread.
    let (model_file, cards) = engine_model_fields(&config.engine_cmd);
    std::thread::Builder::new()
        .name("driver".to_string())
        .spawn(move || driver_loop(config.engine_cmd, config.think_stop, config.word_bias, job_rx, ready_tx, dead_tx))
        .expect("cannot spawn the driver thread");
    let driver = match ready_rx.recv() {
        Ok(Ok(driver)) => driver,
        Ok(Err(e)) => {
            eprintln!("engine-server: the engine failed to start: {e}");
            exit(1);
        }
        Err(_) => {
            eprintln!("engine-server: the driver thread died before becoming ready");
            exit(1);
        }
    };

    // The context the engine reported at its start: /v1/models carries it
    // as `context_length`, before the driver handle moves into the state.
    let max_context = driver.max_context();
    let state = Arc::new(State {
        key,
        model_name: config.model_name,
        max_context,
        model_file,
        cards,
        jobs: job_tx,
        driver,
        conns: Conns::new(),
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("cannot build the tokio runtime");
    let dead_check = dead_rx.clone();
    if let Err(e) = runtime.block_on(serve(config.listen, state, dead_rx)) {
        eprintln!("engine-server: {e}");
        exit(1);
    }
    // serve returned because the engine died: the driver ended every body,
    // printed the engine's last stderr lines, and every connection in flight
    // has finished. Exit non-zero.
    if *dead_check.borrow() {
        exit(3);
    }
    exit(0);
}

/// The last piece of a failed request: one SSE event carrying the error —
/// `data: {json}` plus a blank line, and no `[DONE]`. An error text that
/// starts with "IMAGE ERR " is the engine's answer to an image it cannot
/// read: the message is "the engine could not read an image: " plus the rest
/// of the text, type invalid_request_error, code 400. Any other error text
/// is the message itself, type server_error, code 500.
fn error_chunk(text: &str) -> Vec<u8> {
    const IMAGE_ERR: &str = "IMAGE ERR ";
    let (message, kind, code) = match text.strip_prefix(IMAGE_ERR) {
        Some(rest) => (
            format!("the engine could not read an image: {rest}"),
            "invalid_request_error",
            400i64,
        ),
        None => (text.to_string(), "server_error", 500i64),
    };
    let json = serde_json::json!({
        "error": {
            "message": message,
            "type": kind,
            "code": code,
        },
    });
    format!("data: {json}\n\n").into_bytes()
}

/// The driver thread: own the Driver, serve one request at a time from the
/// queue. Every SSE piece goes to the request's bounded channel with
/// `blocking_send`; a failed send means the client is gone, the sink returns
/// false, and the driver cancels the run itself (the cancel path inside
/// chat_stream: BSTOP, drain to the cancelled BDONE, PFREE).
fn driver_loop(
    engine_cmd: Vec<String>,
    think_stop: bool,
    word_bias: Option<String>,
    job_rx: mpsc::Receiver<Job>,
    ready: mpsc::Sender<io::Result<Driver>>,
    dead: tokio::sync::watch::Sender<bool>,
) {
    let driver = match Driver::spawn(&engine_cmd) {
        Ok(driver) => driver,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    // --word-bias: check the list against the engine's vocabulary (Basalt's
    // logit_bias rules) and log the words and their values, or that it is off,
    // before the listener goes up. A bad list ends the startup.
    match word_bias.as_deref() {
        Some(list) => match driver.set_word_bias(list) {
            Ok(pairs) => {
                let mut values: Vec<&str> = Vec::new();
                for (_, value) in &pairs {
                    if !values.iter().any(|v| *v == value.as_str()) {
                        values.push(value);
                    }
                }
                eprintln!("engine-server: word-bias: {} words, values {}", pairs.len(), values.join(","));
            }
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        },
        None => eprintln!("engine-server: word-bias off"),
    }
    // tools/think_trial.py looks for "think-stop on" in the server's logs.
    eprintln!("engine-server: think-stop {}", match (think_stop, driver.set_think_stop(think_stop)) {
        (true, true) => "on",
        (true, false) => "is not possible: the engine does not say more_grammar=1",
        (false, _) => "off",
    });
    // The main thread gets a handle for the response bodies' cancels; this
    // thread keeps serving with its own clone (they share the engine).
    let _ = ready.send(Ok(driver.clone()));
    let mut driver = driver;
    loop {
        let job = match job_rx.recv() {
            Ok(job) => job,
            // Every job sender gone: the server is exiting.
            Err(_) => break,
        };
        let Job { request, token, pieces } = job;
        let result = driver.chat_stream_token(&request, token, &mut |piece: &[u8]| {
            pieces.blocking_send(Bytes::copy_from_slice(piece)).is_ok()
        });
        // The engine failed the request and is still alive: the client is
        // still waiting for an answer, so send one last piece carrying the
        // error before the sender drops. A failed send is ignored: the
        // client may have left. No [DONE] follows this piece.
        // 2026-12-31: a fatal ERR line (a broken card) ends the engine too —
        // the error still reaches the client, then the death path below takes
        // the server out with code 3.
        if let Err(e) = &result {
            if !driver.engine_gone() || driver.engine_fatal() {
                let _ = pieces.blocking_send(Bytes::from(error_chunk(&e.to_string())));
            }
        }
        // The response body ends as soon as the driver is done with the run,
        // however it ended — including a skipped job, which wrote nothing to
        // the engine. Drop the sender here, before the error handling and the
        // death drain below: `pieces` is a binding of this loop body, so it
        // would otherwise live until the end of the iteration — past the
        // drain loop, which blocks — and the channel would never close,
        // leaving the body hanging.
        drop(pieces);
        if let Err(e) = result {
            eprintln!("engine-server: chat failed: {e}");
            if driver.engine_gone() {
                // E4c-2b: the engine closed its stdout. End every queued
                // job's body as it is met here (its sender drops), and tell
                // the server to exit non-zero once the connections in flight
                // have finished. The queue keeps being drained after the
                // signal, so no body can be left hanging.
                // E5h: the engine's stderr lines were forwarded to the
                // server's stderr as they arrived, so nothing is re-printed.
                dead.send_replace(true);
                while let Ok(job) = job_rx.recv() {
                    drop(job);
                }
                break;
            }
        }
    }
}

async fn serve(
    listen: String,
    state: Arc<State>,
    mut dead: tokio::sync::watch::Receiver<bool>,
) -> io::Result<()> {
    let listener = TcpListener::bind(&listen).await?;
    println!("engine-server: listening on {listen}");
    io::stdout().flush()?;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _peer) = accepted?;
                stream.set_nodelay(true)?;
                let conn_state = Arc::clone(&state);
                // Enter before spawning: the connection counts from the
                // moment accept() returns it, so the death path's
                // wait_empty() can never see an empty registry while this
                // connection still exists.
                conn_state.conns.enter();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let svc_state = Arc::clone(&conn_state);
                    let service = service_fn(move |req| {
                        let state = Arc::clone(&svc_state);
                        async move { handle(req, state).await }
                    });
                    // keep_alive(false): a connection serves exactly one
                    // request and then ends. A client that keeps its socket
                    // open cannot hold the connection task — and the exit
                    // path waiting on it — after its answer.
                    if let Err(e) = hyper::server::conn::http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(io, service)
                        .await
                    {
                        eprintln!("engine-server: connection error: {e}");
                    }
                    conn_state.conns.leave();
                });
            }
            _ = dead.changed() => {
                // E4c-2b: the engine died. The driver ended every body it
                // was serving and queued ones end as they drop. Stop
                // accepting; the connections in flight finish what the
                // driver already ended, then the server exits non-zero.
                break;
            }
        }
    }
    state.conns.wait_empty().await;
    Ok(())
}

async fn handle(
    req: Request<Incoming>,
    state: Arc<State>,
) -> Result<Response<RespBody>, Infallible> {
    // Routes: GET /v1/models (E5h: the model list) and POST
    // /v1/chat/completions; anything else is 404.
    let path = req.uri().path();
    let is_models = req.method() == Method::GET && path == "/v1/models";
    let is_chat = req.method() == Method::POST && path == "/v1/chat/completions";
    if !is_models && !is_chat {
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
    // E5h: GET /v1/models answers the key with the model list, carrying the
    // context the engine reported at its start, the model file and the card
    // count read from the engine command line (each left out when its
    // argument is missing).
    if is_models {
        let mut model = serde_json::json!({
            "id": state.model_name.as_str(),
            "object": "model",
            "context_length": state.max_context,
        });
        if let Some(file) = &state.model_file {
            model["model_file"] = serde_json::json!(file);
        }
        if let Some(cards) = state.cards {
            model["cards"] = serde_json::json!(cards);
        }
        let body = serde_json::json!({
            "object": "list",
            "data": [model],
        });
        return Ok(json_response(StatusCode::OK, &body.to_string()));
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
    // E5h: before the request is queued it must render and pass the wire's
    // checks. The builders panic on a bad field (an image part, an unknown
    // effort, ...) and the release profile aborts on a panic, which would
    // kill the server for every client: the render error answers 400 with its
    // text, and engine_wire::validate answers 400 with the same text the
    // panic carried.
    if let Err(e) = engine_prompt::render(&value) {
        return Ok(error_response(StatusCode::BAD_REQUEST, &e));
    }
    if let Err(e) = engine_wire::validate(&value, &engine_wire::ORACLE_SERVER) {
        return Ok(error_response(StatusCode::BAD_REQUEST, &e));
    }
    // Queue the job and return the streaming body: the driver's pieces flow
    // through the channel into this response as they are produced. The job
    // carries the request's cancel token; the response body cancels it when
    // it drops (E4c-2b).
    let (tx, rx) = tmc::channel(PIECE_QUEUE);
    let token = Arc::new(CancelToken::new());
    if state
        .jobs
        .send(Job {
            request: value,
            pieces: tx,
            token: Arc::clone(&token),
        })
        .is_err()
    {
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
        .body(RespBody::Chan(ChanBody {
            rx,
            token,
            driver: state.driver.clone(),
        }))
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
    json_response(status, &body.to_string())
}

/// E5h: one JSON body (any status), framed with a known size.
fn json_response(status: StatusCode, body: &str) -> Response<RespBody> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(RespBody::Full(Bytes::from(body.to_string()), false))
        .expect("the response builder cannot fail with these parts")
}

fn usage() -> ! {
    eprintln!(
        "usage: engine-server --listen HOST:PORT --api-key-file PATH \
         --model-name NAME [--think-stop on|off] [--word-bias LIST] -- ENGINE_CMD [ENGINE_ARGS...]"
    );
    exit(2);
}

/// The two fields `GET /v1/models` reads from the engine command line: the
/// file name of `--model` (no folder) and how many cards `--gpu` lists.
/// `--gpu 1` is 1 card, `--gpu 1,0` is 2. A field is `None` when its
/// argument is missing (or carries no value). The last `--model` / `--gpu`
/// wins.
fn engine_model_fields(cmd: &[String]) -> (Option<String>, Option<u32>) {
    let mut model_file = None;
    let mut cards = None;
    let mut i = 0;
    while i < cmd.len() {
        match cmd[i].as_str() {
            "--model" => {
                model_file = cmd.get(i + 1).and_then(|value| {
                    std::path::Path::new(value)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .or_else(|| Some(value.clone()))
                });
                i += 2;
            }
            "--gpu" => {
                cards = cmd.get(i + 1).map(|value| {
                    value.split(',').filter(|part| !part.trim().is_empty()).count() as u32
                });
                i += 2;
            }
            _ => i += 1,
        }
    }
    (model_file, cards)
}

fn parse_args(args: &[String]) -> Config {
    let mut listen: Option<String> = None;
    let mut api_key_file: Option<String> = None;
    let mut model_name: Option<String> = None;
    let mut think_stop = true;
    let mut word_bias: Option<String> = None;
    let mut engine_cmd: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" | "--api-key-file" | "--model-name" | "--think-stop" | "--word-bias" => {
                if i + 1 >= args.len() {
                    eprintln!("engine-server: {} needs a value", args[i]);
                    usage();
                }
                let value = args[i + 1].clone();
                match args[i].as_str() {
                    "--listen" => listen = Some(value),
                    "--api-key-file" => api_key_file = Some(value),
                    "--word-bias" => word_bias = Some(value),
                    "--think-stop" => {
                        think_stop = match value.as_str() {
                            "on" => true,
                            "off" => false,
                            _ => {
                                eprintln!("engine-server: --think-stop is on or off, not {value}");
                                usage();
                            }
                        }
                    }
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
        think_stop,
        word_bias,
        engine_cmd,
    }
}
