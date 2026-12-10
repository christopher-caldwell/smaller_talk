//! Just enough HTTP/1.1 for MCP's streamable HTTP transport: POST with a JSON body and a
//! `Content-Length`, answered with JSON, on a kept-alive connection.
use super::{Inner, tools};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use uuid::Uuid;

const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 4 * 1024 * 1024;
/// The most of a refused request's body read (and dropped) so the reply arrives intact.
const DISCARD_LIMIT: usize = 64 * 1024;
const IDLE: Duration = Duration::from_secs(120);

pub(super) async fn serve(listener: TcpListener, inner: Arc<Inner>) {
    let Ok(local) = listener.local_addr() else {
        return;
    };
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let inner = inner.clone();
        tokio::spawn(async move {
            let _ = connection(stream, local.port(), inner).await;
        });
    }
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct Response {
    status: u16,
    reason: &'static str,
    headers: Vec<(&'static str, &'static str)>,
    body: Option<Vec<u8>>,
}

impl Response {
    fn status(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            headers: Vec::new(),
            body: None,
        }
    }
    fn json(value: &Value) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: Vec::new(),
            body: Some(serde_json::to_vec(value).unwrap_or_default()),
        }
    }
}

enum Read {
    /// A request's head, and the length of the body still to be read.
    Request(Request, usize),
    Closed,
    Rejected(Response),
}

async fn connection(stream: TcpStream, port: u16, inner: Arc<Inner>) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    loop {
        let read = match timeout(IDLE, read_request(&mut stream)).await {
            Ok(read) => read?,
            Err(_) => return Ok(()),
        };
        let (response, close) = match read {
            Read::Closed => return Ok(()),
            Read::Rejected(response) => (response, true),
            // Everything that can be refused is refused before the body is allocated or read,
            // so a caller without a token cannot make the server hold a large body.
            Read::Request(mut request, length) => match screen(&request, port, &inner) {
                Err(response) => {
                    // Closing with unread bytes resets the connection, which can lose the
                    // reply. A small body is read into nothing first; a large one is not read.
                    if length <= DISCARD_LIMIT {
                        let mut body = (&mut stream).take(length as u64);
                        let _ =
                            timeout(IDLE, tokio::io::copy(&mut body, &mut tokio::io::sink())).await;
                    }
                    (response, true)
                }
                Ok(_) if length > MAX_BODY => (Response::status(413, "Content Too Large"), true),
                Ok(caller) => {
                    request.body = vec![0; length];
                    match timeout(IDLE, stream.read_exact(&mut request.body)).await {
                        Ok(read) => read?,
                        Err(_) => return Ok(()),
                    };
                    let close = request
                        .header("connection")
                        .is_some_and(|v| v.eq_ignore_ascii_case("close"));
                    (handle(request, caller, &inner).await, close)
                }
            },
        };
        write_response(stream.get_mut(), response, close).await?;
        if close {
            return Ok(());
        }
    }
}

async fn read_request(stream: &mut BufReader<TcpStream>) -> std::io::Result<Read> {
    let mut head = Vec::new();
    loop {
        let before = head.len();
        let read = (&mut *stream)
            .take((MAX_HEAD + 1 - before) as u64)
            .read_until(b'\n', &mut head)
            .await?;
        if read == 0 {
            return Ok(if head.is_empty() {
                Read::Closed
            } else {
                Read::Rejected(Response::status(400, "Bad Request"))
            });
        }
        if head.len() > MAX_HEAD {
            return Ok(Read::Rejected(Response::status(
                431,
                "Request Header Fields Too Large",
            )));
        }
        if head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n") {
            break;
        }
    }
    let Ok(head) = String::from_utf8(head) else {
        return Ok(Read::Rejected(Response::status(400, "Bad Request")));
    };
    let mut lines = head.lines();
    let mut start = lines.next().unwrap_or_default().split_whitespace();
    let (Some(method), Some(path)) = (start.next(), start.next()) else {
        return Ok(Read::Rejected(Response::status(400, "Bad Request")));
    };
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect();
    let request = Request {
        method: method.to_owned(),
        path: path.to_owned(),
        headers,
        body: Vec::new(),
    };
    if request.header("transfer-encoding").is_some() {
        return Ok(Read::Rejected(Response::status(411, "Length Required")));
    }
    let length = match request.header("content-length") {
        Some(value) => match value.parse::<usize>() {
            Ok(length) => length,
            Err(_) => return Ok(Read::Rejected(Response::status(400, "Bad Request"))),
        },
        None => 0,
    };
    Ok(Read::Request(request, length))
}

async fn write_response(
    stream: &mut TcpStream,
    response: Response,
    close: bool,
) -> std::io::Result<()> {
    let body = response.body.unwrap_or_default();
    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, response.reason);
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    for (key, value) in response.headers {
        head.push_str(&format!("{key}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    head.push_str(if close {
        "Connection: close\r\n\r\n"
    } else {
        "Connection: keep-alive\r\n\r\n"
    });
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await
}

/// The calling chat, if the request's head passes every check.
fn screen(request: &Request, port: u16, inner: &Inner) -> Result<Uuid, Response> {
    // A page that rebinds a name to 127.0.0.1 still sends its own name as the host.
    let host_ok = request.header("host").is_some_and(|host| {
        host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
    });
    if !host_ok || request.header("origin").is_some() {
        return Err(Response::status(403, "Forbidden"));
    }
    if request.path != "/mcp" {
        return Err(Response::status(404, "Not Found"));
    }
    if request.method != "POST" {
        // No event stream and no sessions to end.
        let mut response = Response::status(405, "Method Not Allowed");
        response.headers.push(("Allow", "POST"));
        return Err(response);
    }
    let caller = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .and_then(|token| inner.chat_for(token.trim()));
    let Some(caller) = caller else {
        let mut response = Response::status(401, "Unauthorized");
        response.headers.push(("WWW-Authenticate", "Bearer"));
        return Err(response);
    };
    if !request
        .header("content-type")
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"))
    {
        return Err(Response::status(415, "Unsupported Media Type"));
    }
    Ok(caller)
}

async fn handle(request: Request, caller: Uuid, inner: &Inner) -> Response {
    let message: Value = match serde_json::from_slice(&request.body) {
        Ok(message) => message,
        Err(_) => {
            return Response::json(&json!({
                "jsonrpc": "2.0", "id": null,
                "error": {"code": -32700, "message": "Parse error"}
            }));
        }
    };
    let services = tools::Services {
        links: inner.service.get().cloned(),
        schedules: inner.schedules.get().cloned(),
    };
    let replies: Vec<Value> = match &message {
        Value::Array(batch) => {
            let mut replies = Vec::new();
            for message in batch {
                if let Some(reply) = tools::answer(&services, caller, message).await {
                    replies.push(reply);
                }
            }
            if replies.is_empty() {
                return Response::status(202, "Accepted");
            }
            return Response::json(&Value::Array(replies));
        }
        message => tools::answer(&services, caller, message)
            .await
            .into_iter()
            .collect(),
    };
    match replies.into_iter().next() {
        Some(reply) => Response::json(&reply),
        // Notifications and responses get no body.
        None => Response::status(202, "Accepted"),
    }
}
